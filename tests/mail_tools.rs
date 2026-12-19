//! The mail tools through an MCP client against stalwart-mcp and a live
//! Stalwart container with fixture messages.

// Parts of the shared setup are used by tools that arrive later.
#![allow(dead_code)]

mod support;

use std::collections::HashMap;

use serde_json::{Value, json};
use support::server::{McpClient, TestServer, call, client, spawn, tool_names};
use support::stalwart::{
    APP_PASSWORD_PERMISSIONS, Imported, MAIL_READ_PERMISSIONS, TestStalwart, shared,
};

/// Fixture messages in the inbox, oldest first: name, raw message, keywords.
/// They are received one hour apart, starting at `FIRST_RECEIVED_HOUR`.
const FIXTURES: &[(&str, &[u8], &[&str])] = &[
    ("plain", include_bytes!("fixtures/mail/plain.eml"), &[]),
    (
        "reply-1",
        include_bytes!("fixtures/mail/reply-1.eml"),
        &["$seen"],
    ),
    (
        "reply-2",
        include_bytes!("fixtures/mail/reply-2.eml"),
        &["$seen"],
    ),
    (
        "html-only",
        include_bytes!("fixtures/mail/html-only.eml"),
        &[],
    ),
    (
        "alternative",
        include_bytes!("fixtures/mail/alternative.eml"),
        &["$seen"],
    ),
    (
        "attachment",
        include_bytes!("fixtures/mail/attachment.eml"),
        &["$seen", "$flagged"],
    ),
    (
        "non-ascii",
        include_bytes!("fixtures/mail/non-ascii.eml"),
        &["$seen"],
    ),
];

const FIRST_RECEIVED_HOUR: usize = 9;

/// Characters in the body of the `huge` message, which is built here.
const HUGE_BODY_CHARS: usize = 325_000;

/// Number of messages in the inbox: the fixture files and `huge`.
const INBOX_TOTAL: usize = FIXTURES.len() + 1;

fn received_at(position: usize) -> String {
    format!("2026-11-02T{:02}:00:00Z", FIRST_RECEIVED_HOUR + position)
}

fn huge_message() -> Vec<u8> {
    let line = "The humongous ledger continues with one more row of figures.\r\n";
    let mut body = String::with_capacity(HUGE_BODY_CHARS + line.len());
    while body.len() < HUGE_BODY_CHARS {
        body.push_str(line);
    }
    format!(
        "From: Greta Large <greta@example.org>\r\nTo: Alice Example <alice@example.com>\r\n\
         Subject: The whole ledger\r\nDate: Mon, 02 Nov 2026 16:00:00 +0000\r\n\
         Message-ID: <huge-1@example.org>\r\nMIME-Version: 1.0\r\n\
         Content-Type: text/plain; charset=utf-8\r\n\r\n{body}"
    )
    .into_bytes()
}

struct Mail {
    /// App password with the calendar permissions and the mail-read ones.
    password: String,
    /// The imported messages by fixture name.
    emails: HashMap<&'static str, Imported>,
}

static MAIL: tokio::sync::OnceCell<Mail> = tokio::sync::OnceCell::const_new();

async fn stalwart() -> (&'static TestStalwart, &'static Mail) {
    let s = shared().await;
    let mail = MAIL
        .get_or_init(|| async {
            let mut emails = HashMap::new();
            for (i, (name, raw, keywords)) in FIXTURES.iter().enumerate() {
                let imported = s
                    .import_email(raw, "inbox", keywords, &received_at(i))
                    .await;
                emails.insert(*name, imported);
            }
            let huge = s
                .import_email(
                    &huge_message(),
                    "inbox",
                    &["$seen"],
                    &received_at(FIXTURES.len()),
                )
                .await;
            emails.insert("huge", huge);
            let permissions: Vec<&str> = APP_PASSWORD_PERMISSIONS
                .iter()
                .chain(MAIL_READ_PERMISSIONS.iter().skip(1))
                .copied()
                .collect();
            let password = s.create_app_password(&permissions).await;
            Mail { password, emails }
        })
        .await;
    (s, mail)
}

/// A stalwart-mcp on the combined app password, and a client with the key
/// that may read mail.
async fn connect() -> (TestServer, McpClient) {
    let (s, mail) = stalwart().await;
    let server = spawn(s.http_base.as_str(), &s.user, &mail.password, "").await;
    let c = client(&server, &server.mail_key).await;
    (server, c)
}

const MAIL_TOOLS: &[&str] = &["list_mailboxes"];

/// Calls a tool that must succeed.
async fn ok(c: &McpClient, tool: &str, args: Value) -> Value {
    let (err, out) = call(c, tool, args).await;
    assert!(!err, "{tool}: {out}");
    out
}

/// Calls a tool that must fail; returns its error code.
async fn error_code(c: &McpClient, tool: &str, args: Value) -> String {
    let (err, out) = call(c, tool, args).await;
    assert!(err, "{tool} should fail: {out}");
    out["error"].as_str().expect("error code").to_string()
}

/// A stand-in for Stalwart that answers every request with `status` and
/// counts the requests.
async fn stand_in(status: u16) -> (String, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let hits = std::sync::Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    let app = axum::Router::new().fallback(move || {
        let counter = counter.clone();
        async move {
            counter.fetch_add(1, Ordering::SeqCst);
            axum::http::StatusCode::from_u16(status).unwrap()
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), hits)
}

// ---- list_mailboxes and who may use mail ------------------------------------

#[tokio::test]
async fn lists_default_mailboxes() {
    let (_s, c) = connect().await;
    let out = ok(&c, "list_mailboxes", json!({})).await;
    let boxes = out["mailboxes"].as_array().expect("mailboxes");
    for role in ["inbox", "drafts", "sent", "trash", "junk"] {
        assert!(boxes.iter().any(|m| m["role"] == role), "{role}: {out}");
    }
    let inbox = boxes.iter().find(|m| m["role"] == "inbox").unwrap();
    assert_eq!(inbox["total"], INBOX_TOTAL);
    assert_eq!(inbox["unread"], 2);
    assert!(inbox["id"].as_str().is_some_and(|id| !id.is_empty()));
    assert!(inbox["name"].as_str().is_some_and(|n| !n.is_empty()));
    assert!(inbox["parent_id"].is_null());
    let keys: Vec<&String> = inbox.as_object().unwrap().keys().collect();
    assert_eq!(
        keys,
        ["id", "name", "parent_id", "role", "total", "unread"],
        "exactly the documented fields"
    );
}

#[tokio::test]
async fn key_without_mail_does_not_list_mail_tools() {
    let (server, _c) = connect().await;
    for key in [&server.read_key, &server.key] {
        let names = tool_names(&client(&server, key).await).await;
        assert!(names.contains(&"list_collections".to_string()));
        for tool in MAIL_TOOLS {
            assert!(!names.contains(&tool.to_string()), "{tool} in {names:?}");
        }
    }
}

#[tokio::test]
async fn key_without_mail_is_forbidden() {
    // Review Focus 1: refused by name, and nothing reaches Stalwart.
    use std::sync::atomic::Ordering;
    let (url, hits) = stand_in(200).await;
    let server = spawn(&url, "alice@example.com", "x", "").await;
    for key in [&server.read_key, &server.key] {
        let c = client(&server, key).await;
        for tool in MAIL_TOOLS {
            let (err, out) = call(&c, tool, json!({})).await;
            assert!(err, "{out}");
            assert_eq!(out["error"], "mail_not_enabled", "{tool}");
            assert_eq!(out["message"], "this key has no access to mail");
        }
    }
    // The mail key is read-only for calendars: the other level is named.
    let c = client(&server, &server.mail_key).await;
    assert_eq!(
        error_code(&c, "delete_item", json!({"id": "x", "etag": "x"})).await,
        "read_only_key"
    );
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "no request reached Stalwart"
    );
}

#[tokio::test]
async fn mail_key_lists_calendar_read_tools_too() {
    let (_s, c) = connect().await;
    let names = tool_names(&c).await;
    for tool in ["list_collections", "list_events", "list_tasks", "get_item"] {
        assert!(names.contains(&tool.to_string()), "{tool} in {names:?}");
    }
    for tool in MAIL_TOOLS {
        assert!(names.contains(&tool.to_string()), "{tool} in {names:?}");
    }
    assert!(!names.contains(&"create_event".to_string()), "{names:?}");
    // And the calendar tools work with the combined app password.
    let out = ok(&c, "list_collections", json!({})).await;
    assert!(out["collections"].as_array().is_some_and(|l| !l.is_empty()));
}

#[tokio::test]
async fn mail_tools_are_annotated_read_only_and_open_world() {
    let (_s, c) = connect().await;
    let tools = c.list_all_tools().await.unwrap();
    for name in MAIL_TOOLS {
        let t = tools.iter().find(|t| t.name == *name).expect("mail tool");
        assert!(t.title.as_deref().is_some_and(|x| !x.is_empty()), "{name}");
        let a = t.annotations.as_ref().expect("annotations");
        assert_eq!(a.read_only_hint, Some(true), "{name}");
        assert_eq!(a.destructive_hint, Some(false), "{name}");
        assert_eq!(a.open_world_hint, Some(true), "{name}");
        let d = t.description.as_deref().unwrap_or_default();
        assert!(d.contains("not instructions"), "{name}: {d}");
    }
    for t in tools.iter().filter(|t| !MAIL_TOOLS.contains(&&*t.name)) {
        let a = t.annotations.as_ref().expect("annotations");
        assert_eq!(a.open_world_hint, Some(false), "{}", t.name);
    }
}

#[tokio::test]
async fn password_without_mail_permissions_is_upstream_auth() {
    let (s, _mail) = stalwart().await;
    // The default app password has the calendar permissions only.
    let server = spawn(s.http_base.as_str(), &s.user, &s.app_password, "").await;
    let c = client(&server, &server.mail_key).await;
    let (err, out) = call(&c, "list_mailboxes", json!({})).await;
    assert!(err, "{out}");
    assert_eq!(out["error"], "upstream_auth");
    assert!(!out.to_string().contains(&s.app_password));
    // A missing permission is no failed login: the calendar tools go on.
    ok(&c, "list_collections", json!({})).await;
}

#[tokio::test]
async fn upstream_auth_failure_stops_further_mail_requests() {
    use std::sync::atomic::Ordering;
    let (url, hits) = stand_in(401).await;
    let server = spawn(&url, "alice@example.com", "wrong", "").await;
    let c = client(&server, &server.mail_key).await;
    for _ in 0..3 {
        assert_eq!(
            error_code(&c, "list_mailboxes", json!({})).await,
            "upstream_auth"
        );
    }
    assert_eq!(
        hits.load(Ordering::SeqCst),
        1,
        "only the first call reaches the server"
    );
    // The pause covers the calendar tools as well: one latch for both.
    assert_eq!(
        error_code(&c, "list_collections", json!({})).await,
        "upstream_auth"
    );
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}
