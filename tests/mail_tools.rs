//! The mail tools through an MCP client against stalwart-mcp and a live
//! Stalwart container with fixture messages.

// Shared setup only so far; the tests arrive with the tools.
#![allow(dead_code)]

mod support;

use std::collections::HashMap;

use support::server::{McpClient, TestServer, client, spawn};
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
