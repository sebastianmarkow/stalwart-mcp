//! The read tools against a live Stalwart 1.3.1 (one container per run of
//! this file; one stalwart-mcp per test).

mod support;

use serde_json::{Value, json};
use support::server::{McpClient, TestServer, call, client, spawn};
use support::stalwart::{Creds, TestStalwart, shared};

/// Fixtures created once per container.
static FIXTURES: tokio::sync::OnceCell<()> = tokio::sync::OnceCell::const_new();

async fn stalwart() -> &'static TestStalwart {
    let s = shared().await;
    FIXTURES
        .get_or_init(|| async {
            let body = r#"<?xml version="1.0"?><C:mkcalendar xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav" xmlns:A="http://apple.com/ns/ical/"><D:set><D:prop><D:displayname>Errands</D:displayname><A:calendar-color>#FF2968FF</A:calendar-color><C:supported-calendar-component-set><C:comp name="VTODO"/></C:supported-calendar-component-set></D:prop></D:set></C:mkcalendar>"#;
            let path = format!("{}errands/", s.calendar_home());
            let (status, _, _) = s.raw(Creds::Account, "MKCALENDAR", &path, Some(body), &[]).await;
            assert_eq!(status, 201, "MKCALENDAR errands");
        })
        .await;
    s
}

async fn connect() -> (TestServer, McpClient) {
    let s = stalwart().await;
    let server = spawn(s.http_base.as_str(), &s.user, &s.app_password, "").await;
    let c = client(&server, &server.key).await;
    (server, c)
}

fn find<'a>(list: &'a Value, key: &str, field: &str, value: &str) -> &'a Value {
    list[key]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v[field] == value)
        .unwrap_or_else(|| panic!("no {key} with {field} = {value}: {list}"))
}

#[tokio::test]
async fn lists_default_calendar() {
    let (_s, c) = connect().await;
    let (err, out) = call(&c, "list_collections", json!({})).await;
    assert!(!err, "{out}");
    let default = find(
        &out,
        "collections",
        "name",
        "Stalwart Calendar (alice@example.com)",
    );
    assert_eq!(default["holds"], json!(["events", "tasks"]));
    assert!(default["id"].as_str().is_some_and(|id| !id.is_empty()));
}

#[tokio::test]
async fn lists_task_only_collection() {
    let (_s, c) = connect().await;
    let (_, out) = call(&c, "list_collections", json!({})).await;
    let errands = find(&out, "collections", "name", "Errands");
    assert_eq!(errands["holds"], json!(["tasks"]));
    assert_eq!(errands["color"], "#FF2968FF");
}

#[tokio::test]
async fn upstream_auth_error_is_reported() {
    let s = stalwart().await;
    let server = spawn(
        s.http_base.as_str(),
        &s.user,
        "app_wrong-password-value",
        "",
    )
    .await;
    let c = client(&server, &server.key).await;
    let (err, out) = call(&c, "list_collections", json!({})).await;
    assert!(err);
    assert_eq!(out["error"], "upstream_auth");
    assert!(!out.to_string().contains("wrong-password-value"));
}

#[tokio::test]
async fn unreachable_stalwart_is_upstream_error() {
    let server = spawn("http://127.0.0.1:9", "alice@example.com", "x", "").await;
    let c = client(&server, &server.key).await;
    let (err, out) = call(&c, "list_collections", json!({})).await;
    assert!(err);
    assert_eq!(out["error"], "upstream_error");
}
