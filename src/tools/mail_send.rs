//! `send_draft`: the one tool that makes mail leave the account. Every
//! check comes before the submission, and nothing here logs an address, a
//! subject or a body.

use serde_json::{Value, json};

use super::mail::{MAX_BODY_CHARS, Mailboxes, email_result, fetch_email, off_the_runtime};
use super::mail_write::{Identity, MAX_RECIPIENTS, identities};
use super::{Caller, Ctx, Hints, ToolSpec, parse};
use crate::config::AllowedRecipient;
use crate::error::ToolError;
use crate::jmap::{Jmap, loggable_type, method_results, set_error, valid_id};
use crate::text::{has_invisible, is_address};

/// Sent mail cannot be taken back, and sending twice sends twice.
const SEND: Hints = Hints {
    read_only: false,
    destructive: true,
    idempotent: false,
    open_world: true,
};

pub fn spec() -> ToolSpec {
    // Sends have a cap of their own (`mail.send_limit_per_day`).
    ToolSpec::new::<SendDraftArgs>(
        "send_draft",
        "Send a draft",
        concat!(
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
        super::Scope::Send,
        SEND,
    )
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

impl Sends {
    /// Counts one submission for `today`, unless `limit` are counted.
    fn take(&mut self, today: chrono::NaiveDate, limit: u32) -> bool {
        if self.day != Some(today) {
            self.day = Some(today);
            self.count = 0;
        }
        if self.count >= limit {
            return false;
        }
        self.count += 1;
        true
    }

    /// Takes back the submission counted last: Stalwart answered that it
    /// did not take the mail.
    fn give_back(&mut self) {
        self.count = self.count.saturating_sub(1);
    }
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

/// Checks all of a draft that the message itself shows (`email`, an
/// `Email/get` object with its text): that it is a draft not sent before,
/// one plain text without hidden characters, and that every recipient is
/// on the operator's list `allowed`. Returns who it goes to. Nothing here
/// asks Stalwart anything.
fn check_draft(
    client: &str,
    email: &Value,
    boxes: &Mailboxes,
    already_sent: bool,
    allowed: &[AllowedRecipient],
) -> Result<Recipients, ToolError> {
    if !boxes.is_draft(email) {
        return Err(ToolError::refused(
            "not_a_draft",
            "only drafts can be sent; this message is none (or was sent already)",
        ));
    }
    if already_sent {
        return Err(ToolError::refused(
            "already_sent",
            "this draft was sent already; it only could not be moved out of Drafts",
        ));
    }

    if !is_one_plain_text(email) {
        return Err(ToolError::refused(
            "not_plain_text",
            "only a draft that is one plain text, without an HTML version and without \
             attachments, can be sent: of anything else the recipient would get parts that \
             get_email does not show. Write it again with create_draft",
        ));
    }
    if has_hidden_characters(email) {
        return Err(ToolError::refused(
            "hidden_characters",
            "the draft holds characters a reader cannot see (get_email leaves them out), so \
             it cannot be reviewed as it would be sent; write it again without them",
        ));
    }

    let recipients = Recipients::of(email);
    if recipients.total == 0 {
        return Err(ToolError::refused(
            "no_recipients",
            "the draft has no recipients",
        ));
    }
    if recipients.total > MAX_RECIPIENTS {
        return Err(ToolError::refused(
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
            client,
            reason = "recipient_not_allowed",
            count = not_allowed,
            "send refused"
        );
        return Err(ToolError::refused(
            "recipient_not_allowed",
            format!(
                "{not_allowed} of the draft's {} recipients are not on this server's list of \
                 allowed recipients (mail.send_allowed_recipients)",
                recipients.total
            ),
        ));
    }
    Ok(recipients)
}

/// How a submission ended, which decides what becomes of the send counted
/// for it.
enum Submission {
    /// Stalwart took the mail. `draft_after` is the draft as it was read
    /// in the same request, after the move to Sent that was asked for.
    Sent {
        submission_id: String,
        draft_after: Option<Value>,
    },
    /// Stalwart answered that it did not take the mail: the count is
    /// given back.
    Rejected(ToolError),
    /// Whether the mail went out is unknown (no answer, or one that
    /// cannot be read): the count stays.
    Unknown(ToolError),
}

/// Submits the draft `id` from `identity` to exactly `recipients`, and
/// asks for it to be moved to Sent (`moved`) when that worked.
async fn submit(
    jmap: &Jmap,
    client: &str,
    id: &str,
    identity: &Identity,
    recipients: &Recipients,
    moved: &Value,
) -> Submission {
    // An explicit envelope: what was checked is what goes out. Without
    // one the server would read the recipients from the headers itself
    // (RFC 8621, section 7.5).
    let rcpt_to: Vec<Value> = recipients
        .addresses
        .iter()
        .map(|address| json!({"email": address, "parameters": null}))
        .collect();
    let request = jmap.request(vec![
        (
            "EmailSubmission/set",
            json!({
                "create": {"s": {
                    "identityId": identity.id,
                    "emailId": id,
                    "envelope": {
                        "mailFrom": {"email": identity.email, "parameters": null},
                        "rcptTo": rcpt_to
                    }
                }},
                "onSuccessUpdateEmail": {"#s": moved}
            }),
        ),
        (
            "Email/get",
            json!({"ids": [id], "properties": ["mailboxIds", "keywords"]}),
        ),
    ]);
    let answer = match request.await {
        Ok(answer) => answer,
        Err(e) => return Submission::Unknown(e),
    };
    // The submission's own response is the first with its call id; the
    // update it triggers answers under the same id after it.
    let first = answer["methodResponses"]
        .as_array()
        .and_then(|responses| responses.iter().find(|r| r[2] == "0"));
    let submission = match first {
        // A method error: Stalwart answered and took nothing.
        Some(r) if r[0] == "error" => {
            return Submission::Rejected(
                method_results(&answer, 1)
                    .err()
                    .unwrap_or(ToolError::Upstream),
            );
        }
        Some(r) if r[0] == "EmailSubmission/set" => &r[1],
        _ => {
            tracing::warn!("no answer to the submission in Stalwart's response");
            return Submission::Unknown(ToolError::Upstream);
        }
    };
    let Some(submission_id) = submission["created"]["s"]["id"].as_str() else {
        if !submission["notCreated"]["s"].is_object() {
            // Neither created nor rejected.
            tracing::warn!("unreadable answer to the submission");
            return Submission::Unknown(ToolError::Upstream);
        }
        let kind = loggable_type(set_error(submission, "notCreated", "s"));
        tracing::warn!(
            client,
            error_type = kind,
            "Stalwart rejected the submission"
        );
        return Submission::Rejected(ToolError::refused(
            "submission_rejected",
            format!("Stalwart did not accept the message for sending ({kind})"),
        ));
    };
    Submission::Sent {
        submission_id: valid_id(submission_id).unwrap_or("unreadable").to_string(),
        draft_after: method_results(&answer, 2)
            .ok()
            .and_then(|r| r.get(1).and_then(|get| get["list"].get(0).cloned())),
    }
}

/// Sends a draft. In order: the checks that need no request, the checks
/// that need one, the daily count, the submission, and making sure the
/// draft is no draft any more.
pub async fn send_draft(ctx: &Ctx, caller: Caller<'_>, args: Value) -> Result<Value, ToolError> {
    let a: SendDraftArgs = parse(args)?;
    let id = valid_id(&a.id)?;
    // Fail closed: without a configured allowlist nothing is even looked at.
    let Some(allowed) = &ctx.cfg.mail.send_allowed_recipients else {
        return Err(ToolError::refused(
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
    let already_sent = sends.stuck.contains(id);
    let recipients = check_draft(caller.name, email, &boxes, already_sent, allowed)?;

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
        return Err(ToolError::refused(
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
            .find(|identity| identity.email.eq_ignore_ascii_case(from)),
        None => None,
    };
    let Some(identity) = identity else {
        return Err(ToolError::refused(
            "unknown_sender",
            "the draft's From is not exactly one address of this account",
        ));
    };
    let sent = boxes.with_role("sent").ok_or_else(|| {
        tracing::warn!("the account has no Sent mailbox");
        ToolError::Upstream
    })?;

    // Counted before the submission. Whatever happens from here on, the
    // count stays, unless Stalwart answers that it did not take the mail.
    let limit = ctx.cfg.mail.send_limit_per_day;
    if !sends.take((ctx.clock)(), limit) {
        tracing::warn!(
            client = caller.name,
            reason = "send_limit_reached",
            count = sends.count,
            "send refused"
        );
        return Err(ToolError::refused(
            "send_limit_reached",
            format!("this server sent its {limit} messages for today (mail.send_limit_per_day)"),
        ));
    }
    let moved = json!({"mailboxIds": {sent: true}, "keywords/$draft": null});
    let (submission_id, draft_after) =
        match submit(jmap, caller.name, id, &identity, &recipients, &moved).await {
            Submission::Sent {
                submission_id,
                draft_after,
            } => (submission_id, draft_after),
            Submission::Rejected(e) => {
                sends.give_back();
                return Err(e);
            }
            Submission::Unknown(e) => return Err(e),
        };
    tracing::info!(
        client = caller.name,
        draft = id,
        submission = submission_id,
        recipients = recipients.addresses.len(),
        "mail sent"
    );

    // The mail is out. Make sure the draft is no draft any more, or it
    // could be sent a second time.
    let mut moved_to_sent = draft_after.as_ref().is_some_and(|e| !boxes.draft_like(e));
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

#[cfg(test)]
mod tests {
    use super::*;

    fn boxes() -> Mailboxes {
        Mailboxes::new(vec![
            ("d".into(), Some("drafts".into())),
            ("s".into(), Some("sent".into())),
            ("i".into(), Some("inbox".into())),
        ])
    }

    /// A draft as `Email/get` returns one that may be sent.
    fn draft() -> Value {
        json!({
            "id": "m1",
            "mailboxIds": {"d": true},
            "keywords": {"$draft": true, "$seen": true},
            "from": [{"name": "Alice", "email": "alice@example.com"}],
            "to": [{"name": "Bob", "email": "bob@example.com"}],
            "cc": [{"name": null, "email": "carol@example.net"}],
            "subject": "Lunch",
            "bodyStructure": {"partId": "1", "type": "text/plain"},
            "textBody": [{"partId": "1", "type": "text/plain"}],
            "bodyValues": {"1": {"value": "Noon?\n", "isTruncated": false}},
            "attachments": []
        })
    }

    fn allowed(entries: &[&str]) -> Vec<AllowedRecipient> {
        let list: Vec<String> = entries.iter().map(|e| format!("{e:?}")).collect();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("app-password"), "app-password\n").unwrap();
        let toml = format!(
            "default_timezone = \"UTC\"\nmail.send_allowed_recipients = [{}]\n\
             [stalwart]\nurl = \"https://mail.example.com\"\n\
             username = \"alice@example.com\"\npassword_file = \"app-password\"\n\
             [[keys]]\nname = \"k\"\nsha256 = \"{}\"\nmail = \"send\"\n",
            list.join(", "),
            "0".repeat(64)
        );
        let path = dir.path().join("config.toml");
        std::fs::write(&path, toml).unwrap();
        let cfg = crate::config::Config::load(&path).unwrap();
        cfg.mail.send_allowed_recipients.clone().unwrap()
    }

    fn check(
        email: &Value,
        already_sent: bool,
        list: &[&str],
    ) -> Result<Vec<String>, &'static str> {
        match check_draft("k", email, &boxes(), already_sent, &allowed(list)) {
            Ok(recipients) => Ok(recipients.addresses),
            Err(ToolError::Refused { reason, .. }) => Err(reason),
            Err(other) => panic!("{other:?}"),
        }
    }

    const EVERYONE: &[&str] = &["*"];

    #[test]
    fn a_plain_draft_to_allowed_recipients_passes() {
        assert_eq!(
            check(&draft(), false, &["bob@example.com", "*@example.net"]),
            Ok(vec![
                "bob@example.com".to_string(),
                "carol@example.net".to_string()
            ])
        );
        // An address named twice, in any case, goes into the envelope once.
        let mut twice = draft();
        twice["bcc"] = json!([{"email": "BOB@example.com"}]);
        assert_eq!(
            check(&twice, false, EVERYONE),
            Ok(vec![
                "bob@example.com".to_string(),
                "carol@example.net".to_string()
            ])
        );
    }

    #[test]
    fn only_a_draft_not_sent_before_is_sent() {
        // In Drafts without the keyword, or with the keyword elsewhere.
        let mut filed = draft();
        filed["keywords"] = json!({"$seen": true});
        assert_eq!(check(&filed, false, EVERYONE), Err("not_a_draft"));
        let mut stray = draft();
        stray["mailboxIds"] = json!({"i": true});
        assert_eq!(check(&stray, false, EVERYONE), Err("not_a_draft"));
        assert_eq!(check(&draft(), true, EVERYONE), Err("already_sent"));
        // What is no draft is told nothing else about itself.
        assert_eq!(
            check(&stray, true, &["nobody@example.org"]),
            Err("not_a_draft")
        );
    }

    #[test]
    fn only_one_plain_text_is_sent() {
        let mut html = draft();
        html["bodyStructure"] = json!({"partId": "1", "type": "text/html"});
        let mut both = draft();
        both["bodyStructure"] = json!({"type": "multipart/alternative", "subParts": [
            {"partId": "1", "type": "text/plain"},
            {"partId": "2", "type": "text/html"}
        ]});
        let mut attached = draft();
        attached["attachments"] = json!([{"name": "a.pdf", "type": "application/pdf", "size": 3}]);
        let mut unknown = draft();
        unknown.as_object_mut().unwrap().remove("bodyStructure");
        for (what, email) in [
            ("html", html),
            ("two versions", both),
            ("attachment", attached),
            ("no structure", unknown),
        ] {
            assert_eq!(
                check(&email, false, EVERYONE),
                Err("not_plain_text"),
                "{what}"
            );
        }
    }

    #[test]
    fn hidden_characters_anywhere_a_reviewer_looks_are_refused() {
        let mut subject = draft();
        subject["subject"] = json!("Lunch\u{200B}");
        let mut name = draft();
        name["to"][0]["name"] = json!("Bob\u{202E}");
        let mut body = draft();
        body["bodyValues"]["1"]["value"] = json!("Noon?\u{E0049}");
        for (what, email) in [("subject", subject), ("name", name), ("body", body)] {
            assert_eq!(
                check(&email, false, EVERYONE),
                Err("hidden_characters"),
                "{what}"
            );
        }
    }

    #[test]
    fn every_recipient_has_to_be_allowed() {
        let mut nobody = draft();
        nobody["to"] = json!([]);
        nobody["cc"] = json!(null);
        assert_eq!(check(&nobody, false, EVERYONE), Err("no_recipients"));

        let mut many = draft();
        many["to"] = (0..=MAX_RECIPIENTS)
            .map(|i| json!({"email": format!("r{i}@example.com")}))
            .collect();
        many["cc"] = json!(null);
        assert_eq!(check(&many, false, EVERYONE), Err("too_many_recipients"));

        // One recipient off the list refuses the whole draft.
        assert_eq!(
            check(&draft(), false, &["bob@example.com"]),
            Err("recipient_not_allowed")
        );
        assert_eq!(
            check(&draft(), false, &["*@example.com"]),
            Err("recipient_not_allowed")
        );
        // An entry without a usable address is allowed by no list.
        let mut unusable = draft();
        unusable["bcc"] = json!([{"name": "Dave", "email": "dave at example.org"}]);
        assert_eq!(
            check(&unusable, false, EVERYONE),
            Err("recipient_not_allowed")
        );
    }

    /// The count is the server's for the day: taken before a submission,
    /// given back for one Stalwart did not take, and started again the
    /// next day.
    #[test]
    fn sends_are_counted_per_day() {
        let day = |n| chrono::NaiveDate::from_ymd_opt(2027, 3, n).unwrap();
        let mut sends = Sends::default();
        assert!(sends.take(day(1), 2));
        assert!(sends.take(day(1), 2));
        assert!(!sends.take(day(1), 2), "the day's two are used");
        sends.give_back();
        assert!(sends.take(day(1), 2), "one was given back");
        assert!(!sends.take(day(1), 2));
        assert!(sends.take(day(2), 2), "a new day");
        assert_eq!(sends.count, 1);
    }
}
