//! The account's mailboxes and what they say about a message.

use serde_json::{Value, json};

use super::CONTENT_WARNING;
use super::render::{HEADER_CHARS, capped};
use crate::error::ToolError;
use crate::tools::{Ctx, fit};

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

/// The mailboxes of the account, with their roles.
#[derive(Clone, Default)]
pub(crate) struct Mailboxes {
    roles: crate::jmap::MailboxRoles,
}

impl Mailboxes {
    #[cfg(test)]
    pub(super) fn new(roles: Vec<(String, Option<String>)>) -> Mailboxes {
        Mailboxes {
            roles: std::sync::Arc::new(roles),
        }
    }

    pub(in crate::tools) async fn of(ctx: &Ctx) -> Result<Mailboxes, ToolError> {
        Ok(Mailboxes {
            roles: ctx.jmap().await?.mailbox_roles().await?,
        })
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
        has_keyword(email, "$draft")
            && self.roles.iter().any(|(id, role)| {
                role.as_deref() == Some("drafts") && email["mailboxIds"][id.as_str()] == true
            })
    }

    /// Whether an `Email/get` object could pass for a draft: it has the
    /// `$draft` keyword or sits in a mailbox with the role `drafts`. The
    /// tools that organise mail leave such messages alone.
    pub(in crate::tools) fn draft_like(&self, email: &Value) -> bool {
        has_keyword(email, "$draft")
            || self.roles.iter().any(|(id, role)| {
                role.as_deref() == Some("drafts") && email["mailboxIds"][id.as_str()] == true
            })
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
        self.junk_ids()
            .iter()
            .any(|id| email["mailboxIds"][id.as_str()] == true)
    }
}

/// The ids of the mailboxes a message is in, at most `max`.
pub(super) fn mailbox_ids(email: &Value, max: usize) -> Vec<&String> {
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
