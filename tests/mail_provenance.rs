//! Tests that place messages of their own: when the mail tools report what
//! the server found about a sender (Sec2 3), and which alternative of a
//! message is read (3b h). In a container of its own: the messages placed
//! here would show up in the searches of other tests.

mod support;

use serde_json::{Value, json};
use support::server::{McpClient, TestServer, call, client, spawn};
use support::stalwart::{APP_PASSWORD_PERMISSIONS, MAIL_READ_PERMISSIONS, TestStalwart, shared};

static PASSWORD: tokio::sync::OnceCell<String> = tokio::sync::OnceCell::const_new();

async fn connect_with(extra_toml: &str) -> (&'static TestStalwart, TestServer, McpClient) {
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
    let server = spawn(s.http_base.as_str(), &s.user, password, extra_toml).await;
    let c = client(&server, &server.mail_key).await;
    (s, server, c)
}

async fn ok(c: &McpClient, tool: &str, args: Value) -> Value {
    let (err, out) = call(c, tool, args).await;
    assert!(!err, "{tool}: {out}");
    out
}

const AUTHSERV: &str = "mail.authserv_id = \"mx.example.com\"";

/// A message as an attacker with an account on the same server (or an
/// import) can place it: results that say "pass" under `authserv_id`, with
/// or without a `Received` header.
fn claims_to_be_checked(n: u8, authserv_id: &str, received: bool) -> Vec<u8> {
    let received = if received {
        "Received: from mx.example.net by mx.example.com; Mon, 02 Nov 2026 19:00:00 +0000\r\n"
    } else {
        ""
    };
    format!(
        "Authentication-Results: {authserv_id}; spf=pass smtp.mailfrom=bank.example.net;\r\n \
         dkim=pass header.d=bank.example.net; dmarc=pass header.from=bank.example.net\r\n\
         {received}From: The Bank <ceo@bank.example.net>\r\nTo: Alice Example <alice@example.com>\r\n\
         Subject: Claimed checks {n}\r\nMessage-ID: <claimed-{n}@bank.example.net>\r\n\
         MIME-Version: 1.0\r\nContent-Type: text/plain\r\n\r\nPlease act.\r\n"
    )
    .into_bytes()
}

/// Without `mail.authserv_id` nothing is reported, not even for a header
/// that names the host of `stalwart.url` (the former default, which an
/// attacker can find out).
#[tokio::test]
async fn sender_authentication_is_off_unless_configured() {
    let (s, _server, c) = connect_with("").await;
    let host = s.http_base.host_str().unwrap().to_string();
    for (n, name) in [(1, host.as_str()), (4, "mx.example.com")] {
        let placed = s
            .import_email(
                &claims_to_be_checked(n, name, true),
                "inbox",
                &[],
                "2026-11-02T19:00:00Z",
            )
            .await;
        let out = ok(&c, "get_email", json!({"id": placed.id})).await;
        assert_eq!(
            out["provenance"]["sender_authentication"],
            Value::Null,
            "{name}"
        );
        assert_eq!(out["provenance"]["trusted"], false);
    }
}

/// Sec2 3: a message that did not come in over SMTP (no `Received` header)
/// was checked by nobody, whatever its headers say.
#[tokio::test]
async fn message_without_received_header_has_no_sender_authentication() {
    let (s, _server, c) = connect_with(AUTHSERV).await;
    let placed = s
        .import_email(
            &claims_to_be_checked(2, "mx.example.com", false),
            "inbox",
            &[],
            "2026-11-02T19:10:00Z",
        )
        .await;
    let out = ok(&c, "get_email", json!({"id": placed.id})).await;
    assert_eq!(out["provenance"]["sender_authentication"], Value::Null);
    // The control: the same message with a Received header is reported.
    let delivered = s
        .import_email(
            &claims_to_be_checked(3, "mx.example.com", true),
            "inbox",
            &[],
            "2026-11-02T19:20:00Z",
        )
        .await;
    let out = ok(&c, "get_email", json!({"id": delivered.id})).await;
    assert_eq!(
        out["provenance"]["sender_authentication"]["dmarc"],
        json!({"result": "pass", "from_domain": "bank.example.net"})
    );
}

/// 3b h: a message with two HTML alternatives is read from the last, the
/// one a mail client shows.
#[tokio::test]
async fn last_of_several_alternatives_is_the_one_read() {
    let (s, _server, c) = connect_with("").await;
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
