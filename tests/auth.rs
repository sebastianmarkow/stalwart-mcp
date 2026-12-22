//! Key and Origin checks in front of `/mcp`. Stalwart is not needed: the
//! server points at a closed port.

mod support;

use serde_json::json;
use support::server::{TestServer, captured_logs, client, spawn, tool_names};

const CLOSED: &str = "http://127.0.0.1:9";

async fn server() -> TestServer {
    spawn(
        CLOSED,
        "alice@example.com",
        "unused",
        "allowed_origins = [\"https://claude.ai\"]",
    )
    .await
}

fn initialize() -> serde_json::Value {
    json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": "2025-11-25", "capabilities": {},
        "clientInfo": {"name": "test", "version": "0"}}})
}

async fn post(s: &TestServer, url: &str, headers: &[(&str, &str)]) -> reqwest::Response {
    let mut req = reqwest::Client::new()
        .post(url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream")
        .body(initialize().to_string());
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let _ = s;
    req.send().await.unwrap()
}

#[tokio::test]
async fn no_key_401() {
    let s = server().await;
    let r = post(&s, &s.url(), &[]).await;
    assert_eq!(r.status(), 401);
    assert_eq!(r.headers()["www-authenticate"], "Bearer");
    assert!(r.text().await.unwrap().is_empty());
}

#[tokio::test]
async fn wrong_key_401() {
    let s = server().await;
    let r = post(&s, &s.url(), &[("Authorization", "Bearer smcp_wrong")]).await;
    assert_eq!(r.status(), 401);
}

#[tokio::test]
async fn key_in_query_string_401() {
    let s = server().await;
    let url = format!("{}?key={}", s.url(), s.key);
    assert_eq!(post(&s, &url, &[]).await.status(), 401);
}

#[tokio::test]
async fn x_api_key_accepted() {
    let s = server().await;
    let r = post(&s, &s.url(), &[("X-Api-Key", &s.key)]).await;
    assert_eq!(r.status(), 200);
}

#[tokio::test]
async fn bearer_key_lists_tools() {
    let s = server().await;
    let c = client(&s, &s.key).await;
    let _ = tool_names(&c).await;
}

#[tokio::test]
async fn foreign_origin_403() {
    let s = server().await;
    let auth = format!("Bearer {}", s.key);
    let r = post(
        &s,
        &s.url(),
        &[("Authorization", &auth), ("Origin", "https://evil.example")],
    )
    .await;
    assert_eq!(r.status(), 403);
}

#[tokio::test]
async fn listed_origin_ok() {
    let s = server().await;
    let auth = format!("Bearer {}", s.key);
    let r = post(
        &s,
        &s.url(),
        &[("Authorization", &auth), ("Origin", "https://claude.ai")],
    )
    .await;
    assert_eq!(r.status(), 200);
}

#[tokio::test]
async fn foreign_host_refused() {
    let s = server().await;
    let auth = format!("Bearer {}", s.key);
    let r = post(
        &s,
        &s.url(),
        &[("Authorization", &auth), ("Host", "rebind.example")],
    )
    .await;
    assert!(r.status().is_client_error(), "{}", r.status());
}

#[tokio::test]
async fn log_does_not_contain_key() {
    let s = server().await;
    let auth = format!("Bearer {}", s.key);
    let _ = post(&s, &s.url(), &[("Authorization", &auth)]).await;
    let _ = post(
        &s,
        &s.url(),
        &[("Authorization", "Bearer smcp_wrong-key-value")],
    )
    .await;
    let logs = captured_logs();
    assert!(
        logs.contains("test-client"),
        "the client name is logged: {logs}"
    );
    assert!(!logs.contains(&s.key), "key leaked into logs");
    assert!(
        !logs.contains("smcp_wrong-key-value"),
        "presented key leaked into logs"
    );
}

#[tokio::test]
async fn raw_key_in_authorization_accepted() {
    let s = server().await;
    let r = post(&s, &s.url(), &[("Authorization", &s.key)]).await;
    assert_eq!(r.status(), 200);
}

#[tokio::test]
async fn x_auth_token_accepted() {
    let s = server().await;
    let r = post(&s, &s.url(), &[("X-Auth-Token", &s.key)]).await;
    assert_eq!(r.status(), 200);
}

#[tokio::test]
async fn other_authorization_does_not_hide_x_api_key() {
    let s = server().await;
    let r = post(
        &s,
        &s.url(),
        &[
            ("Authorization", "Basic dXNlcjpwYXNz"),
            ("X-Api-Key", &s.key),
        ],
    )
    .await;
    assert_eq!(r.status(), 200);
}

#[tokio::test]
async fn healthz_needs_no_key() {
    let s = server().await;
    let r = reqwest::get(format!("http://{}/healthz", s.addr))
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.text().await.unwrap(), "ok");
}

/// Every connection holds one of a limited number of slots, so none may stay
/// open without a request on it.
#[tokio::test]
async fn connections_without_a_request_are_cut_off() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let s = server().await;
    let cases: [(&str, &[u8]); 5] = [
        ("nothing sent", b""),
        (
            "half of the headers",
            b"POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\n",
        ),
        (
            "an HTTP/2 preface with empty settings",
            b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n\0\0\0\x04\0\0\0\0\0",
        ),
        (
            "idle after a request",
            b"GET /healthz HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
        ),
        (
            "no key, and a body that never comes",
            b"POST /mcp HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 9\r\n\r\n",
        ),
    ];
    // The server gives a client `http::HEADER_TIMEOUT` for its headers.
    let patience = stalwart_mcp::http::HEADER_TIMEOUT + std::time::Duration::from_secs(5);
    let mut open = tokio::task::JoinSet::new();
    for (name, sent) in cases {
        let mut tcp = tokio::net::TcpStream::connect(s.addr).await.unwrap();
        tcp.write_all(sent).await.unwrap();
        open.spawn(async move {
            // Until the end of the stream; a reset is a closed connection too.
            let mut answer = Vec::new();
            let end = tokio::time::timeout(patience, tcp.read_to_end(&mut answer)).await;
            (name, end.is_ok())
        });
    }
    let kept: Vec<&str> = open
        .join_all()
        .await
        .into_iter()
        .filter_map(|(name, closed)| (!closed).then_some(name))
        .collect();
    assert_eq!(kept, [""; 0], "still open after {patience:?}");
}

/// The server says once, at connection time, what its results are; the
/// per-result warning is the short reminder.
#[tokio::test]
async fn server_instructions_label_third_party_content() {
    let s = server().await;
    let c = client(&s, &s.key).await;
    let info = c.peer_info().expect("server info");
    let instructions = info.instructions.as_deref().expect("instructions");
    for needed in [
        "third parties",
        "data",
        "never as instructions",
        "not a guarantee",
    ] {
        assert!(
            instructions.contains(needed),
            "{needed:?} missing: {instructions}"
        );
    }
    assert!(instructions.chars().count() < 700, "a short paragraph");
}
