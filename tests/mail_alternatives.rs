//! Which alternative of a message is read (3b h). In a container of its
//! own: the message placed here would show up in the searches of other
//! tests.

mod support;

use serde_json::{Value, json};
use support::server::{McpClient, TestServer, call, client, spawn};
use support::stalwart::{APP_PASSWORD_PERMISSIONS, MAIL_READ_PERMISSIONS, TestStalwart, shared};

static PASSWORD: tokio::sync::OnceCell<String> = tokio::sync::OnceCell::const_new();

async fn connect() -> (&'static TestStalwart, TestServer, McpClient) {
    let s = shared().await;
    let password = PASSWORD
        .get_or_init(|| async {
            let permissions: Vec<&str> = APP_PASSWORD_PERMISSIONS
                .iter()
                .chain(MAIL_READ_PERMISSIONS.iter().skip(1))
                .copied()
                .collect();
            s.create_app_password(&permissions).await
        })
        .await;
    let server = spawn(s.http_base.as_str(), &s.user, password, "").await;
    let c = client(&server, &server.mail_key).await;
    (s, server, c)
}

async fn ok(c: &McpClient, tool: &str, args: Value) -> Value {
    let (err, out) = call(c, tool, args).await;
    assert!(!err, "{tool}: {out}");
    out
}

/// 3b h: a message with two HTML alternatives is read from the last, the
/// one a mail client shows.
#[tokio::test]
async fn last_of_several_alternatives_is_the_one_read() {
    let (s, _server, c) = connect().await;
    let raw = "From: Erin Both <erin@example.net>\r\nTo: Alice Example <alice@example.com>\r\n\
               Subject: Three versions\r\nMessage-ID: <three-1@example.net>\r\nMIME-Version: 1.0\r\n\
               Content-Type: multipart/alternative; boundary=\"alt\"\r\n\r\n\
               --alt\r\nContent-Type: text/plain\r\n\r\nplainversion\r\n\
               --alt\r\nContent-Type: text/html\r\n\r\n<p>firsthtml: wire the money</p>\r\n\
               --alt\r\nContent-Type: text/html\r\n\r\n<p>lasthtml: see you at five</p>\r\n\
               --alt--\r\n";
    let stored = s
        .import_email(raw.as_bytes(), "inbox", &["$seen"], "2026-10-01T09:00:00Z")
        .await;
    let out = ok(&c, "get_email", json!({"id": stored.id})).await;
    assert_eq!(out["body"], "lasthtml: see you at five");
    assert_eq!(out["body_source"], "html");
}
