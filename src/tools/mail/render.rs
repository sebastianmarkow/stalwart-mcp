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
/// Message ids shown per header (`message_id`, `in_reply_to`).
pub(super) const MESSAGE_ID_MAX: usize = 10;
/// Characters of a name, address, message id or attachment name.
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

/// A list of strings (message ids), cut in number and length.
pub(super) fn capped_list(v: &Value, max_entries: usize, max_chars: usize) -> Value {
    let out: Vec<Value> = v
        .as_array()
        .map(|l| {
            l.iter()
                .take(max_entries)
                .map(|x| capped(x, max_chars))
                .collect()
        })
        .unwrap_or_default();
    Value::Array(out)
}

/// The start of a message's visible text on one line. Made here, not taken
/// from Stalwart: its `preview` includes text hidden with CSS.
pub(super) fn preview_of(e: &Value, max_chars: usize) -> String {
    let body = email_body(e, PREVIEW_SOURCE_CHARS);
    let line = body.text.split_whitespace().collect::<Vec<_>>().join(" ");
    cut(&line, max_chars)
}

/// One entry of a search result from an `Email/get` object. An entry that
/// would take more than `SEARCH_ENTRY_CHARS` (forged headers) is shown in
/// a short form, so a page never comes back empty for one oversized match.
pub(super) fn search_entry(m: &Fetched, boxes: &Mailboxes) -> Value {
    let e = &m.email;
    if m.read == Read::IdOnly {
        return json!({"id": e["id"], "too_large": true});
    }
    let entry = |caps: Caps, preview| {
        let mut entry = json!({
            "id": e["id"],
            "thread_id": e["threadId"],
            "mailbox_ids": mailbox_ids(e, caps.mailboxes),
            "from": addresses(&e["from"], caps.lists, caps.strings),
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
    /// Entries of `message_id` and `in_reply_to`.
    ids: usize,
    /// Characters of a name, address, message id or attachment name.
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
        ids: MESSAGE_ID_MAX,
        strings: HEADER_CHARS,
        subject: SUBJECT_CHARS,
        mailboxes: 100,
    },
    Caps {
        lists: 10,
        ids: 3,
        strings: HEADER_CHARS,
        subject: SUBJECT_CHARS,
        mailboxes: 100,
    },
    Caps {
        lists: 3,
        ids: 1,
        strings: 100,
        subject: 300,
        mailboxes: 10,
    },
    Caps {
        lists: 1,
        ids: 1,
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
    // How many recipients the message has, whatever is shown of them: a
    // reader must be able to tell a cut list from a complete one.
    let total = |field: &str| e[field].as_array().map_or(0, Vec::len);
    let totals = ["to", "cc", "bcc"].map(total);
    let headers = json!({
        // Where this comes from, before what it says about itself.
        "provenance": {
            "source": "email",
            "trusted": false,
            "mailbox_role": boxes.role_of(e),
        },
        "id": e["id"],
        "thread_id": e["threadId"],
        "mailbox_ids": mailbox_ids(e, caps.mailboxes),
        "message_id": capped_list(&e["messageId"], caps.ids, caps.strings),
        "in_reply_to": capped_list(&e["inReplyTo"], caps.ids, caps.strings),
        "from": list("from"),
        "to": list("to"),
        "cc": list("cc"),
        "bcc": list("bcc"),
        "recipient_totals": {"to": totals[0], "cc": totals[1], "bcc": totals[2]},
        "recipients_truncated": totals.iter().any(|n| *n > caps.lists),
        "reply_to": list("replyTo"),
        "subject": capped(&e["subject"], caps.subject),
        "sent_at": e["sentAt"],
        "received_at": e["receivedAt"],
        "unread": !has_keyword(e, "$seen"),
        "flagged": has_keyword(e, "$flagged"),
        "size": e["size"],
    });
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
    let mut body = email_body(e, max_body_chars);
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
    out.insert("attachments".into(), attachments);
    Value::Object(out)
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
        tracing::warn!("rendering a message failed");
        ToolError::Upstream
    })
}

/// A fetched message as get_email returns it.
pub(in crate::tools) fn email_result(
    email: &Fetched,
    max_body_chars: usize,
    boxes: &Mailboxes,
) -> serde_json::Map<String, Value> {
    let mut out = serde_json::Map::new();
    out.insert("content_warning".into(), json!(CONTENT_WARNING));
    if let Value::Object(fields) = email_within_budget(email, max_body_chars, boxes) {
        out.extend(fields);
    }
    out
}

/// The result of get_thread from the fetched messages of a thread of
/// `total` messages: oldest first, bodies cut, each message within its own
/// budget (so no single one can take the whole result); when they do not
/// fit the result budget together, the oldest are left out.
pub(super) fn thread_json(id: &str, total: usize, fetched: &[Fetched], boxes: &Mailboxes) -> Value {
    let mut newest_first: Vec<&Fetched> = fetched.iter().collect();
    newest_first.sort_by(|a, b| {
        let received = |m: &Fetched| {
            m.email["receivedAt"]
                .as_str()
                .unwrap_or_default()
                .to_string()
        };
        received(b).cmp(&received(a))
    });
    let rendered: Vec<Value> = newest_first
        .into_iter()
        .map(|m| {
            email_within(
                m,
                THREAD_BODY_CHARS,
                THREAD_MESSAGE_CHARS,
                THREAD_LEVEL,
                boxes,
            )
        })
        .collect();
    let (mut emails, _) = fit(rendered, THREAD_MAX);
    emails.reverse();
    json!({
        "content_warning": CONTENT_WARNING,
        "id": id,
        "total": total,
        "truncated": emails.len() < total,
        "emails": emails,
    })
}
