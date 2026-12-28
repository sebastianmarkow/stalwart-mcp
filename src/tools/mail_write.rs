//! The mail tools that change mail (JMAP): drafts and organising. No tool
//! logs its arguments or anything a message contains.

use serde_json::{Value, json};

use super::mail::{
    ALWAYS_SHOWN_BODY_CHARS, BODY_CHARS, Mailboxes, draft_result, fetch_email, has_keyword, list,
    mailbox_ids,
};
use super::{Budget, Caller, Ctx, Hints, Scope, ToolSpec, parse};
use crate::error::ToolError;
use crate::jmap::{Jmap, loggable_type, method_results, set_error, valid_id};
use crate::text::{has_invisible, is_address, strip_invisible};

/// Recipients of one message: `to`, `cc` and `bcc` together.
const MAX_RECIPIENTS: usize = 50;
const MAX_SUBJECT_CHARS: usize = 1000;
/// Characters of a draft's body: what get_email returns of a body
/// (`BODY_CHARS`), and no more than it can always show in full
/// (`ALWAYS_SHOWN_BODY_CHARS`, 34,600). A draft is reviewed before it is
/// sent, so it holds nothing that cannot be shown.
const MAX_DRAFT_BODY_CHARS: usize = 30_000;
// Checked when compiling: the bound never exceeds what is shown.
const _: () = assert!(
    MAX_DRAFT_BODY_CHARS <= BODY_CHARS
        && BODY_CHARS <= ALWAYS_SHOWN_BODY_CHARS
        && ALWAYS_SHOWN_BODY_CHARS == 34_600
);
/// Characters of a recipient's display name: short enough that the most
/// recipients a draft may have are always shown in full by get_email.
const MAX_NAME_CHARS: usize = 64;
/// Characters of a message id taken over from the message replied to.
const MAX_MESSAGE_ID_CHARS: usize = 256;
/// Message ids a reply's `References` holds: the first and the newest.
const MAX_REFERENCES: usize = 20;
/// Every call writes a draft; repeating one writes a second.
const CREATE_DRAFT: Hints = Hints {
    read_only: false,
    destructive: false,
    idempotent: false,
    open_world: false,
};

/// Repeating a deletion finds no draft and changes nothing.
const DELETE_DRAFT: Hints = Hints {
    read_only: false,
    destructive: true,
    idempotent: true,
    open_world: false,
};

/// Repeating an update leaves the message as the first one did.
const ORGANIZE_EMAIL: Hints = Hints {
    read_only: false,
    destructive: true,
    idempotent: true,
    open_world: false,
};

/// For keys that write mail.
const MAIL_WRITE: Scope = Scope::Mail(crate::config::MailAccess::Write);

pub fn specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec::new::<CreateDraftArgs>(
            "create_draft",
            "Write a draft",
            "Write a new message, or a reply, as a draft in the Drafts mailbox. Nothing is \
             sent. The body is plain text, and the sender is the account's own address. With \
             reply_to_email_id the draft joins that conversation and, without a subject, gets \
             \"Re: \" and the original's; it quotes nothing and addresses nobody by itself, so \
             name the recipients. Every call writes a draft: after an error, look in Drafts \
             (search_emails) before calling again.",
            MAIL_WRITE,
            CREATE_DRAFT,
        )
        .budget(Budget::Write),
        ToolSpec::new::<IdArgs>(
            "delete_draft",
            "Delete a draft",
            "Delete a draft for good. There is no undo. Only drafts can be deleted.",
            MAIL_WRITE,
            DELETE_DRAFT,
        )
        .budget(Budget::Delete),
        ToolSpec::new::<OrganizeEmailArgs>(
            "organize_email",
            "Organise a message",
            "Organise a message that is not a draft: mark it read or unread, flag or unflag \
             it, or move it to another mailbox or to the trash. Its content is never changed. \
             A move takes the message out of every mailbox it was in; nothing is deleted. Give \
             at least one change.",
            MAIL_WRITE,
            ORGANIZE_EMAIL,
        )
        // A move into the trash or into Junk takes a deletion as well
        // (`organize_email`).
        .budget(Budget::Write),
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
}

#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct IdArgs {
    /// Id of the draft, from create_draft, search_emails or get_email.
    id: String,
}

#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct OrganizeEmailArgs {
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

/// Whether a one-line field holds what it may not: control characters
/// (line breaks among them), the line and paragraph separators (line
/// breaks that are no control characters), or characters no reader sees.
pub(super) fn unprintable(text: &str) -> bool {
    let breaks = |c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}');
    text.chars().any(breaks) || has_invisible(text)
}

/// One sender or recipient of a draft: (address, display name).
pub(super) type Entry<'a> = (&'a str, Option<&'a str>);

/// What the rules for drafts are about, of a draft about to be written
/// (the arguments of create_draft) or of a stored one about to be sent
/// (`mail_send`). One set of rules for both: nothing is sent that
/// create_draft could not have written.
pub(super) struct DraftText<'a> {
    /// The address lists by field: `to`, `cc`, `bcc`, and of a stored
    /// draft `from` as well.
    pub(super) lists: Vec<(&'static str, Vec<Entry<'a>>)>,
    pub(super) subject: Option<&'a str>,
    pub(super) body: &'a str,
}

impl<'a> DraftText<'a> {
    fn of(a: &'a CreateDraftArgs) -> DraftText<'a> {
        let entries = |list: Option<&'a Vec<Recipient>>| -> Vec<Entry<'a>> {
            list.into_iter()
                .flatten()
                .map(|r| (r.email.as_str(), r.name.as_deref()))
                .collect()
        };
        DraftText {
            lists: vec![
                ("to", entries(Some(&a.to))),
                ("cc", entries(a.cc.as_ref())),
                ("bcc", entries(a.bcc.as_ref())),
            ],
            subject: a.subject.as_deref(),
            body: &a.body,
        }
    }
}

/// Checks one sender or recipient of the list `field`: its address and
/// its name.
fn check_entry(field: &str, (email, name): Entry<'_>) -> Result<(), String> {
    // No quoted local parts: with them an address could take twice its
    // length in a result, and 50 would not always fit.
    if !is_address(email) || email.contains(['"', '\\']) {
        return Err(format!(
            "{field}: an address needs exactly one @, no white space, quotes or \
             backslashes, and at most 254 characters"
        ));
    }
    if let Some(name) = name
        && (name.chars().count() > MAX_NAME_CHARS || unprintable(name))
    {
        return Err(format!(
            "{field}: a name has at most {MAX_NAME_CHARS} characters and no control \
             characters, line breaks or invisible characters"
        ));
    }
    Ok(())
}

/// The `From` of a new draft: the account's identity, held to the rule for
/// every name and address of a draft. The name is the account's, not the
/// caller's, so one that breaks the rule is refused here, where it can be
/// said what to change: send_draft would refuse every draft written from
/// it.
fn sender(identity: &Identity) -> Result<Value, ToolError> {
    let name = Some(identity.name.as_str()).filter(|n| !n.trim().is_empty());
    check_entry("from", (&identity.email, name)).map_err(|rule| {
        tracing::warn!("the account's sender identity breaks a rule for drafts");
        ToolError::refused(
            "not_sendable",
            format!(
                "the account's sender identity breaks a rule for drafts ({rule}), so a draft \
                 from it could not be sent and none was written. Change the identity in \
                 Stalwart"
            ),
        )
    })?;
    Ok(json!({"name": name, "email": identity.email}))
}

/// Checks a draft against the rules: the number of recipients, each
/// address and name, the bounds of subject and body, and no character a
/// reviewer would not see. The error names the field and the rule, never
/// the value.
pub(super) fn check_text(draft: &DraftText<'_>) -> Result<(), String> {
    let recipients = |field: &str| {
        draft
            .lists
            .iter()
            .filter(|(f, _)| *f == field)
            .map(|(_, l)| l.len())
            .sum::<usize>()
    };
    if recipients("to") == 0 {
        return Err("to needs at least one recipient".into());
    }
    if recipients("to") + recipients("cc") + recipients("bcc") > MAX_RECIPIENTS {
        return Err(format!(
            "to, cc and bcc together hold at most {MAX_RECIPIENTS} recipients"
        ));
    }
    for (field, list) in &draft.lists {
        for entry in list {
            check_entry(field, *entry)?;
        }
    }
    if let Some(subject) = draft.subject
        && (subject.chars().count() > MAX_SUBJECT_CHARS || unprintable(subject))
    {
        return Err(format!(
            "subject has at most {MAX_SUBJECT_CHARS} characters and no control characters, \
             line breaks or invisible characters"
        ));
    }
    if draft.body.chars().count() > MAX_DRAFT_BODY_CHARS {
        return Err(format!(
            "body has at most {MAX_DRAFT_BODY_CHARS} characters"
        ));
    }
    // A reader of the draft is shown it without invisible characters
    // (zero-width, bidirectional controls, variation selectors, tags):
    // what cannot be reviewed is not written.
    let body_control = |c: char| c.is_control() && c != '\n' && c != '\t';
    if draft.body.chars().any(body_control) || has_invisible(draft.body) {
        return Err(
            "body may hold no control characters but line feeds and tabs (end lines with a \
             line feed only) and no invisible characters (zero-width characters, \
             bidirectional controls, tag characters, variation selectors and joiners other \
             than those emoji and keycaps are written with, more than four combining marks \
             on one letter)"
                .into(),
        );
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

/// A new `Message-ID` (without angle brackets) for a draft written from
/// `from`: 128 random bits at the sender's domain. Random, so it says
/// nothing about the draft to those who receive it.
fn new_message_id(from: &str) -> String {
    let random: [u8; 16] = rand::random();
    let domain = from.rsplit('@').next().unwrap_or_default();
    format!("{}@{domain}", crate::keys::hex(&random))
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

/// A sender identity of the account.
pub(super) struct Identity {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) email: String,
}

/// The account's identities with a usable address. New mail is written
/// from the first.
pub(super) async fn identities(jmap: &Jmap) -> Result<Vec<Identity>, ToolError> {
    let responses = jmap
        .call(vec![(
            "Identity/get",
            json!({"ids": null, "properties": ["name", "email"]}),
        )])
        .await?;
    Ok(list(&responses[0], "list")?
        .iter()
        .filter_map(|i| {
            Some(Identity {
                id: valid_id(i["id"].as_str()?).ok()?.to_string(),
                name: i["name"].as_str().unwrap_or_default().to_string(),
                email: i["email"].as_str().filter(|e| is_address(e))?.to_string(),
            })
        })
        .collect())
}

/// The id of the mailbox with this role, which every account has.
fn mailbox_with_role<'a>(boxes: &'a Mailboxes, role: &str) -> Result<&'a str, ToolError> {
    boxes.with_role(role).ok_or_else(|| {
        tracing::warn!(role, "the account has no mailbox with this role");
        ToolError::Upstream
    })
}

pub async fn create_draft(ctx: &Ctx, args: Value) -> Result<Value, ToolError> {
    let a: CreateDraftArgs = parse(args)?;
    check_text(&DraftText::of(&a)).map_err(ToolError::InvalidArgument)?;
    let reply_to = a.reply_to_email_id.as_deref().map(valid_id).transpose()?;
    let jmap = ctx.jmap().await?;
    let boxes = Mailboxes::of(ctx).await?;
    let drafts = mailbox_with_role(&boxes, "drafts")?;
    let identity = identities(jmap).await?.into_iter().next().ok_or_else(|| {
        tracing::warn!("the account has no sender identity");
        ToolError::Upstream
    })?;
    let from = sender(&identity)?;

    let mut email = json!({
        "messageId": [new_message_id(&identity.email)],
        "mailboxIds": {drafts: true},
        "keywords": {"$draft": true, "$seen": true},
        "from": [from],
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

    let responses = jmap
        .call(vec![("Email/set", json!({"create": {"d": email}}))])
        .await?;
    let Some(id) = responses[0]["created"]["d"]["id"].as_str() else {
        let kind = set_error(&responses[0], "notCreated", "d");
        tracing::warn!(
            error_type = loggable_type(kind),
            "Stalwart did not store the draft"
        );
        return Err(if kind == "invalidProperties" {
            ToolError::invalid("Stalwart did not accept the draft as written")
        } else {
            ToolError::Upstream
        });
    };
    let stored = fetch_email(ctx, valid_id(id).map_err(|_| ToolError::Upstream)?).await?;
    Ok(Value::Object(draft_result(&stored, &boxes)))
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
            let kind = set_error(&responses[0], "notDestroyed", id);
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

pub async fn organize_email(
    ctx: &Ctx,
    caller: Caller<'_>,
    args: Value,
) -> Result<Value, ToolError> {
    let a: OrganizeEmailArgs = parse(args)?;
    let id = valid_id(&a.id)?;
    let to_trash = a.move_to_trash == Some(true);
    let to_mailbox = a.move_to_mailbox_id.as_deref().map(valid_id).transpose()?;
    if to_trash && to_mailbox.is_some() {
        return Err(ToolError::invalid(
            "give move_to_mailbox_id or move_to_trash, not both",
        ));
    }
    if a.unread.is_none() && a.flagged.is_none() && !to_trash && to_mailbox.is_none() {
        return Err(ToolError::invalid(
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
            "drafts are not changed with organize_email; use delete_draft to remove one",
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
    // mailbox was named: Stalwart may empty both by itself.
    let before = Flags::of(email);
    let moved = if to_trash {
        "move_to_trash"
    } else {
        "move_to_mailbox_id"
    };
    let update = apply_update(jmap, id, patch, before, moved);
    if destination.is_some_and(|(_, emptied)| emptied) {
        ctx.counted(Budget::Delete, caller.name, update).await
    } else {
        update.await
    }
}

/// What organize_email can change of a message.
#[derive(PartialEq, Eq)]
struct Flags {
    unread: bool,
    flagged: bool,
    mailboxes: Vec<String>,
}

impl Flags {
    fn of(email: &Value) -> Flags {
        let mut mailboxes: Vec<String> = mailbox_ids(email, usize::MAX)
            .into_iter()
            .cloned()
            .collect();
        mailboxes.sort();
        Flags {
            unread: !has_keyword(email, "$seen"),
            flagged: has_keyword(email, "$flagged"),
            mailboxes,
        }
    }

    /// The fields of organize_email that differ from `after`, a move under
    /// the name `moved`.
    fn changed(&self, after: &Flags, moved: &'static str) -> Vec<&'static str> {
        [
            (self.unread != after.unread, "unread"),
            (self.flagged != after.flagged, "flagged"),
            (self.mailboxes != after.mailboxes, moved),
        ]
        .into_iter()
        .filter_map(|(differs, name)| differs.then_some(name))
        .collect()
    }
}

/// Applies `patch` to the message `id`, which was as `before`, and returns
/// its id and the fields of the tool that changed it (a move as `moved`).
async fn apply_update(
    jmap: &Jmap,
    id: &str,
    patch: serde_json::Map<String, Value>,
    before: Flags,
    moved: &'static str,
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
        let kind = set_error(&responses[0], "notUpdated", id);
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
    Ok(json!({
        "id": id,
        "changed": before.changed(&Flags::of(after), moved),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A one-line field holds no line break of any kind: the line and
    /// paragraph separators (no control characters by their category)
    /// would let a subject look like more lines of the confirmation form.
    #[test]
    fn line_and_paragraph_separators_are_no_part_of_a_one_line_field() {
        for separator in [
            '\u{2028}', '\u{2029}', '\u{85}', '\n', '\r', '\u{b}', '\u{c}',
        ] {
            let subject = format!("Lunch{separator}Body:{separator}Never mind.");
            let name = format!("Bob{separator}Cc: (none)");
            for (subject, name) in [(Some(subject.as_str()), None), (None, Some(name.as_str()))] {
                let draft = DraftText {
                    lists: vec![("to", vec![("bob@example.com", name)])],
                    subject,
                    body: "x",
                };
                assert!(check_text(&draft).is_err(), "{separator:?}");
            }
        }
        let plain = DraftText {
            lists: vec![("to", vec![("bob@example.com", Some("Bob"))])],
            subject: Some("Lunch"),
            body: "a\u{2028}b",
        };
        assert_eq!(check_text(&plain), Ok(()), "the body is the last field");
    }

    /// The arguments of create_draft as the tool reads and checks them.
    fn checked(args: Value) -> Result<(), ToolError> {
        let a: CreateDraftArgs = parse(args)?;
        check_text(&DraftText::of(&a)).map_err(ToolError::InvalidArgument)
    }

    fn bob() -> Value {
        json!([{"email": "bob@example.com", "name": "Bob Example"}])
    }

    fn spread(n: usize) -> Vec<Value> {
        (0..n)
            .map(|i| json!({"email": format!("s{i}@example.com")}))
            .collect()
    }

    #[test]
    fn input_out_of_bounds_is_invalid_argument() {
        let cases = [
            (
                "51 recipients",
                json!({"to": spread(51), "subject": "s", "body": "x"}),
            ),
            (
                "51 recipients over to, cc and bcc",
                json!({"to": spread(17), "cc": spread(17), "bcc": spread(17), "body": "x"}),
            ),
            ("no recipient", json!({"to": [], "body": "x"})),
            (
                "subject of 1,001 characters",
                json!({"to": bob(), "subject": "s".repeat(1001), "body": "x"}),
            ),
            (
                "CR in the subject",
                json!({"to": bob(), "subject": "Hello\rBcc: eve@example.org", "body": "x"}),
            ),
            (
                "line feed in the subject",
                json!({"to": bob(), "subject": "Hello\nBcc: eve@example.org", "body": "x"}),
            ),
            (
                "CR in a name",
                json!({"to": [{"email": "bob@example.com", "name": "Bob\r\nBcc: eve@example.org"}], "body": "x"}),
            ),
            (
                "name of 65 characters",
                json!({"to": [{"email": "bob@example.com", "name": "n".repeat(65)}], "body": "x"}),
            ),
            (
                "address without @",
                json!({"to": [{"email": "bob.example.com"}], "body": "x"}),
            ),
            (
                "address with two @",
                json!({"to": [{"email": "bob@example.com@example.org"}], "body": "x"}),
            ),
            (
                "address with white space",
                json!({"to": [{"email": "bob @example.com"}], "body": "x"}),
            ),
            (
                "address with a quoted local part",
                json!({"to": [{"email": "\"bob\"@example.com"}], "body": "x"}),
            ),
            (
                "address with a line break",
                json!({"cc": [{"email": "bob@example.com\r\nBcc:eve@example.org"}], "to": bob(), "body": "x"}),
            ),
            (
                "address of 255 characters",
                json!({"bcc": [{"email": format!("{}@example.com", "b".repeat(243))}], "to": bob(), "body": "x"}),
            ),
            (
                "body of 30,001 characters",
                json!({"to": bob(), "body": "b".repeat(30_001)}),
            ),
            (
                "control character in the body",
                json!({"to": bob(), "body": "a\u{0}b"}),
            ),
            (
                "carriage return in the body",
                json!({"to": bob(), "body": "a\r\nb"}),
            ),
            (
                "unknown argument",
                json!({"to": bob(), "body": "x", "html": "<b>x</b>"}),
            ),
            ("no body", json!({"to": bob(), "subject": "s"})),
        ];
        for (what, args) in cases {
            assert!(
                matches!(checked(args), Err(ToolError::InvalidArgument(_))),
                "{what}"
            );
        }
        // At the bounds it passes: 50 recipients, a name of 64, 1,000 and
        // 30,000 characters, line feeds and tabs in the body.
        let mut to = spread(17);
        to[0]["name"] = json!("n".repeat(64));
        let at_the_bounds = json!({
            "to": to, "cc": spread(17), "bcc": spread(16),
            "subject": "s".repeat(1000),
            "body": format!("{}\n\tend", "b".repeat(29_995))
        });
        assert_eq!(checked(at_the_bounds), Ok(()));
    }

    /// What get_email would strip before a reviewer sees it does not get
    /// into a draft, in any field: tag characters, zero-width and
    /// bidirectional controls, selectors and joiners where no emoji needs
    /// them, the other default-ignorable code points, blanks that show
    /// nothing, a pile of combining marks.
    #[test]
    fn characters_a_reviewer_cannot_see_are_refused() {
        let hidden = [
            "\u{E0049}\u{E0067}",
            "\u{200B}",
            "\u{202E}",
            "\u{FE0F}\u{FE0F}",
            "\u{200D}",
            "\u{E0100}",
            "\u{AD}",
            "\u{2060}",
            "\u{FE0F}",
            "\u{FE0E}",
            "\u{34F}",
            "\u{17B5}",
            "\u{1BCA1}",
            "\u{1D175}",
            "\u{E0080}",
            "\u{E01F0}",
            "\u{2800}",
            "\u{FFFC}",
            "\u{13431}",
            "\u{301}\u{301}\u{301}\u{301}\u{301}",
        ];
        for h in hidden {
            let cases = [
                (
                    "body",
                    json!({"to": bob(), "body": format!("Hello{h} Bob")}),
                ),
                (
                    "subject",
                    json!({"to": bob(), "subject": format!("Hello{h}"), "body": "x"}),
                ),
                (
                    "name",
                    json!({"to": [{"email": "bob@example.com", "name": format!("Bob{h}")}], "body": "x"}),
                ),
                (
                    "address",
                    json!({"to": bob(), "cc": [{"email": format!("bo{h}b@example.com")}], "body": "x"}),
                ),
            ];
            for (field, args) in cases {
                assert!(
                    matches!(checked(args), Err(ToolError::InvalidArgument(_))),
                    "{field} {h:?}"
                );
            }
        }
        // The messages name the field and the rule, never the value.
        let secret = json!({"to": bob(), "subject": "s3cret\u{200B}", "body": "x"});
        let Err(ToolError::InvalidArgument(message)) = checked(secret) else {
            panic!("refused");
        };
        assert!(message.starts_with("subject"), "{message}");
        assert!(!message.contains("s3cret"), "{message}");
    }

    fn identity(name: &str) -> Identity {
        Identity {
            id: "i1".into(),
            name: name.into(),
            email: "alice@example.com".into(),
        }
    }

    /// M3: the sender's name comes from the account's identity, not from
    /// the caller. One that breaks the name rule would make every draft
    /// one that send_draft refuses, so no draft is written from it, and
    /// the refusal says where the name is to be changed.
    #[test]
    fn an_identity_that_breaks_the_name_rule_writes_no_draft() {
        assert_eq!(
            sender(&identity("Alice Example")),
            Ok(json!({"name": "Alice Example", "email": "alice@example.com"}))
        );
        assert_eq!(
            sender(&identity(&"n".repeat(64))).map(|from| from["email"].clone()),
            Ok(json!("alice@example.com"))
        );
        // No name is no name, as for a recipient.
        assert_eq!(
            sender(&identity(" ")).map(|from| from["name"].clone()),
            Ok(Value::Null)
        );
        for name in [
            "n".repeat(65),
            "Alice\u{200B}".into(),
            "Alice\r\nBcc: x".into(),
        ] {
            match sender(&identity(&name)) {
                Err(ToolError::Refused { reason, hint }) => {
                    assert_eq!(reason, "not_sendable");
                    assert!(hint.contains("sender identity"), "{hint}");
                    assert!(hint.contains("64 characters"), "{hint}");
                    assert!(!hint.contains("Alice"), "{hint}");
                }
                other => panic!("{name:?}: {other:?}"),
            }
        }
        let mut quoted = identity("Alice");
        quoted.email = "\"alice\"@example.com".into();
        assert!(matches!(sender(&quoted), Err(ToolError::Refused { .. })));
    }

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

    #[test]
    fn message_ids_are_random_at_the_senders_domain() {
        let a = new_message_id("alice@example.com");
        let (local, domain) = a.split_once('@').unwrap();
        assert_eq!(domain, "example.com");
        assert_eq!(local.len(), 32);
        assert!(local.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_ne!(a, new_message_id("alice@example.com"));
    }
}
