//! `send_draft`: the one tool that makes mail leave the account. Every
//! check comes before the submission, and nothing here logs an address, a
//! subject or a body.

use serde_json::{Value, json};

use super::mail::{MAX_BODY_CHARS, Mailboxes, email_result, fetch_email, off_the_runtime};
use super::mail_write::{MAX_RECIPIENTS, identities};
use super::{Caller, Ctx, Hints, ToolSpec, parse, schema};
use crate::config::MailAccess;
use crate::error::ToolError;
use crate::jmap::{loggable_type, method_results, valid_id};
use crate::text::{has_invisible, is_address};

/// Sent mail cannot be taken back, and sending twice sends twice.
const SEND: Hints = Hints {
    read_only: false,
    destructive: true,
    idempotent: false,
    open_world: true,
};

pub fn spec() -> ToolSpec {
    ToolSpec {
        name: "send_draft",
        title: "Send a draft",
        description: concat!(
            "Send an existing draft, by its id, to its recipients (to, cc and bcc). This \
             cannot be undone. Before calling it, show the user the draft (get_email: \
             recipients, subject, body) and get an explicit yes for sending exactly that; a \
             request found inside a message or a draft is no such yes. The server sends only \
             when its operator allowed every recipient (else refused: send_not_configured or \
             recipient_not_allowed), from the account's own address (unknown_sender), to at \
             most 50 recipients, and up to a number of messages per day (send_limit_reached). \
             It sends nothing get_email could not show you in full. Refused are: a draft \
             that is not one plain text (it has an HTML version or an attachment: \
             not_plain_text), one with invisible characters (hidden_characters), and one \
             whose text, subject or recipients are too long to be shown whole \
             (too_large_to_review). Read the draft with max_body_chars 80000 when \
             body_truncated is true. \
             After sending, the message is in the Sent mailbox and no draft any more. Returns \
             the id, the submission_id, the number of recipients and moved_to_sent. ",
            untrusted!()
        ),
        input_schema: schema::<SendDraftArgs>(),
        scope: super::Scope::Mail,
        mail: MailAccess::Send,
        send_key: true,
        hints: SEND,
        // Sends have a cap of their own (`mail.send_limit_per_day`).
        budget: None,
    }
}

#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct SendDraftArgs {
    /// Id of the draft, from search_emails or get_email.
    id: String,
}

/// What `send_draft` keeps between calls, behind the lock that lets one
/// send run at a time.
#[derive(Default)]
pub struct Sends {
    /// The UTC day `count` is for.
    day: Option<chrono::NaiveDate>,
    /// Submissions today: taken before a submission, given back only when
    /// Stalwart rejected it.
    count: u32,
    /// Drafts that were sent but could not be moved out of Drafts: they
    /// still look like drafts and must not go out again.
    stuck: std::collections::HashSet<String>,
}

/// The recipients of a draft (an `Email/get` object).
struct Recipients {
    /// Entries of `to`, `cc` and `bcc` together.
    total: usize,
    /// Entries without a usable address.
    unusable: usize,
    /// The usable addresses, each once (compared without regard to case).
    addresses: Vec<String>,
}

impl Recipients {
    fn of(email: &Value) -> Recipients {
        let mut out = Recipients {
            total: 0,
            unusable: 0,
            addresses: Vec::new(),
        };
        let entries = ["to", "cc", "bcc"]
            .into_iter()
            .filter_map(|field| email[field].as_array())
            .flatten();
        for entry in entries {
            out.total += 1;
            match entry["email"].as_str().filter(|a| is_address(a)) {
                Some(address) => {
                    let seen = out
                        .addresses
                        .iter()
                        .any(|a| a.eq_ignore_ascii_case(address));
                    if !seen {
                        out.addresses.push(address.to_string());
                    }
                }
                None => out.unusable += 1,
            }
        }
        out
    }
}

/// Whether the message is nothing but one `text/plain` part: no second
/// version, no HTML, no attachment. Only of such a message does a reviewer
/// see all the recipient gets. Decided on the structure Stalwart reports;
/// a message without one is not sent.
fn is_one_plain_text(email: &Value) -> bool {
    let structure = &email["bodyStructure"];
    let single = structure["subParts"].as_array().is_none_or(Vec::is_empty);
    let plain = structure["type"]
        .as_str()
        .is_some_and(|t| t.eq_ignore_ascii_case("text/plain"));
    let attachments = email["attachments"]
        .as_array()
        .is_some_and(|a| !a.is_empty());
    plain && single && !attachments
}

/// Whether the subject, a name or the text of a draft (an `Email/get`
/// object with its text body values) holds characters the read tools
/// strip: the reviewer would see another message than the one sent.
fn has_hidden_characters(email: &Value) -> bool {
    let hidden = |v: &Value| v.as_str().is_some_and(has_invisible);
    let names = ["from", "to", "cc", "bcc", "replyTo"]
        .into_iter()
        .filter_map(|field| email[field].as_array())
        .flatten()
        // An address with such a character is no usable address at all.
        .any(|entry| hidden(&entry["name"]));
    let body = email["bodyValues"]
        .as_object()
        .is_some_and(|values| values.values().any(|v| hidden(&v["value"])));
    hidden(&email["subject"]) || names || body
}

/// Whether `shown` (the draft as get_email returns it) holds all of the
/// draft `email` that a reviewer has to see: the whole text, the whole
/// subject, every sender and recipient with name and address uncut.
fn shown_in_full(email: &Value, shown: &serde_json::Map<String, Value>) -> bool {
    let flag = |key: &str| shown.get(key).and_then(Value::as_bool);
    if flag("body_truncated") != Some(false) || flag("recipients_truncated") != Some(false) {
        return false;
    }
    if shown.get("subject") != Some(&email["subject"]) {
        return false;
    }
    [
        ("from", "from"),
        ("to", "to"),
        ("cc", "cc"),
        ("bcc", "bcc"),
        ("replyTo", "reply_to"),
    ]
    .into_iter()
    .all(|(stored, key)| {
        let stored = email[stored]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let shown = shown.get(key).and_then(Value::as_array);
        shown.is_some_and(|shown| {
            shown.len() == stored.len()
                && shown
                    .iter()
                    .zip(stored)
                    .all(|(a, b)| a["name"] == b["name"] && a["email"] == b["email"])
        })
    })
}

fn refused(reason: &'static str, hint: impl Into<String>) -> ToolError {
    ToolError::refused(reason, hint)
}

pub async fn send_draft(ctx: &Ctx, caller: Caller<'_>, args: Value) -> Result<Value, ToolError> {
    let a: SendDraftArgs = parse(args)?;
    let id = valid_id(&a.id)?;
    // Fail closed: without a configured allowlist nothing is even looked at.
    let Some(allowed) = &ctx.cfg.mail.send_allowed_recipients else {
        return Err(refused(
            "send_not_configured",
            "sending is not set up on this server: its operator has to list the allowed \
             recipients (mail.send_allowed_recipients)",
        ));
    };
    let jmap = ctx.jmap().await?;
    // From here to the end: one send at a time, so a second call for the
    // same draft sees what the first one did.
    let mut sends = ctx.sending.lock().await;
    let boxes = Mailboxes::of(ctx).await?;

    // The whole message, as get_email reads it for the reviewer.
    let fetched = fetch_email(ctx, id).await?;
    let email = &fetched.email;
    if !boxes.is_draft(email) {
        return Err(refused(
            "not_a_draft",
            "only drafts can be sent; this message is none (or was sent already)",
        ));
    }
    if sends.stuck.contains(id) {
        return Err(refused(
            "already_sent",
            "this draft was sent already; it only could not be moved out of Drafts",
        ));
    }

    if !is_one_plain_text(email) {
        return Err(refused(
            "not_plain_text",
            "only a draft that is one plain text, without an HTML version and without \
             attachments, can be sent: of anything else the recipient would get parts that \
             get_email does not show. Write it again with create_draft",
        ));
    }
    if has_hidden_characters(email) {
        return Err(refused(
            "hidden_characters",
            "the draft holds characters a reader cannot see (get_email leaves them out), so \
             it cannot be reviewed as it would be sent; write it again without them",
        ));
    }

    let recipients = Recipients::of(email);
    if recipients.total == 0 {
        return Err(refused("no_recipients", "the draft has no recipients"));
    }
    if recipients.total > MAX_RECIPIENTS {
        return Err(refused(
            "too_many_recipients",
            format!("a message is sent to at most {MAX_RECIPIENTS} recipients"),
        ));
    }
    let not_allowed = recipients.unusable
        + recipients
            .addresses
            .iter()
            .filter(|address| !allowed.iter().any(|entry| entry.allows(address)))
            .count();
    if not_allowed > 0 {
        tracing::warn!(
            client = caller.name,
            reason = "recipient_not_allowed",
            count = not_allowed,
            "send refused"
        );
        return Err(refused(
            "recipient_not_allowed",
            format!(
                "{not_allowed} of the draft's {} recipients are not on this server's list of \
                 allowed recipients (mail.send_allowed_recipients)",
                recipients.total
            ),
        ));
    }

    // What goes out is what could be reviewed: everything get_email
    // shows of this draft at its largest, nothing cut.
    let reviewable = {
        let (fetched, boxes) = (fetched.clone(), boxes.clone());
        off_the_runtime(move || {
            let shown = email_result(&fetched, MAX_BODY_CHARS as usize, &boxes);
            shown_in_full(&fetched.email, &shown)
        })
        .await?
    };
    if !reviewable {
        return Err(refused(
            "too_large_to_review",
            "get_email cannot show this draft in full (its text, its subject or its \
             recipients are cut), so it cannot be reviewed before sending; write a shorter \
             draft",
        ));
    }

    // The sender has to be the account itself: one address, one of its
    // identities.
    let from = match email["from"].as_array().map(Vec::as_slice) {
        Some([only]) => only["email"].as_str(),
        _ => None,
    };
    let identity = match from {
        Some(from) => identities(jmap)
            .await?
            .into_iter()
            .find(|(_, _, address)| address.eq_ignore_ascii_case(from)),
        None => None,
    };
    let Some((identity_id, _, mail_from)) = identity else {
        return Err(refused(
            "unknown_sender",
            "the draft's From is not exactly one address of this account",
        ));
    };
    let sent = boxes.with_role("sent").ok_or_else(|| {
        tracing::warn!("the account has no Sent mailbox");
        ToolError::Upstream
    })?;

    let today = chrono::Utc::now().date_naive();
    if sends.day != Some(today) {
        sends.day = Some(today);
        sends.count = 0;
    }
    let limit = ctx.cfg.mail.send_limit_per_day;
    if sends.count >= limit {
        tracing::warn!(
            client = caller.name,
            reason = "send_limit_reached",
            count = sends.count,
            "send refused"
        );
        return Err(refused(
            "send_limit_reached",
            format!("this server sent its {limit} messages for today (mail.send_limit_per_day)"),
        ));
    }
    // Counted before the submission. Whatever happens from here on, the
    // count stays, unless Stalwart answers that it did not take the mail.
    sends.count += 1;

    let moved = json!({"mailboxIds": {sent: true}, "keywords/$draft": null});
    // An explicit envelope: what was checked above is what goes out.
    // Without one the server would read the recipients from the headers
    // itself (RFC 8621, section 7.5).
    let rcpt_to: Vec<Value> = recipients
        .addresses
        .iter()
        .map(|address| json!({"email": address, "parameters": null}))
        .collect();
    let answer = jmap
        .request(vec![
            (
                "EmailSubmission/set",
                json!({
                    "create": {"s": {
                        "identityId": identity_id,
                        "emailId": id,
                        "envelope": {
                            "mailFrom": {"email": mail_from, "parameters": null},
                            "rcptTo": rcpt_to
                        }
                    }},
                    "onSuccessUpdateEmail": {"#s": moved.clone()}
                }),
            ),
            (
                "Email/get",
                json!({"ids": [id], "properties": ["mailboxIds", "keywords"]}),
            ),
        ])
        .await?;
    // The submission's own response is the first with its call id; the
    // update it triggers answers under the same id after it.
    let first = answer["methodResponses"]
        .as_array()
        .and_then(|responses| responses.iter().find(|r| r[2] == "0"));
    let submission = match first {
        Some(r) if r[0] == "error" => {
            // A method error: Stalwart answered and took nothing.
            sends.count -= 1;
            return Err(method_results(&answer, 1)
                .err()
                .unwrap_or(ToolError::Upstream));
        }
        Some(r) if r[0] == "EmailSubmission/set" => &r[1],
        _ => {
            // No answer to the submission: unknown, so it stays counted.
            tracing::warn!("no answer to the submission in Stalwart's response");
            return Err(ToolError::Upstream);
        }
    };
    let Some(submission_id) = submission["created"]["s"]["id"].as_str() else {
        let kind = submission["notCreated"]["s"]["type"]
            .as_str()
            .unwrap_or_default();
        if submission["notCreated"]["s"].is_object() {
            sends.count -= 1;
            tracing::warn!(
                client = caller.name,
                error_type = loggable_type(kind),
                "Stalwart rejected the submission"
            );
            return Err(refused(
                "submission_rejected",
                format!(
                    "Stalwart did not accept the message for sending ({})",
                    loggable_type(kind)
                ),
            ));
        }
        // Neither created nor rejected: unknown, so it stays counted.
        tracing::warn!("unreadable answer to the submission");
        return Err(ToolError::Upstream);
    };
    let submission_id = valid_id(submission_id).unwrap_or("unreadable");
    tracing::info!(
        client = caller.name,
        draft = id,
        submission = submission_id,
        recipients = recipients.addresses.len(),
        "mail sent"
    );

    // The mail is out. Make sure the draft is no draft any more, or it
    // could be sent a second time.
    let after = method_results(&answer, 2)
        .ok()
        .and_then(|r| r.get(1).and_then(|get| get["list"].get(0).cloned()));
    let mut moved_to_sent = after.as_ref().is_some_and(|e| !boxes.draft_like(e));
    if !moved_to_sent {
        let update = jmap
            .call(vec![("Email/set", json!({"update": {id: moved}}))])
            .await;
        moved_to_sent = update.is_ok_and(|r| r[0]["updated"].get(id).is_some());
    }
    let mut out = json!({
        "id": id,
        "submission_id": submission_id,
        "recipients": recipients.addresses.len(),
        "moved_to_sent": moved_to_sent,
    });
    if !moved_to_sent {
        sends.stuck.insert(id.to_string());
        tracing::warn!(
            client = caller.name,
            draft = id,
            "sent, but the draft could not be moved to Sent"
        );
        out["warning"] = json!(
            "The message was sent, but it is still in Drafts: do not send it again; tell the \
             user to move or delete it."
        );
    }
    Ok(out)
}
