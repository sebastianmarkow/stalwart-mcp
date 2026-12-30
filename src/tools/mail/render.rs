//! Mail as the tools return it: search entries, messages and threads, each
//! cut to fit the result budget.
//!
//! The budgets, in characters of the written JSON (a quote, a line break or
//! a control character takes more than one) unless they say bytes:
//!
//! | What | Bound |
//! |---|---|
//! | a list of entries (`fit`) | `RESULT_BUDGET_BYTES` less `LIST_RESERVE_BYTES`: 98,000 bytes |
//! | one message of get_email | `RESULT_BUDGET_CHARS` less `BUDGET_RESERVE`: 99,000 |
//! | its headers | 30 % of the message's budget; over that, the next of `LEVELS` |
//! | its body | what the headers leave, less 100 for the body's own fields |
//! | a body always shown whole | `ALWAYS_SHOWN_BODY_CHARS`: (99,000 x 70 % - 100) / 2 = 34,600 |
//! | one message of a thread | `THREAD_MESSAGE_CHARS`, its body `THREAD_BODY_CHARS` |
//! | one search entry | `SEARCH_ENTRY_CHARS`; over that, its short form |

use std::collections::BTreeSet;

use serde_json::{Value, json};

use super::CONTENT_WARNING;
use super::fetch::{Fetched, Read};
use super::mailboxes::{Mailboxes, has_keyword, mailbox_ids};
use crate::error::ToolError;
use crate::mailtext;
use crate::text::{cut, strip_invisible};
use crate::tools::{RESULT_BUDGET_CHARS, fit};

/// Recipients shown per message in a search result.
pub(super) const SEARCH_TO_MAX: usize = 10;

/// Entries of one address list, and attachments, shown by get_email.
pub(super) const ADDRESS_MAX: usize = 50;
/// Characters of a name, address or attachment name.
pub(super) const HEADER_CHARS: usize = 256;
/// Characters of a subject.
pub(super) const SUBJECT_CHARS: usize = 1000;
/// Messages of a thread that get_thread reads: the newest ones.
pub(super) const THREAD_MAX: usize = 50;
/// Characters of each body in a thread.
pub(super) const THREAD_BODY_CHARS: usize = 4000;
/// Characters of the preview in the short form of a search entry.
pub(super) const SHORT_PREVIEW_CHARS: usize = 100;
/// Characters of a preview in a search entry.
pub(super) const PREVIEW_CHARS: usize = 256;
/// Characters of body text a preview is made from (before white space is
/// collapsed).
pub(super) const PREVIEW_SOURCE_CHARS: usize = 2000;
/// Most characters one search entry may take; a larger one is shown in a
/// short form, so a page always has room for its entries.
pub(super) const SEARCH_ENTRY_CHARS: usize = 20_000;
/// Most characters one message of a thread may take.
pub(super) const THREAD_MESSAGE_CHARS: usize = 20_000;
/// Kept free of the result budget for the fields a tool adds around a
/// rendered message.
pub(super) const BUDGET_RESERVE: usize = 1000;

/// A JMAP address list as `[{"name", "email"}]`: at most `max` entries,
/// names and addresses of at most `chars` characters.
pub(super) fn addresses(list: &Value, max: usize, chars: usize) -> Value {
    let out: Vec<Value> = list
        .as_array()
        .map(|l| {
            l.iter()
                .take(max)
                .map(|a| json!({"name": capped(&a["name"], chars), "email": capped(&a["email"], chars)}))
                .collect()
        })
        .unwrap_or_default();
    Value::Array(out)
}

/// A string value without invisible characters, cut to `max` characters;
/// anything else as it is.
pub(super) fn capped(v: &Value, max: usize) -> Value {
    match v.as_str() {
        Some(text) => Value::String(cut(&strip_invisible(text), max)),
        None => v.clone(),
    }
}

/// The start of a message's visible text on one line. Made here, not taken
/// from Stalwart: its `preview` includes text hidden with CSS.
pub(super) fn preview_of(e: &Value, max_chars: usize) -> String {
    let body = email_body(e, PREVIEW_SOURCE_CHARS);
    let line = body.text.split_whitespace().collect::<Vec<_>>().join(" ");
    cut(&line, max_chars)
}

/// Whether an answer to the message goes elsewhere than to who it is from:
/// `Reply-To` names other addresses than `From`. Names, order and case of
/// the addresses do not count.
fn answers_go_elsewhere(e: &Value) -> bool {
    let emails = |field: &str| -> BTreeSet<Option<String>> {
        let list = e[field].as_array().into_iter().flatten();
        list.map(|a| a["email"].as_str().map(str::to_lowercase))
            .collect()
    };
    let reply_to = emails("replyTo");
    !reply_to.is_empty() && reply_to != emails("from")
}

/// One entry of a search result from an `Email/get` object. An entry that
/// would take more than `SEARCH_ENTRY_CHARS` (forged headers) is shown in
/// a short form, so a page never comes back empty for one oversized match.
pub(super) fn search_entry(m: &Fetched, boxes: &Mailboxes) -> Value {
    let e = &m.email;
    if m.read == Read::IdOnly {
        return json!({"id": e["id"], "too_large": true});
    }
    let elsewhere = answers_go_elsewhere(e);
    let entry = |caps: Caps, preview| {
        let mut entry = json!({
            "id": e["id"],
            "thread_id": e["threadId"],
            "mailboxes": boxes.of_message(e, caps.mailboxes),
            "from": addresses(&e["from"], caps.lists, caps.strings),
            "reply_to": elsewhere.then(|| addresses(&e["replyTo"], caps.lists, caps.strings)),
            "to": addresses(&e["to"], caps.lists, caps.strings),
            "subject": capped(&e["subject"], caps.subject),
            "received_at": e["receivedAt"],
            "preview": preview_of(e, preview),
            "unread": !has_keyword(e, "$seen"),
            "flagged": has_keyword(e, "$flagged"),
            "has_attachment": e["hasAttachment"],
            "size": e["size"],
        });
        if boxes.in_junk(e) {
            entry["in_junk"] = json!(true);
        }
        if m.read == Read::TextUnread {
            entry["too_large"] = json!(true);
        }
        entry
    };
    let normal = Caps {
        lists: SEARCH_TO_MAX,
        ..LEVELS[0]
    };
    let full = entry(normal, PREVIEW_CHARS);
    if json_chars(&full) <= SEARCH_ENTRY_CHARS {
        full
    } else {
        entry(LEVELS[LEVELS.len() - 1], SHORT_PREVIEW_CHARS)
    }
}

/// How much of a message's headers is shown.
#[derive(Clone, Copy)]
pub(super) struct Caps {
    /// Entries of each address list and of the attachments.
    lists: usize,
    /// Characters of a name, address or attachment name.
    strings: usize,
    /// Characters of the subject.
    subject: usize,
    /// Mailbox ids.
    mailboxes: usize,
}

/// From what a message normally gets to what is left when its headers are
/// oversized. The last level takes about 6,000 characters at the very most.
pub(super) const LEVELS: [Caps; 4] = [
    Caps {
        lists: ADDRESS_MAX,
        strings: HEADER_CHARS,
        subject: SUBJECT_CHARS,
        mailboxes: 100,
    },
    Caps {
        lists: 10,
        strings: HEADER_CHARS,
        subject: SUBJECT_CHARS,
        mailboxes: 100,
    },
    Caps {
        lists: 3,
        strings: 100,
        subject: 300,
        mailboxes: 10,
    },
    Caps {
        lists: 1,
        strings: 50,
        subject: 100,
        mailboxes: 3,
    },
];

/// The level get_thread starts at: lists of at most 10.
pub(super) const THREAD_LEVEL: usize = 1;

pub(super) fn json_chars(v: &Value) -> usize {
    v.to_string().chars().count()
}

pub(super) fn is_type(part: &Value, kind: &str) -> bool {
    part["type"]
        .as_str()
        .is_some_and(|t| t.eq_ignore_ascii_case(kind))
}

/// The part ids of the leaves under `node` of a `bodyStructure`.
pub(super) fn leaf_ids<'a>(node: &'a Value, out: &mut Vec<&'a str>) {
    match node["subParts"].as_array() {
        Some(children) if !children.is_empty() => children.iter().for_each(|c| leaf_ids(c, out)),
        _ => out.extend(node["partId"].as_str()),
    }
}

/// Collects into `dropped` the ids of the listed parts that a mail client
/// does not show: within one `multipart/alternative`, every branch but the
/// last that offers the kind in use (HTML when a listed part under it is
/// HTML, else plain text). RFC 2046, section 5.1.4: the alternatives say
/// the same thing in different forms, the last one a client can show is
/// the one to show.
pub(super) fn superseded<'a>(node: &'a Value, listed: &[&'a Value], dropped: &mut Vec<&'a str>) {
    let Some(children) = node["subParts"].as_array() else {
        return;
    };
    if is_type(node, "multipart/alternative") {
        // Per branch: the listed parts under it.
        let branches: Vec<Vec<&Value>> = children
            .iter()
            .map(|child| {
                let mut ids = Vec::new();
                leaf_ids(child, &mut ids);
                listed
                    .iter()
                    .copied()
                    .filter(|p| p["partId"].as_str().is_some_and(|id| ids.contains(&id)))
                    .collect()
            })
            .collect();
        let html = branches.iter().flatten().any(|p| is_type(p, "text/html"));
        let offers = |branch: &Vec<&Value>| {
            branch
                .iter()
                .any(|p| is_type(p, if html { "text/html" } else { "text/plain" }))
        };
        if let Some(last) = branches.iter().rposition(offers) {
            for (i, branch) in branches.iter().enumerate() {
                if i != last {
                    dropped.extend(branch.iter().filter_map(|p| p["partId"].as_str()));
                }
            }
        }
    }
    for child in children {
        superseded(child, listed, dropped);
    }
}

/// The parts a message's text is read from: its HTML version when it has
/// one (what a human reading it is shown; `htmlBody` with an HTML part),
/// else its plain text. Of several alternatives of that kind, only the
/// last (`superseded`).
pub(super) fn body_parts(e: &Value) -> Vec<&Value> {
    let parts = |key: &str| e[key].as_array().map(Vec::as_slice).unwrap_or_default();
    let html = parts("htmlBody");
    let has_html = html.iter().any(|p| is_type(p, "text/html"));
    let listed: Vec<&Value> = if has_html { html } else { parts("textBody") }
        .iter()
        .collect();
    let mut dropped = Vec::new();
    superseded(&e["bodyStructure"], &listed, &mut dropped);
    listed
        .into_iter()
        .filter(|p| !p["partId"].as_str().is_some_and(|id| dropped.contains(&id)))
        .collect()
}

/// The body text of an `Email/get` object, cut to `max_chars` characters.
pub(super) fn email_body(e: &Value, max_chars: usize) -> mailtext::Body {
    let parts: Vec<mailtext::Part> = body_parts(e)
        .into_iter()
        .filter_map(|p| {
            let value = &e["bodyValues"][p["partId"].as_str()?];
            Some(mailtext::Part {
                content_type: p["type"].as_str().unwrap_or("text/plain"),
                value: value["value"].as_str()?,
                truncated: value["isTruncated"] == true,
            })
        })
        .collect();
    mailtext::body(&parts, max_chars)
}

/// Everything of a message but its body, and its attachments (name, type
/// and size; blob ids are not passed on).
pub(super) fn email_headers(
    e: &Value,
    caps: Caps,
    boxes: &Mailboxes,
) -> (serde_json::Map<String, Value>, Value) {
    let attachments: Vec<Value> = e["attachments"]
        .as_array()
        .map(|l| {
            l.iter()
                .take(caps.lists)
                .map(|a| {
                    json!({
                        "name": capped(&a["name"], caps.strings),
                        "type": capped(&a["type"], caps.strings),
                        "size": a["size"],
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let list = |field: &str| addresses(&e[field], caps.lists, caps.strings);
    let mut headers = json!({
        // Where this is filed, before what it says about itself.
        "mailbox_role": boxes.role_of(e),
        "id": e["id"],
        "thread_id": e["threadId"],
        "mailbox_ids": mailbox_ids(e, caps.mailboxes),
        "from": list("from"),
        "to": list("to"),
        "cc": list("cc"),
        "bcc": list("bcc"),
        "reply_to": list("replyTo"),
        "subject": capped(&e["subject"], caps.subject),
        "sent_at": e["sentAt"],
        "received_at": e["receivedAt"],
        "unread": !has_keyword(e, "$seen"),
        "flagged": has_keyword(e, "$flagged"),
        "size": e["size"],
    });
    // A reader must be able to tell a cut list of recipients from a
    // complete one.
    let cut = |field: &str| e[field].as_array().is_some_and(|l| l.len() > caps.lists);
    if ["to", "cc", "bcc"].into_iter().any(cut) {
        headers["recipients_truncated"] = json!(true);
    }
    match headers {
        Value::Object(map) => (map, Value::Array(attachments)),
        _ => (serde_json::Map::new(), Value::Array(attachments)),
    }
}

/// One message as the tools return it, from an `Email/get` object, in at
/// most `budget` characters once written as JSON (where quotes, line breaks
/// and control characters take more than one character each).
///
/// The headers give way first: while they take more than their share of
/// the budget, the lists and strings are cut to the next level, starting at
/// `level`. The body, cut to `max_body_chars` characters, then gets the
/// room that is left, so oversized headers cannot empty it.
pub(super) fn email_within(
    m: &Fetched,
    max_body_chars: usize,
    budget: usize,
    level: usize,
    boxes: &Mailboxes,
) -> Value {
    let body = email_body(&m.email, max_body_chars);
    email_with(m, body, false, budget, level, boxes)
}

/// As `email_within`, with the body text given: `body`, which is the
/// message's own words without the history it quoted at its end when
/// `quoted_trimmed` says so (`thread_json`).
fn email_with(
    m: &Fetched,
    mut body: mailtext::Body,
    quoted_trimmed: bool,
    budget: usize,
    level: usize,
    boxes: &Mailboxes,
) -> Value {
    let e = &m.email;
    if m.read == Read::IdOnly {
        return json!({
            "id": e["id"],
            "too_large": true,
            "body": "",
            "body_source": "none",
            "body_truncated": true,
        });
    }
    let header_share = budget / 10 * 3;
    let mut level = level.min(LEVELS.len() - 1);
    let size = |(headers, attachments): &(serde_json::Map<String, Value>, Value)| {
        headers
            .iter()
            .map(|(k, v)| k.len() + json_chars(v) + 4)
            .sum::<usize>()
            + json_chars(attachments)
    };
    let mut headers = email_headers(e, LEVELS[level], boxes);
    while size(&headers) > header_share && level + 1 < LEVELS.len() {
        level += 1;
        headers = email_headers(e, LEVELS[level], boxes);
    }
    // Room for the body text; 100 characters cover the body's own fields.
    let room = budget.saturating_sub(size(&headers) + 100);
    loop {
        let written = json_chars(&json!(body.text));
        if written <= room || body.text.is_empty() {
            break;
        }
        // Shrink in proportion; where the escapes sit unevenly, another
        // round follows.
        let kept = body.text.chars().count();
        let keep = (kept * room / written).min(kept - 1);
        let cut = body.text.char_indices().nth(keep).map_or(0, |(i, _)| i);
        body.text.truncate(cut);
        body.truncated = true;
    }
    let (mut out, attachments) = headers;
    if boxes.in_junk(e) {
        out.insert("in_junk".into(), json!(true));
    }
    if m.read == Read::TextUnread {
        // Its text was not read: nothing of it is shown, and it says so.
        out.insert("too_large".into(), json!(true));
        body.truncated = true;
    }
    out.insert("body".into(), json!(body.text));
    out.insert("body_source".into(), json!(body.source));
    out.insert("body_truncated".into(), json!(body.truncated));
    if quoted_trimmed {
        out.insert("quoted_trimmed".into(), json!(true));
    }
    out.insert("attachments".into(), attachments);
    Value::Object(out)
}

/// How much more of a body than a thread shows is read, to find the end
/// of a message's own words before the history it quotes.
const QUOTE_READ_FACTOR: usize = 4;

/// What a line of a quoted block quotes: the line without its `>` marks
/// and the white space around them.
fn quoted_text(line: &str) -> &str {
    line.trim_start_matches(|c: char| c == '>' || c.is_whitespace())
        .trim_end()
}

/// `text` without the history it quotes at its end, if it ends in that.
///
/// The candidate is the last block of lines that start with `>` (blank
/// lines among and after them included). It is history only when the
/// conversation holds what it quotes: its first line that quotes anything
/// occurs in one of `earlier`, the bodies of the earlier messages shown.
/// A block that quotes something else (figures from a letter, an error
/// message) is the message's own content and stays, and so does a quote
/// that the message goes on after: it is answered in line.
///
/// With the block goes the attribution above it: a line that ends in a
/// colon ("On ... wrote:"), also when it began on the line before, with
/// "On " and without the end of a sentence. None when nothing is taken
/// out, or when nothing would be left.
pub(super) fn without_trailing_quote(text: &str, earlier: &[String]) -> Option<String> {
    let lines: Vec<&str> = text.lines().collect();
    let blank = |line: &str| line.trim().is_empty();
    let mut end = lines.len();
    while end > 0 && (lines[end - 1].starts_with('>') || blank(lines[end - 1])) {
        end -= 1;
    }
    let first_quoted = lines[end..]
        .iter()
        .map(|line| quoted_text(line))
        .find(|quoted| !quoted.is_empty())?;
    if !earlier.iter().any(|body| body.contains(first_quoted)) {
        return None;
    }
    // The attribution: the line above the quote, if it ends in a colon.
    if end > 0 && lines[end - 1].trim_end().ends_with(':') {
        let wrapped = !lines[end - 1].starts_with("On ");
        end -= 1;
        // "On <date>, <name>" on one line and "<address> wrote:" on the
        // next; a sentence that starts with "On" is no part of it.
        let begins_it = |line: &str| {
            line.starts_with("On ") && !line.trim_end().ends_with(['.', '!', '?', ':'])
        };
        if wrapped && end > 0 && begins_it(lines[end - 1]) {
            end -= 1;
        }
    }
    while end > 0 && blank(lines[end - 1]) {
        end -= 1;
    }
    if end == 0 {
        return None;
    }
    let mut own = lines[..end].join("\n");
    own.push('\n');
    Some(own)
}

/// Characters of body text get_email can always return in full when
/// asked for them, whatever the text (a quote, a backslash and a line feed
/// each take two characters in a result) and however large the headers:
/// the headers take at most their share of the budget, the rest is the
/// body's.
pub(in crate::tools) const ALWAYS_SHOWN_BODY_CHARS: usize =
    ((RESULT_BUDGET_CHARS - BUDGET_RESERVE) / 10 * 7 - 100) / 2;

/// A message for get_email: within the result budget, less the room kept
/// for the fields around it.
pub(super) fn email_within_budget(m: &Fetched, max_body_chars: usize, boxes: &Mailboxes) -> Value {
    email_within(
        m,
        max_body_chars,
        RESULT_BUDGET_CHARS - BUDGET_RESERVE,
        0,
        boxes,
    )
}

/// Runs `work` on a thread for blocking work and waits for it. Turning a
/// message into text (reading its HTML, cutting it to size) can take long
/// for a large message; on a runtime thread it would hold up every other
/// request meanwhile.
pub(in crate::tools) async fn off_the_runtime<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, ToolError> {
    tokio::task::spawn_blocking(work).await.map_err(|_| {
        tracing::warn!("work on a thread of its own failed");
        ToolError::Upstream
    })
}

/// A fetched message as get_email returns it; `tz` is the zone of its
/// `receivedAt`.
pub(in crate::tools) fn email_result(
    email: &Fetched,
    max_body_chars: usize,
    boxes: &Mailboxes,
    tz: chrono_tz::Tz,
) -> serde_json::Map<String, Value> {
    let mut out = serde_json::Map::new();
    out.insert("content_warning".into(), json!(CONTENT_WARNING));
    out.insert("time_zone".into(), json!(tz.name()));
    if let Value::Object(fields) = email_within_budget(email, max_body_chars, boxes) {
        out.extend(fields);
    }
    out
}

/// A new draft as create_draft returns it: who it is from and to, and its
/// subject. Its body is the caller's own text and is not sent back.
pub(in crate::tools) fn draft_result(
    draft: &Fetched,
    boxes: &Mailboxes,
) -> serde_json::Map<String, Value> {
    let (mut headers, _) = email_headers(&draft.email, LEVELS[0], boxes);
    let mut out = serde_json::Map::new();
    out.insert("content_warning".into(), json!(CONTENT_WARNING));
    for field in ["id", "from", "to", "cc", "bcc", "subject"] {
        if let Some(value) = headers.remove(field) {
            out.insert(field.into(), value);
        }
    }
    out
}

/// The result of get_thread from the fetched messages of a thread of
/// `total` messages: oldest first, bodies cut, each message within its own
/// budget (so no single one can take the whole result); when they do not
/// fit the result budget together, the oldest are left out. `tz` is the
/// zone of every `receivedAt`.
pub(super) fn thread_json(
    id: &str,
    total: usize,
    fetched: &[Fetched],
    boxes: &Mailboxes,
    tz: chrono_tz::Tz,
) -> Value {
    let mut newest_first: Vec<&Fetched> = fetched.iter().collect();
    // By instant: as text, local times are out of order in the hour that
    // the end of summer time repeats.
    newest_first.sort_by_cached_key(|m| {
        let received = m.email["receivedAt"].as_str();
        std::cmp::Reverse(received.and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok()))
    });
    // Each body once, read past what is shown: converting a message to
    // text is the costly part, and a message that loses its quoted history
    // gets the room for its own words.
    let read = THREAD_BODY_CHARS.saturating_mul(QUOTE_READ_FACTOR);
    let bodies: Vec<mailtext::Body> = newest_first
        .iter()
        .map(|m| email_body(&m.email, read))
        .collect();
    // The messages from the newest to `oldest`, oldest first. The oldest
    // one shown is whole. A later one loses the block it quotes at its end
    // when an earlier body shown here holds what the block quotes.
    let render = |oldest: usize| -> Vec<Value> {
        let mut shown: Vec<String> = Vec::new();
        let mut rendered: Vec<Value> = Vec::new();
        for at in (0..=oldest.min(newest_first.len().saturating_sub(1))).rev() {
            let Some((m, body)) = newest_first.get(at).zip(bodies.get(at)) else {
                continue;
            };
            let own = without_trailing_quote(&body.text, &shown);
            let trimmed = own.is_some();
            let mut text = own.unwrap_or_else(|| body.text.clone());
            let mut truncated = body.truncated;
            if let Some((cut, _)) = text.char_indices().nth(THREAD_BODY_CHARS) {
                text.truncate(cut);
                truncated = true;
            }
            let body = mailtext::Body {
                text,
                source: body.source,
                truncated,
            };
            let value = email_with(m, body, trimmed, THREAD_MESSAGE_CHARS, THREAD_LEVEL, boxes);
            shown.push(value["body"].as_str().unwrap_or_default().to_string());
            rendered.push(value);
        }
        rendered.reverse();
        rendered
    };
    // When the oldest do not fit, the oldest that does is the one shown
    // whole, and what the others quote is looked for anew.
    let mut oldest = newest_first.len().saturating_sub(1);
    let mut emails = loop {
        let (kept, _) = fit(render(oldest), THREAD_MAX);
        if kept.len() > oldest || kept.is_empty() {
            break kept;
        }
        oldest = kept.len() - 1;
    };
    emails.reverse();
    json!({
        "content_warning": CONTENT_WARNING,
        "time_zone": tz.name(),
        "id": id,
        "total": total,
        "truncated": emails.len() < total,
        "emails": emails,
    })
}

#[cfg(test)]
mod quote_tests {
    use super::*;

    /// As a later message of a conversation whose earlier messages say
    /// what every quote in these tests quotes.
    fn own(text: &str) -> Option<String> {
        let earlier = [
            "Shall we?\n\nBob\n".to_string(),
            "Sollen wir?\n".to_string(),
            "one two\nsecond\nquoted\nonly a quote\n".to_string(),
        ];
        without_trailing_quote(text, &earlier)
    }

    #[test]
    fn a_trailing_quote_goes_with_its_attribution() {
        assert_eq!(
            own(
                "Fine by me.\n\nOn Mon, 2 Nov 2026, Bob <bob@example.com> wrote:\n> Shall we?\n> \n> Bob\n"
            ),
            Some("Fine by me.\n".into())
        );
        // No attribution: the quote alone.
        assert_eq!(own("Yes.\n\n> Shall we?\n"), Some("Yes.\n".into()));
        // Blank lines among and after the quoted lines belong to it.
        assert_eq!(
            own("Yes.\n> one\n\n> two\n>> three\n\n\n"),
            Some("Yes.\n".into())
        );
        // An attribution that runs over two lines.
        assert_eq!(
            own(
                "Yes.\n\nOn Mon, 2 Nov 2026 at 09:00, Bob Example\n<bob@example.com> wrote:\n> Shall we?"
            ),
            Some("Yes.\n".into())
        );
        // In another language it still ends in a colon.
        assert_eq!(
            own("Ja.\n\nAm 02.11.2026 um 09:00 schrieb Bob:\n> Sollen wir?\n"),
            Some("Ja.\n".into())
        );
        // Line ends as mail has them.
        assert_eq!(
            own("Yes.\r\n\r\nBob wrote:\r\n> Shall we?\r\n"),
            Some("Yes.".to_string() + "\n")
        );
    }

    #[test]
    fn what_is_no_trailing_quote_stays() {
        for text in [
            "",
            "Just words.\n",
            "A line ending in a colon:\n\nand more words.\n",
            // A quote the message goes on after is answered in line.
            "> Shall we?\n\nYes, let us.\n",
            "On Monday Bob wrote:\n> Shall we?\n\nYes.\n",
            // Not at the start of a line: no quote.
            "Use a > b here.\n  > indented, so no quote\n",
            // Nothing would be left.
            "> only a quote\n> and more\n",
            "Bob wrote:\n> only a quote\n",
            "\n\n> only a quote\n",
        ] {
            assert_eq!(own(text), None, "{text:?}");
        }
        // Only the last block goes; an earlier one, answered, stays.
        assert_eq!(
            own("> first\n\nAnswer.\n\n> second\n"),
            Some("> first\n\nAnswer.\n".into())
        );
        // A line above the quote that is no attribution stays.
        assert_eq!(own("See below.\n> quoted\n"), Some("See below.\n".into()));
    }

    fn message(id: &str, received: &str, body: &str) -> Fetched {
        Fetched {
            email: json!({
                "id": id, "threadId": "t", "receivedAt": received,
                "textBody": [{"partId": "1", "type": "text/plain"}],
                "bodyValues": {"1": {"value": body}}
            }),
            read: Read::Whole,
        }
    }

    #[test]
    fn a_thread_is_in_the_order_its_messages_arrived() {
        // 00:30 and 01:10 UTC, in the hour that Berlin has twice.
        let thread = [
            message("m0", "2026-10-25T02:30:00+02:00", "first"),
            message("m1", "2026-10-25T02:10:00+01:00", "second"),
        ];
        let out = thread_json(
            "t",
            2,
            &thread,
            &Mailboxes::default(),
            chrono_tz::Europe::Berlin,
        );
        let ids: Vec<&Value> = (0..2).map(|n| &out["emails"][n]["id"]).collect();
        assert_eq!(ids, ["m0", "m1"]);
        assert_eq!(out["time_zone"], "Europe/Berlin");
    }

    /// The second message of a thread of two: `first`, then `reply`.
    fn reply_in_thread(first: &str, reply: &str) -> Value {
        let thread = [
            message("m0", "2026-11-02T10:00:00Z", first),
            message("m1", "2026-11-02T11:00:00Z", reply),
        ];
        let out = thread_json("t", 2, &thread, &Mailboxes::default(), chrono_tz::UTC);
        assert_eq!(out["emails"][0]["body"], first, "the first is whole");
        out["emails"][1].clone()
    }

    /// A block of `>` lines at the end of a message is history only when
    /// the thread holds what it quotes. Anything else is the message's own
    /// content, set off the same way, and stays.
    #[test]
    fn a_quoted_block_that_is_no_history_stays() {
        for reply in [
            "Sure.\n\nUse these, copied from the bank letter:\n> IBAN DE00 1234\n> BIC ABCDEFGH\n",
            "Hi Bob,\n\nHere is the error I get:\n> panic at line 3\n",
            "Fine.\n\nOn Monday we ship.\nThe log says:\n> all green\n",
        ] {
            let shown = reply_in_thread("Can you send me what you have?\n", reply);
            assert_eq!(shown["body"], reply, "{reply:?}");
            assert!(shown.get("quoted_trimmed").is_none(), "{reply:?}");
        }
    }

    /// A reply that quotes the message before it is still trimmed, with
    /// its attribution; a sentence above that only starts like one stays.
    #[test]
    fn a_reply_that_quotes_the_previous_message_is_trimmed() {
        let first = "Can you send me what you have?\n\nBob\n";
        for (reply, own) in [
            (
                "Here it is.\n\nOn Mon, 2 Nov 2026, Bob <bob@example.com> wrote:\n> Can you send me what you have?\n>\n> Bob\n",
                "Here it is.\n",
            ),
            (
                "Here it is.\n\nOn Mon, 2 Nov 2026 at 10:00, Bob Example\n<bob@example.com> wrote:\n>> older still\n> Can you send me what you have?\n",
                "Here it is.\n\nOn Mon, 2 Nov 2026 at 10:00, Bob Example\n<bob@example.com> wrote:\n>> older still\n> Can you send me what you have?\n",
            ),
            (
                "On Monday we ship.\nBob wrote:\n>   Can you send me what you have?  \n",
                "On Monday we ship.\n",
            ),
            ("Yes.\n> Bob\n", "Yes.\n"),
        ] {
            let shown = reply_in_thread(first, reply);
            assert_eq!(shown["body"], own, "{reply:?}");
            assert_eq!(shown["quoted_trimmed"] == true, own != reply, "{reply:?}");
        }
    }

    /// In a thread the oldest message shown is whole and the later ones
    /// lose the history at their end; where the oldest do not fit, the
    /// oldest that does is the one shown whole.
    #[test]
    fn a_thread_trims_all_but_the_oldest_message_shown() {
        let boxes = Mailboxes::default();
        let quoting = "Own words.\n\nBob wrote:\n> Own words.\n";
        let thread: Vec<Fetched> = (0..3)
            .map(|n| {
                message(
                    &format!("m{n}"),
                    &format!("2026-11-02T1{n}:00:00Z"),
                    quoting,
                )
            })
            .collect();
        let out = thread_json("t", 3, &thread, &boxes, chrono_tz::UTC);
        let emails = out["emails"].as_array().unwrap();
        assert_eq!(emails[0]["id"], "m0");
        assert_eq!(emails[0]["body"], quoting);
        assert!(emails[0].get("quoted_trimmed").is_none());
        for later in &emails[1..] {
            assert_eq!(later["body"], "Own words.\n");
            assert_eq!(later["quoted_trimmed"], true);
        }
        // Long messages that quote the one before at length: 30 of 4,000 shown
        // characters each do not fit in one result, the newest do.
        let long = format!(
            "{}\n\nBob wrote:\n> {}\n",
            "w".repeat(3990),
            "w".repeat(900)
        );
        let many: Vec<Fetched> = (0..30)
            .map(|n| {
                message(
                    &format!("m{n:02}"),
                    &format!("2026-11-02T10:{n:02}:00Z"),
                    &long,
                )
            })
            .collect();
        let out = thread_json("t", 30, &many, &boxes, chrono_tz::UTC);
        let emails = out["emails"].as_array().unwrap();
        assert!(emails.len() < 30 && emails.len() > 10, "{}", emails.len());
        assert_eq!(out["truncated"], true);
        assert!(out.to_string().len() <= RESULT_BUDGET_CHARS);
        assert_eq!(emails.last().unwrap()["id"], "m29", "the newest are kept");
        assert!(emails[0].get("quoted_trimmed").is_none(), "shown whole");
        // Whole means not trimmed: it is cut where every body of a thread
        // is, in the middle of what it quotes.
        let whole = emails[0]["body"].as_str().unwrap();
        assert_eq!(whole.chars().count(), THREAD_BODY_CHARS);
        assert!(whole.ends_with("Bob wrot"), "{}", &whole[3980..]);
        assert_eq!(emails[0]["body_truncated"], true);
        assert!(emails[1..].iter().all(|m| m["quoted_trimmed"] == true));
        // What is left of a trimmed message gets the room the quote took.
        let own = emails[1]["body"].as_str().unwrap();
        assert_eq!(own.chars().count(), 3991, "its own words, whole");
        assert_eq!(emails[1]["body_truncated"], false);
    }
}
