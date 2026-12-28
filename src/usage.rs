//! The usage log: what one line per tool call says, and nothing of what
//! the call was about.
//!
//! The line is made of the tool's name, the key's name, a code, sizes and
//! counts, and the names of the arguments that were given. No value of an
//! argument, no id, address, text or state is read here: the functions
//! take the shape of a call, never its content for a log.
//!
//! The server is stateless and no conversation id reaches it, so a
//! sequence of calls can be read only per key and by time.

use serde_json::{Map, Value};

use crate::error::ToolError;
use crate::tools::{Reply, ToolSpec};

/// The top-level fields of a result that hold the entries of a list or a
/// search.
pub(crate) const LISTS: [&str; 6] = [
    "collections",
    "events",
    "tasks",
    "contacts",
    "emails",
    "mailboxes",
];

/// Written for an argument the tool does not have: the client chooses
/// names, so only those of the tool's own schema are logged.
const UNKNOWN: &str = "(unknown)";

/// The names of the arguments given, sorted and joined by commas. Names
/// that are no property of the tool's input schema are one `(unknown)`.
pub fn params(spec: Option<&ToolSpec>, args: &Map<String, Value>) -> String {
    let known = spec
        .and_then(|spec| spec.input_schema.get("properties"))
        .and_then(Value::as_object);
    let mut names: Vec<&str> = args
        .keys()
        .map(|name| match known {
            Some(known) if known.contains_key(name) => name.as_str(),
            _ => UNKNOWN,
        })
        .collect();
    names.sort_unstable();
    names.dedup();
    names.join(",")
}

/// Whether a result says it was cut, and how many entries its list or
/// search holds (none for a result that is no list).
pub fn shape(result: &Value) -> (bool, Option<usize>) {
    let truncated = result["truncated"].as_bool().unwrap_or(false);
    let items = LISTS
        .iter()
        .find_map(|field| result.get(field).and_then(Value::as_array))
        .map(Vec::len);
    (truncated, items)
}

/// `ok`, or the code of the error, and for a refusal its reason.
pub fn outcome(out: &Result<Reply, ToolError>) -> (&'static str, Option<&'static str>) {
    match out {
        Ok(_) => ("ok", None),
        Err(ToolError::Refused { reason, .. }) => ("refused", Some(reason)),
        Err(e) => (e.code(), None),
    }
}

/// What came of the confirmation of a `send_draft` call, as far as the
/// call shows it: a form was `asked`; an answer was `confirmed` (the send
/// went on) or `declined` (every other answer, and an answer that was
/// no longer good: nothing was sent); the client shows no forms, so
/// there is nothing to confirm with (`not_available`). A call that fails
/// before it comes to that has none.
pub fn confirmation(
    tool: &str,
    can_ask: bool,
    answered: bool,
    out: &Result<Reply, ToolError>,
) -> Option<&'static str> {
    if tool != "send_draft" {
        return None;
    }
    let not_confirmed =
        matches!(out, Err(ToolError::Refused { reason, .. }) if *reason == "not_confirmed");
    match (out, answered) {
        (Ok(Reply::Ask(_)), _) => Some("asked"),
        (Ok(Reply::Done(_)), true) => Some("confirmed"),
        (Err(_), true) if not_confirmed => Some("declined"),
        (_, false) if !can_ask => Some("not_available"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn args(v: Value) -> Map<String, Value> {
        v.as_object().cloned().unwrap()
    }

    #[test]
    fn params_are_sorted_names_without_values() {
        let spec = crate::tools::specs()
            .iter()
            .find(|t| t.name == "list_events")
            .unwrap();
        let given = args(json!({"to": "kestrel-marker", "from": "x", "text": null}));
        assert_eq!(params(Some(spec), &given), "from,text,to");
        assert_eq!(params(Some(spec), &args(json!({}))), "");
    }

    #[test]
    fn names_the_tool_does_not_have_are_not_written() {
        let spec = crate::tools::specs()
            .iter()
            .find(|t| t.name == "list_events")
            .unwrap();
        let given = args(json!({"from": 1, "pipit\nmarker": 1, "wagtail-marker": 2}));
        assert_eq!(params(Some(spec), &given), "(unknown),from");
        assert_eq!(params(None, &given), "(unknown)");
    }

    #[test]
    fn shape_reads_the_flag_and_the_list() {
        assert_eq!(
            shape(&json!({"events": [1, 2], "truncated": true})),
            (true, Some(2))
        );
        assert_eq!(
            shape(&json!({"emails": [], "truncated": false})),
            (false, Some(0))
        );
        assert_eq!(shape(&json!({"id": "x"})), (false, None));
        // A field that is no list of entries is none.
        assert_eq!(shape(&json!({"total": 4, "events": "x"})), (false, None));
    }

    #[test]
    fn outcome_is_the_code_and_the_reason_of_a_refusal() {
        let refused = Err(ToolError::refused("not_confirmed", "h"));
        assert_eq!(outcome(&refused), ("refused", Some("not_confirmed")));
        assert_eq!(outcome(&Err(ToolError::NotFound)), ("not_found", None));
        assert_eq!(
            outcome(&Err(ToolError::invalid("m"))),
            ("invalid_argument", None)
        );
        assert_eq!(outcome(&Ok(Reply::Done(json!({})))), ("ok", None));
    }

    #[test]
    fn confirmation_follows_the_round() {
        let done = Ok(Reply::Done(json!({})));
        let no = Err(ToolError::refused("not_confirmed", "h"));
        let other = Err(ToolError::refused("recipient_not_allowed", "h"));
        let ask = || {
            Ok(Reply::Ask(crate::tools::mail_confirm::Question {
                message: "m".into(),
                state: "s".into(),
            }))
        };
        // (tool, can ask, answered, result, expected)
        assert_eq!(
            confirmation("send_draft", true, false, &ask()),
            Some("asked")
        );
        assert_eq!(
            confirmation("send_draft", true, true, &done),
            Some("confirmed")
        );
        assert_eq!(
            confirmation("send_draft", true, true, &no),
            Some("declined")
        );
        assert_eq!(
            confirmation("send_draft", false, false, &done),
            Some("not_available")
        );
        assert_eq!(
            confirmation("send_draft", false, false, &other),
            Some("not_available")
        );
        // Refused before the question, or failed after an answer for
        // another reason: nothing to say.
        assert_eq!(confirmation("send_draft", true, false, &other), None);
        assert_eq!(confirmation("send_draft", true, true, &other), None);
        // Only send_draft has one.
        assert_eq!(confirmation("get_email", false, false, &done), None);
    }
}
