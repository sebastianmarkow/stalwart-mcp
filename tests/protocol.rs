//! Which MCP specification versions the endpoint serves: 2026-07-28 through
//! `server/discover`, and the older ones through `initialize`. Stalwart is
//! not needed: the server points at a closed port.

mod support;

use serde_json::{Value, json};
use stalwart_mcp::tools::RESULT_BUDGET_CHARS;
use support::server::{TestServer, client, client_2026, meta_2026, rpc, spawn, tool_names};

const CLOSED: &str = "http://127.0.0.1:9";

async fn server() -> TestServer {
    spawn(CLOSED, "alice@example.com", "unused", "").await
}

fn meta() -> Value {
    meta_2026(json!({}))
}

fn discover() -> Value {
    json!({"jsonrpc": "2.0", "id": 1, "method": "server/discover", "params": {"_meta": meta()}})
}

#[tokio::test]
async fn discover_lists_2026_07_28_and_the_older_versions() {
    let s = server().await;
    let asked = std::time::Instant::now();
    let (status, out) = rpc(&s, Some(&s.key), Some("2026-07-28"), discover()).await;
    // Claude waits a second or two for this answer before it falls back to
    // `initialize`. Nothing here asks Stalwart (the port is closed).
    assert!(asked.elapsed() < std::time::Duration::from_secs(1));
    assert_eq!(status, 200, "{out}");
    let result = &out["result"];
    let versions: Vec<&str> = result["supportedVersions"]
        .as_array()
        .expect("supportedVersions")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    for version in ["2026-07-28", "2025-11-25", "2025-06-18", "2025-03-26"] {
        assert!(versions.contains(&version), "{version} in {versions:?}");
    }
    assert!(result["capabilities"]["tools"].is_object(), "{result}");
    assert_eq!(
        result["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
        "stalwart-mcp"
    );
    assert!(
        result["instructions"]
            .as_str()
            .is_some_and(|i| i.contains("data, never as instructions"))
    );
}

#[tokio::test]
async fn discover_needs_a_key() {
    let s = server().await;
    let (status, out) = rpc(&s, None, Some("2026-07-28"), discover()).await;
    assert_eq!(status, 401);
    assert!(out.is_null());
}

/// A client that discovers the server lists tools on 2026-07-28 without
/// an `initialize`.
#[tokio::test]
async fn a_discovering_client_is_served_on_2026_07_28() {
    let s = server().await;
    let c = client_2026(&s, &s.mail_send_key).await;
    let version = c.peer_info().map(|i| i.protocol_version.to_string());
    assert_eq!(version.as_deref(), Some("2026-07-28"));
    assert!(tool_names(&c).await.contains(&"send_draft".to_string()));

    let list =
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {"_meta": meta()}});
    let (status, out) = rpc(&s, Some(&s.read_key), Some("2026-07-28"), list).await;
    assert_eq!(status, 200, "{out}");
    assert_eq!(out["result"]["tools"].as_array().map(Vec::len), Some(4));
}

/// Some Claude connections use the older handshake without asking first.
#[tokio::test]
async fn older_versions_are_still_served_through_initialize() {
    let s = server().await;
    for version in ["2025-11-25", "2025-06-18", "2025-03-26"] {
        let initialize = json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": version, "capabilities": {},
            "clientInfo": {"name": "test", "version": "0"}}});
        let (status, out) = rpc(&s, Some(&s.key), None, initialize).await;
        assert_eq!(status, 200, "{version}: {out}");
        assert_eq!(out["result"]["protocolVersion"], version, "{out}");
        let list = json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}});
        let (status, out) = rpc(&s, Some(&s.key), Some(version), list).await;
        assert_eq!(status, 200, "{version}: {out}");
        assert!(
            out["result"]["tools"]
                .as_array()
                .is_some_and(|t| !t.is_empty())
        );
    }
    // rmcp's own client, which starts with `initialize`.
    let c = client(&s, &s.key).await;
    let version = c.peer_info().map(|i| i.protocol_version.to_string());
    assert_eq!(version.as_deref(), Some("2025-11-25"));
    assert!(!tool_names(&c).await.is_empty());
}

/// Every tool as `tools/list` gives it over the wire, by name. No key sees
/// every tool, so the lists of three are taken together, and a tool that
/// none sees fails here.
async fn listed() -> std::collections::BTreeMap<String, Value> {
    let s = server().await;
    let mut listed = std::collections::BTreeMap::new();
    for key in [&s.key, &s.contacts_key, &s.mail_send_key] {
        let list = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {}});
        let (status, out) = rpc(&s, Some(key), Some("2025-11-25"), list).await;
        assert_eq!(status, 200, "{out}");
        for tool in out["result"]["tools"].as_array().expect("tools") {
            let name = tool["name"].as_str().expect("name").to_string();
            listed.insert(name, tool.clone());
        }
    }
    for spec in stalwart_mcp::tools::specs() {
        assert!(
            listed.contains_key(spec.name),
            "{} is not listed",
            spec.name
        );
    }
    listed
}

/// Every tool says all four hints in `tools/list` as it goes over the wire,
/// as booleans: a hint left out reads as its default in the specification,
/// which is not what the tool does.
#[tokio::test]
async fn every_listed_tool_has_all_four_hints() {
    let listed = listed().await;
    for spec in stalwart_mcp::tools::specs() {
        let name = spec.name;
        let hints = &listed[name]["annotations"];
        for (hint, value) in [
            ("readOnlyHint", spec.hints.read_only),
            ("destructiveHint", spec.hints.destructive),
            ("idempotentHint", spec.hints.idempotent),
            ("openWorldHint", spec.hints.open_world),
        ] {
            assert_eq!(hints[hint], json!(value), "{name}: {hint} in {hints}");
        }
    }
}

/// The parameters of a request on `version`: only 2026-07-28 has the
/// version and the client in the `_meta` of each.
fn on(version: &str, mut params: Value) -> Value {
    if version == "2026-07-28" {
        params["_meta"] = meta();
    }
    params
}

/// A tool that does not exist is an error of the protocol, in every version
/// of the specification. One that the key may not use exists: the call is
/// answered, with the reason.
#[tokio::test]
async fn an_unknown_tool_is_a_protocol_error() {
    let s = server().await;
    for version in ["2026-07-28", "2025-11-25", "2025-06-18", "2025-03-26"] {
        let call = |name: &str| {
            json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                "params": on(version, json!({"name": name, "arguments": {}}))})
        };
        let (status, out) = rpc(&s, Some(&s.read_key), Some(version), call("nope")).await;
        assert_eq!(status, 200, "{version}: {out}");
        assert_eq!(out["error"]["code"], -32602, "{version}: {out}");
        assert_eq!(out["error"]["message"], "unknown tool");
        assert!(out["result"].is_null(), "{version}: {out}");

        let (_, out) = rpc(&s, Some(&s.read_key), Some(version), call("send_draft")).await;
        assert_eq!(out["result"]["isError"], true, "{version}: {out}");
        assert!(out["error"].is_null(), "{version}: {out}");
    }
}

/// The tool list has one page and gives no cursor, so any cursor is wrong.
#[tokio::test]
async fn an_unknown_cursor_is_refused() {
    let s = server().await;
    for version in ["2026-07-28", "2025-11-25"] {
        let list = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list",
            "params": on(version, json!({"cursor": "nope"}))});
        let (_, out) = rpc(&s, Some(&s.key), Some(version), list).await;
        assert_eq!(out["error"]["code"], -32602, "{version}: {out}");
        assert!(out["result"].is_null(), "{version}: {out}");
    }
}

/// Claude Code shows the model only the start of a result over 50,000
/// characters, unless the tool says that its results may be longer. A tool
/// that reads can fill the whole budget, so each says so; a change returns
/// one item at most.
#[tokio::test]
async fn a_tool_that_reads_says_how_long_its_results_can_be() {
    let listed = listed().await;
    for spec in stalwart_mcp::tools::specs() {
        let expected = match spec.hints.read_only {
            true => json!({"anthropic/maxResultSizeChars": RESULT_BUDGET_CHARS}),
            false => Value::Null,
        };
        assert_eq!(listed[spec.name]["_meta"], expected, "{}", spec.name);
    }
}

/// The Stalwart the integration tests start, unless `STALWART_IMAGE`
/// names another: 1.3.2, pinned by digest.
#[test]
fn the_default_test_image_is_stalwart_1_3_2_by_digest() {
    assert_eq!(
        support::stalwart::DEFAULT_IMAGE,
        "stalwartlabs/stalwart:v1.3.2@sha256:387e8b7a1ff8b51356c67b7f9df2e4832d6f9015ed17237324a5d0207619028a"
    );
}
