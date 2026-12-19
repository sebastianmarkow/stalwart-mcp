//! The mail tools that change mail (JMAP): drafts and organising. No tool
//! logs its arguments or anything a message contains.

use serde_json::{Value, json};
use sha2::Digest;

use super::mail::{
    ALWAYS_SHOWN_BODY_CHARS, DEFAULT_BODY_CHARS, MAX_BODY_CHARS, Mailboxes, email_result,
    fetch_email, has_keyword, list, off_the_runtime,
};
use super::{Caller, Ctx, Hints, ToolSpec, parse, schema};
use crate::config::{Access, MailAccess};
use crate::error::ToolError;
use crate::jmap::{Jmap, loggable_type, method_results, valid_id};
use crate::text::{has_invisible, is_address, strip_invisible};

/// Recipients of one message: `to`, `cc` and `bcc` together.
pub(super) const MAX_RECIPIENTS: usize = 50;
const MAX_SUBJECT_CHARS: usize = 1000;
/// Characters of a draft's body: what get_email can always show in full
/// (`ALWAYS_SHOWN_BODY_CHARS`, 34,600), rounded down. A draft is reviewed
/// before it is sent, so it holds nothing that cannot be shown.
const MAX_DRAFT_BODY_CHARS: usize = 30_000;
// Checked when compiling: the bound never exceeds what can be shown.
const _: () = assert!(
    MAX_DRAFT_BODY_CHARS <= ALWAYS_SHOWN_BODY_CHARS
        && ALWAYS_SHOWN_BODY_CHARS == 34_600
        && MAX_DRAFT_BODY_CHARS <= MAX_BODY_CHARS as usize
);
/// Characters of a recipient's display name: short enough that the most
/// recipients a draft may have are always shown in full by get_email.
const MAX_NAME_CHARS: usize = 64;
/// Characters of an idempotency key.
const MAX_KEY_CHARS: usize = 200;
/// Characters of a message id taken over from the message replied to.
const MAX_MESSAGE_ID_CHARS: usize = 256;
/// Message ids a reply's `References` holds: the first and the newest.
const MAX_REFERENCES: usize = 20;
/// Drafts looked through for an earlier one of the same request: the
/// newest.
const DRAFTS_SEARCHED: usize = 500;

/// A draft is created once per request; repeating the call returns it.
const CREATE_DRAFT: Hints = Hints {
    read_only: false,
    destructive: false,
    idempotent: true,
    open_world: true,
};

const DELETE_DRAFT: Hints = Hints {
    read_only: false,
    destructive: true,
    idempotent: false,
    open_world: true,
};

/// Repeating an update leaves the message as the first one did.
const UPDATE_EMAIL: Hints = Hints {
    read_only: false,
    destructive: true,
    idempotent: true,
    open_world: true,
};

pub fn specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "create_draft",
            title: "Write a draft",
            description: concat!(
                "Write a new message, or a reply, as a draft in the account's Drafts mailbox. \
                 Nothing is sent: a draft leaves the account only when the user sends it (or \
                 send_draft does, with a key that may). The body is plain text; the sender is \
                 the account's own address. Recipients are lists of {email, name} (a name has \
                 at most 64 characters); to, cc and bcc together hold at most 50. The subject has at most 1,000 characters, the \
                 body at most 30,000. With reply_to_email_id the draft answers that message: \
                 it joins its conversation, and without a subject gets \"Re: \" and the \
                 original's; it quotes nothing and addresses nobody by itself, so name the \
                 recipients. Repeating the same call returns the draft made the first time \
                 (existing: true) instead of a second one, as long as that draft exists; once \
                 it was sent, the same call writes a new draft. Returns the draft as get_email \
                 does, plus existing. ",
                untrusted!()
            ),
            input_schema: schema::<CreateDraftArgs>(),
            access: Access::Read,
            mail: MailAccess::Write,
            send_key: false,
            hints: CREATE_DRAFT,
        },
        ToolSpec {
            name: "delete_draft",
            title: "Delete a draft",
            description: concat!(
                "Delete a draft for good, by its id. Only drafts can be deleted: any other \
                 message is refused (not_a_draft). There is no undo. Counts toward the key's \
                 deletions per day. ",
                untrusted!()
            ),
            input_schema: schema::<IdArgs>(),
            access: Access::Read,
            mail: MailAccess::Write,
            send_key: true,
            hints: DELETE_DRAFT,
        },
        ToolSpec {
            name: "update_email",
            title: "Organise a message",
            description: concat!(
                "Change a message's state by its id: mark it read or unread (unread), flag or \
                 unflag it (flagged), move it to another mailbox (move_to_mailbox_id, an id \
                 from list_mailboxes) or to the trash (move_to_trash). A move takes the \
                 message out of every mailbox it was in; nothing is deleted, and a message in \
                 the trash can be moved back while the mail server keeps it there. A move into \
                 the trash or into Junk (however it is named) counts toward the key's \
                 deletions per day. Give at least one \
                 change. Drafts are not changed here (is_draft; use delete_draft), and \
                 nothing is moved into the Drafts mailbox (drafts_mailbox). Returns the \
                 message's id, mailbox_ids, unread and flagged after the change. ",
                untrusted!()
            ),
            input_schema: schema::<UpdateEmailArgs>(),
            access: Access::Read,
            mail: MailAccess::Write,
            send_key: false,
            hints: UPDATE_EMAIL,
        },
    ]
}

#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Recipient {
    /// The address, e.g. bob@example.com.
    email: String,
    /// The display name, if any.
    name: Option<String>,
}

#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct CreateDraftArgs {
    /// Recipients (To): at least one.
    to: Vec<Recipient>,
    /// Recipients in copy (Cc).
    cc: Option<Vec<Recipient>>,
    /// Recipients in blind copy (Bcc).
    bcc: Option<Vec<Recipient>>,
    /// Subject, at most 1,000 characters, on one line.
    subject: Option<String>,
    /// The text of the message: plain text, lines ended by a line feed, at
    /// most 30,000 characters.
    body: String,
    /// Id of the message this draft answers (from search_emails or
    /// get_email).
    reply_to_email_id: Option<String>,
    /// Any string unique to this request; repeating a create with the same
    /// key returns the draft created the first time.
    idempotency_key: Option<String>,
}

#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct IdArgs {
    /// Id of the draft, from create_draft, search_emails or get_email.
    id: String,
}

#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct UpdateEmailArgs {
    /// Id of the message, from search_emails, get_email or get_thread.
    id: String,
    /// true: mark as unread; false: mark as read.
    unread: Option<bool>,
    /// true: flag the message; false: remove the flag.
    flagged: Option<bool>,
    /// Move the message to this mailbox (an id from list_mailboxes).
    move_to_mailbox_id: Option<String>,
    /// true: move the message to the trash.
    move_to_trash: Option<bool>,
}

fn invalid(message: impl Into<String>) -> ToolError {
    ToolError::InvalidArgument(message.into())
}

/// Whether a one-line field holds what it may not: control characters
/// (line breaks among them) or characters no reader sees.
fn unprintable(text: &str) -> bool {
    text.chars().any(char::is_control) || has_invisible(text)
}

/// Checks a draft's input against the bounds. The messages name the field
/// and the rule, never the value.
fn check_input(a: &CreateDraftArgs) -> Result<(), ToolError> {
    let lists = [
        ("to", Some(&a.to)),
        ("cc", a.cc.as_ref()),
        ("bcc", a.bcc.as_ref()),
    ];
    if a.to.is_empty() {
        return Err(invalid("to needs at least one recipient"));
    }
    let count: usize = lists.iter().map(|(_, l)| l.map_or(0, Vec::len)).sum();
    if count > MAX_RECIPIENTS {
        return Err(invalid(format!(
            "to, cc and bcc together hold at most {MAX_RECIPIENTS} recipients"
        )));
    }
    for (field, list) in lists {
        for r in list.into_iter().flatten() {
            // No quoted local parts: with them an address could take
            // twice its length in a result, and 50 would not always fit.
            if !is_address(&r.email) || r.email.contains(['"', '\\']) {
                return Err(invalid(format!(
                    "{field}: an address needs exactly one @, no white space, quotes or \
                     backslashes, and at most 254 characters"
                )));
            }
            if let Some(name) = &r.name
                && (name.chars().count() > MAX_NAME_CHARS || unprintable(name))
            {
                return Err(invalid(format!(
                    "{field}: a name has at most {MAX_NAME_CHARS} characters and no control \
                     characters, line breaks or invisible characters"
                )));
            }
        }
    }
    if let Some(subject) = &a.subject
        && (subject.chars().count() > MAX_SUBJECT_CHARS || unprintable(subject))
    {
        return Err(invalid(format!(
            "subject has at most {MAX_SUBJECT_CHARS} characters and no control characters, \
             line breaks or invisible characters"
        )));
    }
    if a.body.chars().count() > MAX_DRAFT_BODY_CHARS {
        return Err(invalid(format!(
            "body has at most {MAX_DRAFT_BODY_CHARS} characters"
        )));
    }
    // A reader of the draft is shown it without invisible characters
    // (zero-width, bidirectional controls, variation selectors, tags):
    // what cannot be reviewed is not written.
    let body_control = |c: char| c.is_control() && c != '\n' && c != '\t';
    if a.body.chars().any(body_control) || has_invisible(&a.body) {
        return Err(invalid(
            "body may hold no control characters but line feeds and tabs (end lines with a \
             line feed only) and no invisible characters (zero-width characters, \
             bidirectional controls, tag characters, variation selectors and joiners other \
             than those emoji and keycaps are written with, more than four combining marks \
             on one letter)",
        ));
    }
    if let Some(key) = &a.idempotency_key
        && !(1..=MAX_KEY_CHARS).contains(&key.chars().count())
    {
        return Err(invalid(format!(
            "idempotency_key has 1 to {MAX_KEY_CHARS} characters"
        )));
    }
    Ok(())
}

/// A recipient list as JMAP takes it.
fn jmap_addresses(list: Option<&Vec<Recipient>>) -> Value {
    match list {
        Some(l) if !l.is_empty() => l
            .iter()
            .map(|r| {
                let name = r.name.as_deref().filter(|n| !n.trim().is_empty());
                json!({"name": name, "email": r.email})
            })
            .collect(),
        _ => Value::Null,
    }
}

/// The secret the draft ids are keyed with, from the Stalwart app
/// password: stable across restarts, new when the password is rotated.
/// Never logged.
pub(crate) fn draft_id_key(app_password: &str) -> [u8; 32] {
    sha2::Sha256::digest(format!("stalwart-mcp draft message-id v1\n{app_password}").as_bytes())
        .into()
}

/// The `Message-ID` (without angle brackets) of the draft a request makes:
/// the same for a retry of the request, so the draft itself is the marker
/// and no header has to be added that would go out with the mail. `raw` is
/// the request as it came in; an `idempotency_key` in it decides alone.
/// `occurrence` counts the drafts of this request that were sent already:
/// each further one gets an id of its own.
fn draft_message_id(key: &[u8; 32], occurrence: u32, raw: &Value, from: &str) -> String {
    let request = match raw.get("idempotency_key").and_then(Value::as_str) {
        Some(key) => format!("key\n{key}"),
        None => {
            // Keys sorted, nulls dropped: how a request is written does
            // not change which draft it means.
            let canonical: std::collections::BTreeMap<&String, &Value> = match raw {
                Value::Object(map) => map.iter().filter(|(_, v)| !v.is_null()).collect(),
                _ => Default::default(),
            };
            format!(
                "request\n{}",
                serde_json::to_string(&canonical).unwrap_or_default()
            )
        }
    };
    // Keyed: the id goes out with the mail, and an unkeyed hash of the
    // request would let a recipient test guesses about it (a Bcc, say).
    let digest = crate::keys::hmac_sha256(
        key,
        format!("draft\n{occurrence}\n{from}\n{request}").as_bytes(),
    );
    let hex: String = digest[..16].iter().map(|b| format!("{b:02x}")).collect();
    let domain = from.rsplit('@').next().unwrap_or_default();
    format!("{hex}@{domain}")
}

/// The message ids of a JMAP header value (`messageId`, `references`) that
/// are safe to write into a new message: the message replied to was written
/// by someone else.
fn message_ids(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|l| {
            l.iter()
                .filter_map(Value::as_str)
                .filter(|id| {
                    (1..=MAX_MESSAGE_ID_CHARS).contains(&id.chars().count())
                        && !id
                            .chars()
                            .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '<' | '>'))
                })
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// `In-Reply-To` and `References` of a reply to `original` (an `Email/get`
/// object), as RFC 5322 section 3.6.4 has it: the original's references,
/// then its own id. Of more than `MAX_REFERENCES`, the first and the newest
/// stay.
fn reply_headers(original: &Value) -> (Vec<String>, Vec<String>) {
    let in_reply_to = message_ids(&original["messageId"]);
    let mut references: Vec<String> = Vec::new();
    for id in message_ids(&original["references"])
        .into_iter()
        .chain(in_reply_to.iter().cloned())
    {
        if !references.contains(&id) {
            references.push(id);
        }
    }
    if references.len() > MAX_REFERENCES {
        let newest = references.split_off(references.len() - (MAX_REFERENCES - 1));
        references.truncate(1);
        references.extend(newest);
    }
    (in_reply_to, references)
}

/// The subject of a reply to a message with this subject: `Re: ` before
/// it, unless it has one. On one line and within the subject's bound,
/// whatever the original holds.
fn reply_subject(original: Option<&str>) -> String {
    let line: String = original
        .unwrap_or_default()
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let line = strip_invisible(&line);
    let line = line.trim();
    let subject = if line.is_empty() {
        "Re:".to_string()
    } else if line.to_lowercase().starts_with("re:") {
        line.to_string()
    } else {
        format!("Re: {line}")
    };
    subject.chars().take(MAX_SUBJECT_CHARS).collect()
}

/// The identity new mail is written from: the account's first one with a
/// usable address. `(id, name, address)`.
pub(super) async fn identities(jmap: &Jmap) -> Result<Vec<(String, String, String)>, ToolError> {
    let responses = jmap
        .call(vec![(
            "Identity/get",
            json!({"ids": null, "properties": ["name", "email"]}),
        )])
        .await?;
    Ok(list(&responses[0], "list")?
        .iter()
        .filter_map(|i| {
            let id = valid_id(i["id"].as_str()?).ok()?;
            let email = i["email"].as_str().filter(|e| is_address(e))?;
            let name = i["name"].as_str().unwrap_or_default();
            Some((id.to_string(), name.to_string(), email.to_string()))
        })
        .collect())
}

/// The id of the draft with this `Message-ID` among the newest drafts.
async fn find_draft(
    jmap: &Jmap,
    drafts: &str,
    message_id: &str,
) -> Result<Option<String>, ToolError> {
    // Read and compared here: a search by header goes through Stalwart's
    // text index, which lags behind a message just stored.
    let responses = jmap
        .call(vec![
            (
                "Email/query",
                json!({
                    "filter": {"inMailbox": drafts},
                    "sort": [{"property": "receivedAt", "isAscending": false}],
                    "limit": DRAFTS_SEARCHED
                }),
            ),
            (
                "Email/get",
                json!({
                    "#ids": {"resultOf": "0", "name": "Email/query", "path": "/ids"},
                    "properties": ["messageId", "keywords"]
                }),
            ),
        ])
        .await?;
    Ok(list(&responses[1], "list")?
        .iter()
        .find(|e| {
            has_keyword(e, "$draft")
                && e["messageId"]
                    .as_array()
                    .is_some_and(|ids| ids.iter().any(|id| id == message_id))
        })
        .and_then(|e| e["id"].as_str())
        .map(str::to_string))
}

/// Whether a message with this `Message-ID` exists outside the drafts: one
/// that was sent (or filed away). A receiving server may drop a second
/// mail with an id it knows, so such an id is not used again.
///
/// Read and compared here: Stalwart answers a search for a `Message-ID`
/// header with nothing. Looked through are the newest messages in Sent and
/// the newest outside Drafts anywhere, `DRAFTS_SEARCHED` each.
async fn message_id_used(
    jmap: &Jmap,
    drafts: &str,
    sent: Option<&str>,
    message_id: &str,
) -> Result<bool, ToolError> {
    let newest = |filter: Value| {
        json!({
            "filter": filter,
            "sort": [{"property": "receivedAt", "isAscending": false}],
            "limit": DRAFTS_SEARCHED
        })
    };
    let ids_of = |call: usize| {
        json!({
            "#ids": {"resultOf": call.to_string(), "name": "Email/query", "path": "/ids"},
            "properties": ["messageId"]
        })
    };
    let mut calls = vec![
        (
            "Email/query",
            newest(json!({"inMailboxOtherThan": [drafts]})),
        ),
        ("Email/get", ids_of(0)),
    ];
    if let Some(sent) = sent {
        calls.push(("Email/query", newest(json!({"inMailbox": sent}))));
        calls.push(("Email/get", ids_of(2)));
    }
    let responses = jmap.call(calls).await?;
    for got in [responses.get(1), responses.get(3)].into_iter().flatten() {
        let used = list(got, "list")?.iter().any(|e| {
            e["messageId"]
                .as_array()
                .is_some_and(|ids| ids.iter().any(|id| id == message_id))
        });
        if used {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Drafts of one request that may have been sent before a further one is
/// refused.
const MAX_OCCURRENCES: u32 = 100;

/// The id of the mailbox with this role, which every account has.
fn mailbox_with_role<'a>(boxes: &'a Mailboxes, role: &str) -> Result<&'a str, ToolError> {
    boxes.with_role(role).ok_or_else(|| {
        tracing::warn!(role, "the account has no mailbox with this role");
        ToolError::Upstream
    })
}

pub async fn create_draft(ctx: &Ctx, args: Value) -> Result<Value, ToolError> {
    let raw = args.clone();
    let a: CreateDraftArgs = parse(args)?;
    check_input(&a)?;
    let reply_to = a.reply_to_email_id.as_deref().map(valid_id).transpose()?;
    let jmap = ctx.jmap().await?;
    let boxes = Mailboxes::of(ctx).await?;
    let drafts = mailbox_with_role(&boxes, "drafts")?;
    let (_, name, from) =
        identities(jmap).await?.into_iter().next().ok_or_else(|| {
            ToolError::refused("no_identity", "the account has no sender identity")
        })?;

    let mut email = json!({
        "mailboxIds": {drafts: true},
        "keywords": {"$draft": true, "$seen": true},
        "from": [{"name": Some(name).filter(|n| !n.trim().is_empty()), "email": from}],
        "to": jmap_addresses(Some(&a.to)),
        "textBody": [{"partId": "body", "type": "text/plain"}],
        "bodyValues": {"body": {"value": a.body}}
    });
    // Stalwart refuses a property that is null (`invalidProperties`).
    for (property, list) in [("cc", a.cc.as_ref()), ("bcc", a.bcc.as_ref())] {
        let addresses = jmap_addresses(list);
        if !addresses.is_null() {
            email[property] = addresses;
        }
    }
    if let Some(subject) = &a.subject {
        email["subject"] = json!(subject);
    }
    if let Some(id) = reply_to {
        let responses = jmap
            .call(vec![(
                "Email/get",
                json!({"ids": [id], "properties": ["messageId", "references", "subject"]}),
            )])
            .await?;
        let original = list(&responses[0], "list")?
            .first()
            .ok_or(ToolError::NotFound)?;
        let (in_reply_to, references) = reply_headers(original);
        if !in_reply_to.is_empty() {
            email["inReplyTo"] = json!(in_reply_to);
            email["references"] = json!(references);
        }
        if a.subject.is_none() {
            email["subject"] = json!(reply_subject(original["subject"].as_str()));
        }
    }

    let (id, existing) = {
        let _one_at_a_time = ctx.draft_creation.lock().await;
        // The request's draft, if it is still one; else a new draft under
        // the first id no message of the account has yet.
        let mut found = None;
        for occurrence in 0..MAX_OCCURRENCES {
            let message_id = draft_message_id(&ctx.draft_id_key, occurrence, &raw, &from);
            if let Some(id) = find_draft(jmap, drafts, &message_id).await? {
                found = Some((Some(id), message_id));
                break;
            }
            if !message_id_used(jmap, drafts, boxes.with_role("sent"), &message_id).await? {
                found = Some((None, message_id));
                break;
            }
        }
        match found {
            None => {
                return Err(ToolError::refused(
                    "repeated_too_often",
                    "this exact request was already drafted and sent many times; change it \
                     or give another idempotency_key",
                ));
            }
            Some((Some(id), _)) => (id, true),
            Some((None, message_id)) => {
                email["messageId"] = json!([message_id]);
                let responses = jmap
                    .call(vec![("Email/set", json!({"create": {"d": email}}))])
                    .await?;
                match responses[0]["created"]["d"]["id"].as_str() {
                    Some(id) => (id.to_string(), false),
                    None => {
                        let kind = responses[0]["notCreated"]["d"]["type"]
                            .as_str()
                            .unwrap_or_default();
                        tracing::warn!(
                            error_type = loggable_type(kind),
                            "Stalwart did not store the draft"
                        );
                        return Err(if kind == "invalidProperties" {
                            invalid("Stalwart did not accept the draft as written")
                        } else {
                            ToolError::Upstream
                        });
                    }
                }
            }
        }
    };
    let stored = fetch_email(ctx, valid_id(&id).map_err(|_| ToolError::Upstream)?).await?;
    let mut out =
        off_the_runtime(move || email_result(&stored, DEFAULT_BODY_CHARS as usize, &boxes)).await?;
    out.insert("existing".into(), json!(existing));
    Ok(Value::Object(out))
}

/// Times `delete_draft` checks the draft and tries to destroy it before it
/// gives up because the account's mail keeps changing.
const DESTROY_ATTEMPTS: usize = 8;

pub async fn delete_draft(ctx: &Ctx, args: Value) -> Result<Value, ToolError> {
    let a: IdArgs = parse(args)?;
    let id = valid_id(&a.id)?;
    let jmap = ctx.jmap().await?;
    let boxes = Mailboxes::of(ctx).await?;
    // Not while a send runs: a draft checked here could be sent and moved
    // to Sent before the destroy, which would then remove sent mail.
    let _no_send_meanwhile = ctx.sending.lock().await;
    for _ in 0..DESTROY_ATTEMPTS {
        let responses = jmap
            .call(vec![(
                "Email/get",
                json!({"ids": [id], "properties": ["mailboxIds", "keywords"]}),
            )])
            .await?;
        let email = list(&responses[0], "list")?
            .first()
            .ok_or(ToolError::NotFound)?;
        if !boxes.is_draft(email) {
            return Err(ToolError::refused(
                "not_a_draft",
                "only drafts can be deleted; this message is none",
            ));
        }
        // Destroyed only if no mail changed since the check, whoever
        // changed it (another mail client can send the draft too).
        let state = responses[0]["state"].as_str().ok_or(ToolError::Upstream)?;
        let answer = jmap
            .request(vec![(
                "Email/set",
                json!({"ifInState": state, "destroy": [id]}),
            )])
            .await?;
        let first = &answer["methodResponses"][0];
        if first[0] == "error" && first[1]["type"] == "stateMismatch" {
            continue;
        }
        let responses = method_results(&answer, 1)?;
        let destroyed = responses[0]["destroyed"]
            .as_array()
            .is_some_and(|d| d.iter().any(|d| d == id));
        if !destroyed {
            let kind = responses[0]["notDestroyed"][id]["type"]
                .as_str()
                .unwrap_or_default();
            return Err(if kind == "notFound" {
                ToolError::NotFound
            } else {
                tracing::warn!(
                    error_type = loggable_type(kind),
                    "Stalwart did not destroy the draft"
                );
                ToolError::Upstream
            });
        }
        return Ok(json!({"id": id, "deleted": true}));
    }
    Err(ToolError::Conflict)
}

pub async fn update_email(ctx: &Ctx, caller: Caller<'_>, args: Value) -> Result<Value, ToolError> {
    let a: UpdateEmailArgs = parse(args)?;
    let id = valid_id(&a.id)?;
    let to_trash = a.move_to_trash == Some(true);
    let to_mailbox = a.move_to_mailbox_id.as_deref().map(valid_id).transpose()?;
    if to_trash && to_mailbox.is_some() {
        return Err(invalid(
            "give move_to_mailbox_id or move_to_trash, not both",
        ));
    }
    if a.unread.is_none() && a.flagged.is_none() && !to_trash && to_mailbox.is_none() {
        return Err(invalid(
            "nothing to change: give unread, flagged, move_to_mailbox_id or move_to_trash",
        ));
    }
    let jmap = ctx.jmap().await?;
    let boxes = Mailboxes::of(ctx).await?;

    // The message, and the destination as Stalwart has it now (the roles
    // kept for a minute may not know a new mailbox yet).
    let mut calls = vec![(
        "Email/get",
        json!({"ids": [id], "properties": ["mailboxIds", "keywords"]}),
    )];
    if let Some(mailbox) = to_mailbox {
        calls.push((
            "Mailbox/get",
            json!({"ids": [mailbox], "properties": ["role"]}),
        ));
    }
    let responses = jmap.call(calls).await?;
    let email = list(&responses[0], "list")?
        .first()
        .ok_or(ToolError::NotFound)?;
    if boxes.draft_like(email) {
        return Err(ToolError::refused(
            "is_draft",
            "drafts are not changed with update_email; use delete_draft to remove one",
        ));
    }
    let destination = match to_mailbox {
        Some(mailbox) => {
            let found = list(&responses[1], "list")?
                .first()
                .ok_or(ToolError::NotFound)?;
            if found["role"] == "drafts" || boxes.with_role("drafts") == Some(mailbox) {
                return Err(ToolError::refused(
                    "drafts_mailbox",
                    "messages are not moved into the Drafts mailbox: it would sit among the \
                     drafts without being one",
                ));
            }
            // Where mail may be removed without anyone asking again.
            let role = found["role"].as_str();
            let emptied = matches!(role, Some("trash" | "junk"))
                || ["trash", "junk"]
                    .iter()
                    .any(|r| boxes.with_role(r) == Some(mailbox));
            Some((mailbox, emptied))
        }
        None if to_trash => Some((mailbox_with_role(&boxes, "trash")?, true)),
        None => None,
    };

    let mut patch = serde_json::Map::new();
    let keyword = |on: bool| if on { json!(true) } else { Value::Null };
    if let Some(unread) = a.unread {
        patch.insert("keywords/$seen".into(), keyword(!unread));
    }
    if let Some(flagged) = a.flagged {
        patch.insert("keywords/$flagged".into(), keyword(flagged));
    }
    if let Some((mailbox, _)) = destination {
        patch.insert("mailboxIds".into(), json!({mailbox: true}));
    }
    // A move into the trash or into Junk counts as a deletion, however the
    // mailbox was named: Stalwart may empty both by itself. The count is
    // taken before the change and given back only when nothing changed.
    let counted = destination.is_some_and(|(_, emptied)| emptied);
    if counted && !ctx.reserve_delete(caller.name) {
        return Err(ToolError::refused(
            "delete_limit_reached",
            "this key reached its deletions for today (limits.deletes_per_day); moves to \
             the trash and to Junk count",
        ));
    }
    let out = apply_update(jmap, id, patch).await;
    if counted
        && let Err(e) = &out
        && super::changed_nothing(e)
    {
        ctx.refund_delete(caller.name);
    }
    out
}

/// Applies `patch` to the message `id` and returns its state afterwards.
async fn apply_update(
    jmap: &Jmap,
    id: &str,
    patch: serde_json::Map<String, Value>,
) -> Result<Value, ToolError> {
    let responses = jmap
        .call(vec![
            ("Email/set", json!({"update": {id: patch}})),
            (
                "Email/get",
                json!({"ids": [id], "properties": ["mailboxIds", "keywords"]}),
            ),
        ])
        .await?;
    if responses[0]["updated"].get(id).is_none() {
        let kind = responses[0]["notUpdated"][id]["type"]
            .as_str()
            .unwrap_or_default();
        return Err(if kind == "notFound" {
            ToolError::NotFound
        } else {
            tracing::warn!(
                error_type = loggable_type(kind),
                "Stalwart did not update the message"
            );
            ToolError::Upstream
        });
    }
    let after = list(&responses[1], "list")?
        .first()
        .ok_or(ToolError::NotFound)?;
    let mailbox_ids: Vec<&String> = after["mailboxIds"]
        .as_object()
        .map(|m| {
            m.iter()
                .filter(|(_, v)| **v == true)
                .map(|(k, _)| k)
                .collect()
        })
        .unwrap_or_default();
    Ok(json!({
        "id": id,
        "mailbox_ids": mailbox_ids,
        "unread": !has_keyword(after, "$seen"),
        "flagged": has_keyword(after, "$flagged"),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reply_subject_gets_one_re() {
        assert_eq!(
            reply_subject(Some("Airship schedule")),
            "Re: Airship schedule"
        );
        for already in ["Re: Airship schedule", "RE: Airship schedule", "re:Airship"] {
            assert_eq!(reply_subject(Some(already)), already);
        }
        assert_eq!(reply_subject(None), "Re:");
        assert_eq!(reply_subject(Some("  ")), "Re:");
    }

    /// The original's subject is someone else's text: no line breaks or
    /// control characters, and no more than a subject may hold.
    #[test]
    fn reply_subject_is_one_bounded_line() {
        assert_eq!(
            reply_subject(Some("Hello\r\nBcc: eve@example.org\u{0}")),
            "Re: Hello  Bcc: eve@example.org"
        );
        // Nor what a reader would not see: such a draft could not be sent.
        assert_eq!(
            reply_subject(Some("Invoice\u{200B}\u{E0049} due\u{FE00}")),
            "Re: Invoice due"
        );
        let long = reply_subject(Some(&"s".repeat(5000)));
        assert_eq!(long.chars().count(), MAX_SUBJECT_CHARS);
        assert!(long.starts_with("Re: sss"));
    }

    #[test]
    fn reply_headers_follow_rfc_5322() {
        let original = json!({
            "messageId": ["c@example.net"],
            "references": ["a@example.net", "b@example.com"]
        });
        assert_eq!(
            reply_headers(&original),
            (
                vec!["c@example.net".to_string()],
                vec![
                    "a@example.net".to_string(),
                    "b@example.com".to_string(),
                    "c@example.net".to_string()
                ]
            )
        );
        // No references: the original's id alone. No id: nothing.
        let first = json!({"messageId": ["a@example.net"], "references": null});
        assert_eq!(reply_headers(&first).1, ["a@example.net"]);
        assert_eq!(reply_headers(&json!({})), (vec![], vec![]));
    }

    #[test]
    fn long_reference_chains_keep_the_first_and_the_newest() {
        let chain: Vec<String> = (0..100).map(|i| format!("m{i}@example.net")).collect();
        let original = json!({"messageId": ["last@example.net"], "references": chain});
        let (_, references) = reply_headers(&original);
        assert_eq!(references.len(), MAX_REFERENCES);
        assert_eq!(references[0], "m0@example.net");
        assert_eq!(references[1], "m82@example.net");
        assert_eq!(references[MAX_REFERENCES - 1], "last@example.net");
    }

    #[test]
    fn message_ids_that_could_break_a_header_are_left_out() {
        let ids = json!([
            "ok@example.net",
            "a b@example.net",
            "x@example.net\r\nBcc: eve@example.org",
            "<angle@example.net>",
            "",
            "y".repeat(MAX_MESSAGE_ID_CHARS + 1),
            7
        ]);
        assert_eq!(message_ids(&ids), ["ok@example.net"]);
    }

    const KEY: [u8; 32] = [7; 32];

    fn id(raw: &Value, from: &str) -> String {
        draft_message_id(&KEY, 0, raw, from)
    }

    #[test]
    fn message_id_is_stable_per_request_and_sender() {
        let a = json!({"to": [{"email": "bob@example.com"}], "body": "x", "subject": null});
        let same = json!({"body": "x", "to": [{"email": "bob@example.com"}]});
        let other = json!({"to": [{"email": "bob@example.com"}], "body": "y"});
        let first = id(&a, "alice@example.com");
        assert_eq!(first, id(&same, "alice@example.com"));
        assert_ne!(first, id(&other, "alice@example.com"));
        assert_ne!(first, id(&a, "alice@example.org"));
        assert!(first.ends_with("@example.com") && first.len() == 32 + "@example.com".len());
        // A key decides alone, and is not the same as a body of that text.
        let keyed = |body: &str| json!({"body": body, "idempotency_key": "k"});
        assert_eq!(
            id(&keyed("x"), "alice@example.com"),
            id(&keyed("y"), "alice@example.com")
        );
    }

    /// M3: the id is keyed. Without the key nobody can compute the id a
    /// guessed request (say, one with a Bcc) would have had.
    #[test]
    fn message_id_depends_on_the_servers_secret() {
        let raw = json!({
            "to": [{"email": "bob@example.com"}],
            "bcc": [{"email": "carol@example.net"}],
            "body": "x"
        });
        let ours = draft_message_id(&KEY, 0, &raw, "alice@example.com");
        assert_eq!(ours, draft_message_id(&KEY, 0, &raw, "alice@example.com"));
        assert_ne!(
            ours,
            draft_message_id(&[8; 32], 0, &raw, "alice@example.com")
        );
        // And it is not the plain hash of what a recipient knows.
        let unkeyed = sha2::Sha256::digest(
            format!(
                "draft\nalice@example.com\nrequest\n{}",
                serde_json::to_string(&raw).unwrap()
            )
            .as_bytes(),
        );
        let unkeyed: String = unkeyed[..16].iter().map(|b| format!("{b:02x}")).collect();
        assert!(!ours.starts_with(&unkeyed));
    }

    /// I4: the n-th draft of the same request gets an id of its own.
    #[test]
    fn message_id_differs_per_occurrence() {
        let raw = json!({"to": [{"email": "bob@example.com"}], "body": "x"});
        let ids: Vec<String> = (0..3)
            .map(|n| draft_message_id(&KEY, n, &raw, "alice@example.com"))
            .collect();
        assert_ne!(ids[0], ids[1]);
        assert_ne!(ids[1], ids[2]);
        assert_ne!(ids[0], ids[2]);
    }

    #[test]
    fn draft_id_key_is_derived_from_the_password_and_differs_from_it() {
        let key = draft_id_key("s3cret-value");
        assert_eq!(key, draft_id_key("s3cret-value"), "stable across restarts");
        assert_ne!(key, draft_id_key("another-value"), "changes on rotation");
        assert_ne!(key[..], sha2::Sha256::digest(b"s3cret-value")[..]);
    }
}
