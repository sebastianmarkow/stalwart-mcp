//! `send_draft` over the wire as a 2026-07-28 client calls it: the call
//! that is asked for confirmation, and the call that answers.

use serde_json::{Value, json};

use super::server::{TestServer, meta_2026, rpc};

/// The capabilities of a client that shows forms.
pub fn forms() -> Value {
    json!({"elicitation": {"form": {}}})
}

/// One `send_draft` call as a 2026-07-28 client sends it with `key`: with
/// these capabilities, and with `more` in its params (the state and the
/// responses of an answering call). Returns the JSON-RPC result.
pub async fn send_draft_call(
    server: &TestServer,
    key: &str,
    id: &str,
    capabilities: Value,
    more: Value,
) -> Value {
    let mut params = json!({
        "name": "send_draft",
        "arguments": {"id": id},
        "_meta": meta_2026(capabilities)
    });
    for (key, value) in more.as_object().into_iter().flatten() {
        params[key] = value.clone();
    }
    let body = json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": params});
    let (status, out) = rpc(server, Some(key), Some("2026-07-28"), body).await;
    assert_eq!(status, 200, "{out}");
    assert!(out["result"].is_object(), "{out}");
    out["result"].clone()
}

/// The form and the state of a result that asks; fails for any other.
pub fn asked(result: &Value) -> (String, String) {
    assert_eq!(result["resultType"], "input_required", "{result}");
    assert!(result.get("content").is_none(), "{result}");
    let requests = result["inputRequests"].as_object().expect("inputRequests");
    assert_eq!(requests.len(), 1, "one request: {result}");
    let request = &requests["confirm_send"];
    assert_eq!(request["method"], "elicitation/create");
    assert_eq!(request["params"]["mode"], "form");
    // One optional boolean: not `required`, and without a default, so
    // only a tick is a yes.
    assert_eq!(
        request["params"]["requestedSchema"],
        json!({
            "type": "object",
            "properties": {"send": {"type": "boolean", "title": "Send this email now"}}
        })
    );
    let message = request["params"]["message"].as_str().expect("message");
    let state = result["requestState"].as_str().expect("requestState");
    assert!(
        result.to_string().len() < 32 * 1024,
        "32 KiB with the state"
    );
    (message.to_string(), state.to_string())
}

/// (is an error, its JSON) of a result that is the tool's own.
pub fn done(result: &Value) -> (bool, Value) {
    assert_ne!(result["resultType"], "input_required", "{result}");
    let text = result["content"][0]["text"].as_str().expect("text content");
    (
        result["isError"] == true,
        serde_json::from_str(text).expect("JSON"),
    )
}

/// The params of the call that answers: the state and the response.
pub fn answer_with(state: &str, response: Value) -> Value {
    json!({"requestState": state, "inputResponses": {"confirm_send": response}})
}

pub fn yes() -> Value {
    json!({"action": "accept", "content": {"send": true}})
}

/// Asserts that the result refuses the send as not confirmed.
pub fn not_confirmed(result: &Value) -> Value {
    let (err, out) = done(result);
    assert!(err, "{out}");
    assert_eq!(out["error"], "refused", "{out}");
    assert_eq!(out["reason"], "not_confirmed", "{out}");
    assert!(
        out["message"]
            .as_str()
            .is_some_and(|m| m.contains("nothing was sent")),
        "{out}"
    );
    out
}
