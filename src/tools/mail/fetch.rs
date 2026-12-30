//! Reading messages from Stalwart under its size limits.
//!
//! A page or a thread is read in two requests. The first asks for every
//! message without its body values (`structures`). The second asks for the
//! values of the messages whose text can be read (`add_values`), each value
//! cut so that all of them together stay within `VALUE_BUDGET_BYTES`.
//!
//! When an answer is larger than this server reads, each message of that
//! request is asked for alone (`email_get`). One that is still too large is
//! marked: `Read::IdOnly` when even its headers were, `Read::TextUnread`
//! when its text was. A message with too many text parts (`PART_LIMIT`
//! alone, `mailtext::MAX_PARTS` among others) is never asked for its
//! values, so it cannot shrink the share of its neighbours.

use serde_json::{Value, json};

use super::list;
use crate::error::ToolError;
use crate::jmap::Jmap;
use crate::mailtext;
use crate::tools::Ctx;

/// Bytes of one body part asked of Stalwart. An HTML part has to be
/// converted before it can be cut, so the cut to characters happens here.
pub(in crate::tools) const MAX_BODY_VALUE_BYTES: u32 = 1_000_000;

/// Bytes of each body part asked of Stalwart to make a preview from.
pub(super) const PREVIEW_VALUE_BYTES: u32 = 32_768;
/// Bytes of one body part asked of Stalwart for a thread: its bodies are
/// cut to a few thousand characters anyway.
pub(super) const THREAD_BODY_VALUE_BYTES: u32 = 128_000;
/// What a search reads of each message.
pub(super) const SEARCH_PROPERTIES: [&str; 11] = [
    "id",
    "threadId",
    "mailboxIds",
    "keywords",
    "from",
    "to",
    "replyTo",
    "subject",
    "receivedAt",
    "hasAttachment",
    "size",
];

/// What it reads besides to make previews (body values come separately).
pub(super) const PREVIEW_PROPERTIES: [&str; 3] = ["textBody", "htmlBody", "bodyStructure"];

/// What the tools read of a whole message (body values come separately).
pub(super) const MESSAGE_PROPERTIES: [&str; 17] = [
    "id",
    "threadId",
    "mailboxIds",
    "keywords",
    "from",
    "to",
    "cc",
    "bcc",
    "replyTo",
    "subject",
    "sentAt",
    "receivedAt",
    "size",
    "textBody",
    "htmlBody",
    "bodyStructure",
    "attachments",
];

/// Raw bytes of body values asked of Stalwart for one tool call. A value
/// grows when Stalwart writes it as JSON: a control character takes six
/// bytes, a quote two. Six times this is 24 MiB, which with the rest of an
/// answer stays under the 32 MiB this server reads. It is also the most
/// text one call converts.
pub(super) const VALUE_BUDGET_BYTES: usize = 4 * 1024 * 1024;
const _: () =
    assert!(VALUE_BUDGET_BYTES * 6 + 4 * 1024 * 1024 <= crate::upstream::MAX_RESPONSE_BYTES);

/// Text parts of a message read by itself whose values are asked for. A
/// message with more is shown without its text and marked `too_large`.
/// Read together with others, a message may have `mailtext::MAX_PARTS`.
pub(super) const PART_LIMIT: usize = 1000;

/// How much of a fetched message could be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::tools) enum Read {
    /// Its headers and its text.
    Whole,
    /// Its headers; the text was too large to read.
    TextUnread,
    /// Nothing but its id: even the headers were too large to read.
    IdOnly,
}

/// A message as fetched: the `Email/get` object and how much of it that
/// is. Both kinds of unread message are shown with `too_large: true`.
#[derive(Clone, Debug)]
pub(in crate::tools) struct Fetched {
    pub(in crate::tools) email: Value,
    pub(in crate::tools) read: Read,
}

pub(super) fn id_strings(ids: &[Value]) -> Vec<String> {
    ids.iter()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect()
}

/// `Email/get` of `ids` with the further arguments `args`, by id.
///
/// One message cannot make this fail: when Stalwart's answer is larger
/// than this server reads, each message is asked for alone, and one that
/// is too large by itself is `None`. Ids Stalwart does not know are left
/// out.
pub(super) async fn email_get(
    jmap: &Jmap,
    ids: &[String],
    args: &Value,
) -> Result<std::collections::HashMap<String, Option<Value>>, ToolError> {
    let mut found = std::collections::HashMap::new();
    let mut requests: Vec<&[String]> = Vec::from_iter((!ids.is_empty()).then_some(ids));
    while let Some(asked) = requests.pop() {
        let mut args = args.clone();
        args["ids"] = json!(asked);
        match jmap.call(vec![("Email/get", args)]).await {
            Ok(responses) => {
                for e in list(&responses[0], "list")? {
                    if let Some(id) = e["id"].as_str() {
                        found.insert(id.to_string(), Some(e.clone()));
                    }
                }
            }
            Err(ToolError::UpstreamTooLarge) if asked.len() > 1 => {
                requests.extend(asked.chunks(1));
            }
            Err(ToolError::UpstreamTooLarge) => {
                tracing::warn!("a message is too large to read");
                found.insert(asked[0].clone(), None);
            }
            Err(e) => return Err(e),
        }
    }
    Ok(found)
}

/// The messages `ids` with `properties`, without body values, in the order
/// of `ids`, `receivedAt` as a local time in `tz`. A message whose headers
/// alone are too large to read comes back as its id only.
pub(super) async fn structures(
    jmap: &Jmap,
    tz: chrono_tz::Tz,
    ids: &[String],
    properties: &[&str],
    body_properties: &[&str],
) -> Result<Vec<Fetched>, ToolError> {
    let args = json!({"properties": properties, "bodyProperties": body_properties});
    let mut found = email_get(jmap, ids, &args).await?;
    Ok(ids
        .iter()
        .filter_map(|id| Some((id, found.remove(id)?)))
        .map(|(id, email)| match email {
            Some(mut email) => {
                if let Some(received) = email["receivedAt"].as_str() {
                    email["receivedAt"] = json!(crate::time::in_zone(received, tz));
                }
                Fetched {
                    email,
                    read: Read::Whole,
                }
            }
            None => Fetched {
                email: json!({"id": id}),
                read: Read::IdOnly,
            },
        })
        .collect())
}

/// How many body values Stalwart returns for a message when asked for
/// those of its text and HTML bodies.
pub(super) fn value_parts(e: &Value) -> usize {
    let ids: std::collections::BTreeSet<&str> = ["textBody", "htmlBody"]
        .into_iter()
        .filter_map(|key| e[key].as_array())
        .flatten()
        .filter_map(|p| p["partId"].as_str())
        .collect();
    ids.len()
}

/// The bytes each body value is cut at when one call reads `values` of
/// them: `wanted`, or less when together they would go beyond
/// `VALUE_BUDGET_BYTES`.
pub(super) fn bytes_per_value(values: usize, wanted: u32) -> u32 {
    (VALUE_BUDGET_BYTES / values.max(1)).clamp(1, wanted.max(1) as usize) as u32
}

/// Adds `bodyValues` to messages read with `structures`, each value cut so
/// that all of them stay within `VALUE_BUDGET_BYTES`. A message with too
/// many text parts, or whose text is too large to read even so, gets none
/// and is marked as unread text.
///
/// Too many: more than `PART_LIMIT` for a message read by itself. Among
/// others, more than the `mailtext::MAX_PARTS` that are shown of it
/// anyway, so that one message cannot shrink the share of the rest: each
/// value then gets at least the budget divided by 20 per message.
pub(super) async fn add_values(
    jmap: &Jmap,
    fetched: &mut [Fetched],
    wanted: u32,
) -> Result<(), ToolError> {
    let part_limit = if fetched.len() > 1 {
        mailtext::MAX_PARTS
    } else {
        PART_LIMIT
    };
    let mut ids = Vec::new();
    let mut values = 0;
    for m in fetched.iter_mut().filter(|m| m.read == Read::Whole) {
        let parts = value_parts(&m.email);
        if parts > part_limit {
            m.read = Read::TextUnread;
        } else if parts > 0 {
            values += parts;
            ids.extend(m.email["id"].as_str().map(str::to_string));
        }
    }
    let args = json!({
        "properties": ["id", "bodyValues"],
        "fetchTextBodyValues": true,
        "fetchHTMLBodyValues": true,
        "maxBodyValueBytes": bytes_per_value(values, wanted)
    });
    let mut found = email_get(jmap, &ids, &args).await?;
    for m in fetched {
        match m.email["id"].as_str().and_then(|id| found.remove(id)) {
            Some(Some(read)) => m.email["bodyValues"] = read["bodyValues"].clone(),
            Some(None) => m.read = Read::TextUnread,
            None => {}
        }
    }
    Ok(())
}

/// Whole messages by id, with body values of at most `wanted` bytes each;
/// `receivedAt` is a local time in `tz`.
pub(super) async fn messages(
    jmap: &Jmap,
    tz: chrono_tz::Tz,
    ids: &[String],
    wanted: u32,
) -> Result<Vec<Fetched>, ToolError> {
    let mut emails = structures(
        jmap,
        tz,
        ids,
        &MESSAGE_PROPERTIES,
        &["partId", "type", "name", "size", "subParts"],
    )
    .await?;
    add_values(jmap, &mut emails, wanted).await?;
    Ok(emails)
}

/// The message `id` as `Email/get` returns it, as far as it can be read;
/// `receivedAt` is a local time.
pub(in crate::tools) async fn fetch_email(ctx: &Ctx, id: &str) -> Result<Fetched, ToolError> {
    let jmap = ctx.jmap().await?;
    let tz = ctx.cfg.default_timezone;
    messages(jmap, tz, &[id.to_string()], MAX_BODY_VALUE_BYTES)
        .await?
        .into_iter()
        .next()
        .ok_or(ToolError::NotFound)
}
