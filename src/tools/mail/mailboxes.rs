//! The account's mailboxes and what they say about a message.

use serde_json::{Value, json};

use super::CONTENT_WARNING;
use super::render::{HEADER_CHARS, capped};
use crate::error::ToolError;
use crate::jmap::{roles_in, valid_id};
use crate::tools::{Ctx, IdArgument, LIST_RESERVE_BYTES, fit};

/// The result of list_mailboxes from `Mailbox/get` objects.
pub(super) fn mailboxes_result(fetched: &[Value]) -> Value {
    let mut boxes: Vec<&Value> = fetched.iter().collect();
    boxes.sort_by(|a, b| {
        let key = |m: &Value| {
            (
                m["sortOrder"].as_u64().unwrap_or(0),
                m["name"].as_str().unwrap_or_default().to_string(),
            )
        };
        key(a).cmp(&key(b))
    });
    let mailboxes: Vec<Value> = boxes
        .into_iter()
        .map(|m| {
            json!({
                "id": m["id"],
                "name": capped(&m["name"], HEADER_CHARS),
                "role": m["role"],
                "parent_id": m["parentId"],
                "total": m["totalEmails"],
                "unread": m["unreadEmails"],
            })
        })
        .collect();
    let total = mailboxes.len();
    let (mailboxes, truncated) = fit(mailboxes, usize::MAX);
    json!({
        "content_warning": CONTENT_WARNING,
        "total": total,
        "truncated": truncated,
        "mailboxes": mailboxes,
    })
}

/// The roles a mailbox can be named by.
const ROLES: [&str; 6] = ["inbox", "archive", "sent", "drafts", "trash", "junk"];

/// The mailboxes of the account, with their roles.
#[derive(Clone, Default)]
pub(crate) struct Mailboxes {
    roles: crate::jmap::MailboxRoles,
}

impl Mailboxes {
    #[cfg(test)]
    pub(in crate::tools) fn new(roles: Vec<(String, Option<String>)>) -> Mailboxes {
        Mailboxes {
            roles: std::sync::Arc::new(roles),
        }
    }

    pub(in crate::tools) async fn of(ctx: &Ctx) -> Result<Mailboxes, ToolError> {
        Mailboxes::with(ctx, None).await
    }

    /// The mailboxes to look `named` up in (`named`), read again when it is
    /// not among those kept.
    pub(super) async fn with(ctx: &Ctx, named: Option<&str>) -> Result<Mailboxes, ToolError> {
        Ok(Mailboxes {
            roles: ctx.jmap().await?.mailbox_roles(named).await?,
        })
    }

    /// The mailboxes in the response to a `Mailbox/get` of all of them.
    pub(in crate::tools) fn in_response(response: &Value) -> Result<Mailboxes, ToolError> {
        Ok(Mailboxes {
            roles: roles_in(response)?,
        })
    }

    /// The id of the mailbox that `value`, given for `argument`, names: a
    /// role or an id. The words for roles are reserved: they never mean a
    /// mailbox that has one as its id, whatever role that has. A name is no
    /// way to name a mailbox, and nothing is created.
    pub(in crate::tools) fn named<'a>(
        &'a self,
        argument: &'static str,
        value: &'a str,
    ) -> Result<&'a str, ToolError> {
        if ROLES.contains(&value) {
            return self.with_role(value).ok_or_else(|| {
                ToolError::invalid(format!(
                    "{argument}: this account has no mailbox with the role {value}; take an id \
                     from list_mailboxes"
                ))
            });
        }
        valid_id(value)
            .and_then(|id| self.known(id))
            .map_err(|e| IdArgument::mailbox(argument).explain(e))
    }

    /// `id`, if a mailbox has it.
    pub(super) fn known<'a>(&self, id: &'a str) -> Result<&'a str, ToolError> {
        if self.roles.iter().any(|(known, _)| known == id) {
            Ok(id)
        } else {
            Err(ToolError::NotFound)
        }
    }

    /// The role of the mailbox `id`.
    pub(in crate::tools) fn role(&self, id: &str) -> Option<&str> {
        self.roles
            .iter()
            .find(|(known, _)| known == id)
            .and_then(|(_, role)| role.as_deref())
    }

    /// The role of the mailbox an `Email/get` object is in: `junk` when it
    /// is in Junk at all, else the first role among its mailboxes, else none.
    pub(super) fn role_of(&self, email: &Value) -> Option<&str> {
        if self.in_junk(email) {
            return Some("junk");
        }
        self.roles
            .iter()
            .filter(|(id, _)| email["mailboxIds"][id.as_str()] == true)
            .find_map(|(_, role)| role.as_deref())
    }

    /// The id of the first mailbox with this role.
    pub(in crate::tools) fn with_role(&self, role: &str) -> Option<&str> {
        self.roles
            .iter()
            .find(|(_, r)| r.as_deref() == Some(role))
            .map(|(id, _)| id.as_str())
    }

    /// Whether an `Email/get` object is a draft: it has the `$draft`
    /// keyword and sits in a mailbox with the role `drafts`. Both, so that
    /// neither a message filed into Drafts nor a stray keyword makes one.
    pub(in crate::tools) fn is_draft(&self, email: &Value) -> bool {
        has_keyword(email, "$draft") && self.in_role(email, "drafts")
    }

    /// Whether an `Email/get` object could pass for a draft: it has the
    /// `$draft` keyword or sits in a mailbox with the role `drafts`. The
    /// tools that organise mail leave such messages alone.
    pub(in crate::tools) fn draft_like(&self, email: &Value) -> bool {
        has_keyword(email, "$draft") || self.in_role(email, "drafts")
    }

    /// The mailboxes a message is in, at most `max`, each as an argument
    /// takes it (`named`): by its role, or without one of `ROLES` by its id.
    pub(super) fn of_message<'a>(&'a self, email: &'a Value, max: usize) -> Vec<&'a str> {
        mailbox_ids(email, max)
            .into_iter()
            .map(|id| match self.role(id) {
                Some(role) if ROLES.contains(&role) => role,
                _ => id,
            })
            .collect()
    }

    /// Ids of the mailboxes with the role `junk`.
    pub(super) fn junk_ids(&self) -> Vec<String> {
        self.roles
            .iter()
            .filter(|(_, role)| role.as_deref() == Some("junk"))
            .map(|(id, _)| id.clone())
            .collect()
    }

    /// Whether an `Email/get` object is in a Junk mailbox.
    pub(super) fn in_junk(&self, email: &Value) -> bool {
        self.in_role(email, "junk")
    }

    /// Whether an `Email/get` object sits in a mailbox with this role.
    fn in_role(&self, email: &Value, role: &str) -> bool {
        self.roles
            .iter()
            .any(|(id, r)| r.as_deref() == Some(role) && email["mailboxIds"][id.as_str()] == true)
    }
}

/// Bytes the names of mailboxes above a list of messages may take, out of
/// what is reserved for the fields around a list (`LIST_RESERVE_BYTES`).
const NAMES_BYTES: usize = 1500;
const _: () = assert!(NAMES_BYTES + 400 <= LIST_RESERVE_BYTES);

/// The names, by id, of the mailboxes that `rows` name by their id
/// (`Mailboxes::of_message`), from the `Mailbox/get` objects `fetched`. Those
/// that do not fit are left out; list_mailboxes has them.
pub(super) fn mailbox_names(rows: &[Value], fetched: &[Value]) -> Value {
    let named: std::collections::HashSet<&str> = rows
        .iter()
        .filter_map(|row| row["mailboxes"].as_array())
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let mut names = serde_json::Map::new();
    let mut size = 2;
    for m in fetched {
        let Some(id) = m["id"].as_str().filter(|id| named.contains(id)) else {
            continue;
        };
        let name = capped(&m["name"], HEADER_CHARS);
        let bytes = id.len() + name.to_string().len() + 4;
        if size + bytes > NAMES_BYTES {
            continue;
        }
        size += bytes;
        names.insert(id.to_string(), name);
    }
    Value::Object(names)
}

/// The ids of the mailboxes a message is in, at most `max`.
pub(in crate::tools) fn mailbox_ids(email: &Value, max: usize) -> Vec<&String> {
    email["mailboxIds"]
        .as_object()
        .map(|m| {
            m.iter()
                .filter(|(_, v)| **v == true)
                .map(|(k, _)| k)
                .take(max)
                .collect()
        })
        .unwrap_or_default()
}

pub(in crate::tools) fn has_keyword(email: &Value, keyword: &str) -> bool {
    email["keywords"][keyword] == true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Stalwart's ids are short words of letters and digits, so one can read
    /// like a role. The role is meant all the same: `trash` is never an
    /// ordinary mailbox, nor an ordinary mailbox the trash.
    #[test]
    fn a_role_wins_over_an_id() {
        let role = |r: &str| Some(r.to_string());
        let boxes = Mailboxes::new(vec![
            ("trash".into(), None),
            ("a".into(), role("inbox")),
            ("b".into(), role("trash")),
            ("archive".into(), role("junk")),
            ("i".into(), role("important")),
        ]);
        let named = |value| boxes.named("move_to", value);
        assert_eq!(named("inbox"), Ok("a"));
        assert_eq!(named("trash"), Ok("b"));
        assert_eq!(named("b"), Ok("b"));
        assert_eq!(boxes.role("b"), Some("trash"));
        // No mailbox has this role, and the one with this id is not meant.
        for missing in ["archive", "sent"] {
            let Err(ToolError::InvalidArgument(message)) = named(missing) else {
                panic!("{missing}: {:?}", named(missing));
            };
            assert!(message.starts_with("move_to: "), "{message}");
            assert!(message.contains(missing), "{message}");
        }
        // Neither another role nor a name nor another case will do.
        for unknown in ["important", "Inbox", "Trash", "zzz"] {
            let Err(ToolError::Missing(message)) = named(unknown) else {
                panic!("{unknown}: {:?}", named(unknown));
            };
            assert!(message.starts_with("move_to: "), "{message}");
        }
        assert!(matches!(
            named("Sent Items"),
            Err(ToolError::InvalidArgument(message)) if message.starts_with("move_to: ")
        ));
    }

    /// What a row says of a mailbox can be given back as an argument, and
    /// however many mailboxes there are, their names stay within bounds.
    #[test]
    fn a_row_names_a_mailbox_as_an_argument_takes_it() {
        let role = |r: &str| Some(r.to_string());
        let boxes = Mailboxes::new(vec![
            ("a".into(), role("inbox")),
            ("i".into(), role("important")),
            ("r".into(), None),
        ]);
        let email = json!({"mailboxIds": {"a": true, "i": true, "r": true, "x": false}});
        let shown = boxes.of_message(&email, 100);
        assert_eq!(shown, ["inbox", "i", "r"]);
        assert_eq!(boxes.of_message(&email, 1), ["inbox"]);
        for value in shown {
            assert!(boxes.named("mailbox", value).is_ok(), "{value}");
        }
        let fetched: Vec<Value> = (0..200)
            .map(|n| json!({"id": format!("m{n}"), "name": "\u{1}\"ü".repeat(20)}))
            .collect();
        let rows = |n: usize| {
            let ids: Vec<String> = (0..n).map(|n| format!("m{n}")).collect();
            [json!({"mailboxes": ids}), json!({"mailboxes": ["m0"]})]
        };
        assert_eq!(
            mailbox_names(&rows(1), &fetched),
            json!({"m0": "\"ü".repeat(20)})
        );
        let many = mailbox_names(&rows(200), &fetched);
        assert!(many.as_object().unwrap().len() > 10);
        assert!(many.to_string().len() <= NAMES_BYTES);
        assert_eq!(mailbox_names(&[], &fetched), json!({}));
        // A name that does not fit takes no other's place.
        let mut fetched: Vec<Value> = (0..6)
            .map(|n| json!({"id": format!("m{n}"), "name": "x".repeat(300)}))
            .collect();
        fetched.push(json!({"id": "m6", "name": "Short"}));
        let names = mailbox_names(&rows(7), &fetched);
        assert!(names.get("m5").is_none(), "{names}");
        assert_eq!(names["m6"], "Short");
    }
}
