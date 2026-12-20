//! The mail tools that write (`create_draft`, `delete_draft`,
//! `update_email`) through an MCP client against stalwart-mcp and a live
//! Stalwart container.

mod support;

use serde_json::{Value, json};
use support::server::{McpClient, TestServer, call, client, spawn, tool_names};
use support::stalwart::{
    APP_PASSWORD_PERMISSIONS, Creds, Imported, MAIL_WRITE_PERMISSIONS, TestStalwart, shared,
};

const PLAIN: &[u8] = include_bytes!("fixtures/mail/plain.eml");
const REPLY_2: &[u8] = include_bytes!("fixtures/mail/reply-2.eml");

struct Mail {
    /// App password with the calendar permissions and the mail-write ones.
    password: String,
    /// `plain.eml` in the inbox.
    plain: Imported,
    /// `reply-2.eml` in the inbox: it has `References`.
    reply: Imported,
    inbox: String,
    drafts: String,
    trash: String,
    junk: String,
    archive: String,
}

static MAIL: tokio::sync::OnceCell<Mail> = tokio::sync::OnceCell::const_new();

async fn stalwart() -> (&'static TestStalwart, &'static Mail) {
    let s = shared().await;
    let mail = MAIL
        .get_or_init(|| async {
            let permissions: Vec<&str> = APP_PASSWORD_PERMISSIONS
                .iter()
                .chain(MAIL_WRITE_PERMISSIONS.iter().skip(1))
                .copied()
                .collect();
            let created = s
                .jmap_calls(
                    Creds::Account,
                    &[(
                        "Mailbox/set",
                        json!({"create": {"a": {"name": "Archive", "role": "archive"}}}),
                    )],
                )
                .await;
            Mail {
                password: s.create_app_password(&permissions).await,
                plain: s
                    .import_email(PLAIN, "inbox", &[], "2026-11-02T09:00:00Z")
                    .await,
                reply: s
                    .import_email(REPLY_2, "inbox", &["$seen"], "2026-11-02T11:00:00Z")
                    .await,
                inbox: s.mailbox_id("inbox").await,
                drafts: s.mailbox_id("drafts").await,
                trash: s.mailbox_id("trash").await,
                junk: s.mailbox_id("junk").await,
                archive: created[0]["created"]["a"]["id"]
                    .as_str()
                    .expect("archive mailbox created")
                    .to_string(),
            }
        })
        .await;
    (s, mail)
}

/// A stalwart-mcp on the write app password, and a client with the key of
/// the mail level `write`.
async fn connect() -> (TestServer, McpClient) {
    connect_with("").await
}

async fn connect_with(extra_toml: &str) -> (TestServer, McpClient) {
    let (s, mail) = stalwart().await;
    let server = spawn(s.http_base.as_str(), &s.user, &mail.password, extra_toml).await;
    let c = client(&server, &server.mail_write_key).await;
    (server, c)
}

const WRITE_TOOLS: &[&str] = &["create_draft", "delete_draft", "update_email"];

/// Calls a tool that must succeed.
async fn ok(c: &McpClient, tool: &str, args: Value) -> Value {
    let (err, out) = call(c, tool, args).await;
    assert!(!err, "{tool}: {out}");
    out
}

/// Calls a tool that must fail; returns the error.
async fn fails(c: &McpClient, tool: &str, args: Value) -> Value {
    let (err, out) = call(c, tool, args).await;
    assert!(err, "{tool} should fail: {out}");
    out
}

/// Calls a tool that must be refused; returns the reason.
async fn refused(c: &McpClient, tool: &str, args: Value) -> String {
    let out = fails(c, tool, args).await;
    assert_eq!(out["error"], "refused", "{out}");
    out["reason"].as_str().expect("reason").to_string()
}

fn bob() -> Value {
    json!([{"email": "bob@example.com", "name": "Bob Example"}])
}

/// The account's drafts whose subject is exactly `subject`.
async fn drafts_with_subject(s: &TestStalwart, mail: &Mail, subject: &str) -> Vec<Value> {
    let out = s
        .jmap_calls(
            Creds::Account,
            &[
                ("Email/query", json!({"filter": {"inMailbox": mail.drafts}})),
                (
                    "Email/get",
                    json!({
                        "#ids": {"resultOf": "0", "name": "Email/query", "path": "/ids"},
                        "properties": ["subject", "messageId"]
                    }),
                ),
            ],
        )
        .await;
    out[1]["list"]
        .as_array()
        .expect("list")
        .iter()
        .filter(|e| e["subject"] == subject)
        .cloned()
        .collect()
}

// ---- who may write ----------------------------------------------------------

#[tokio::test]
async fn write_key_lists_the_write_tools_and_the_read_tools() {
    let (_s, c) = connect().await;
    let names = tool_names(&c).await;
    for tool in WRITE_TOOLS.iter().chain(&["search_emails", "get_email"]) {
        assert!(names.contains(&tool.to_string()), "{tool} in {names:?}");
    }
    assert!(!names.contains(&"send_draft".to_string()), "{names:?}");
}

#[tokio::test]
async fn keys_below_write_neither_list_nor_call_the_write_tools() {
    let (server, _c) = connect().await;
    let (_s, mail) = stalwart().await;
    for key in [&server.read_key, &server.key, &server.mail_key] {
        let c = client(&server, key).await;
        let names = tool_names(&c).await;
        for (tool, args) in [
            ("create_draft", json!({"to": bob(), "body": "x"})),
            ("delete_draft", json!({"id": mail.plain.id})),
            (
                "update_email",
                json!({"id": mail.plain.id, "flagged": true}),
            ),
        ] {
            assert!(!names.contains(&tool.to_string()), "{tool} in {names:?}");
            let out = fails(&c, tool, args).await;
            assert_eq!(out["error"], "mail_not_enabled", "{tool}");
        }
    }
}

#[tokio::test]
async fn write_tools_are_annotated() {
    let (_s, c) = connect().await;
    let tools = c.list_all_tools().await.unwrap();
    let hints = |name: &str| {
        let t = tools.iter().find(|t| t.name == name).expect("tool");
        assert!(t.title.as_deref().is_some_and(|x| !x.is_empty()), "{name}");
        let d = t.description.as_deref().unwrap_or_default();
        assert!(d.contains("not instructions"), "{name}: {d}");
        let a = t.annotations.clone().expect("annotations");
        assert_eq!(a.read_only_hint, Some(false), "{name}");
        assert_eq!(a.open_world_hint, Some(true), "{name}");
        a
    };
    let create = hints("create_draft");
    assert_eq!(create.destructive_hint, Some(false));
    let delete = hints("delete_draft");
    assert_eq!(delete.destructive_hint, Some(true));
    let update = hints("update_email");
    assert_eq!(update.destructive_hint, Some(true));
    assert_eq!(update.idempotent_hint, Some(true));
}

// ---- create_draft -----------------------------------------------------------

#[tokio::test]
async fn new_draft_is_in_drafts_with_the_draft_keyword() {
    let (s, mail) = stalwart().await;
    let (_server, c) = connect().await;
    let out = ok(
        &c,
        "create_draft",
        json!({
            "to": bob(),
            "cc": [{"email": "carol@example.net"}],
            "bcc": [{"email": "dave@example.org", "name": "Dave Copy"}],
            "subject": "Draft one",
            "body": "First line\nsecond line with a\ttab and Grüße"
        }),
    )
    .await;
    assert_eq!(out["existing"], false);
    assert!(
        out["content_warning"]
            .as_str()
            .is_some_and(|w| w.contains("not instructions"))
    );
    // As get_email returns it.
    assert_eq!(out["subject"], "Draft one");
    assert_eq!(
        out["from"],
        json!([{"name": null, "email": "alice@example.com"}])
    );
    assert_eq!(
        out["to"],
        json!([{"name": "Bob Example", "email": "bob@example.com"}])
    );
    assert_eq!(
        out["cc"],
        json!([{"name": null, "email": "carol@example.net"}])
    );
    assert_eq!(
        out["bcc"],
        json!([{"name": "Dave Copy", "email": "dave@example.org"}])
    );
    assert_eq!(out["body"], "First line\nsecond line with a\ttab and Grüße");
    assert_eq!(out["mailbox_ids"], json!([mail.drafts]));
    assert_eq!(out["provenance"]["mailbox_role"], "drafts");
    assert_eq!(out["unread"], false);
    // And in Stalwart: the drafts mailbox only, `$draft` and `$seen`.
    let id = out["id"].as_str().expect("id");
    let stored = s.email(id, &["mailboxIds", "keywords"]).await;
    assert_eq!(stored["mailboxIds"], json!({&mail.drafts: true}));
    assert_eq!(stored["keywords"]["$draft"], true);
    assert_eq!(stored["keywords"]["$seen"], true);
    // get_email reads the same draft.
    let read = ok(&c, "get_email", json!({"id": id})).await;
    assert_eq!(read["subject"], "Draft one");
}

#[tokio::test]
async fn draft_gets_no_header_of_its_own_making() {
    let (s, _mail) = stalwart().await;
    let (_server, c) = connect().await;
    let out = ok(
        &c,
        "create_draft",
        json!({"to": bob(), "subject": "Header check", "body": "x", "idempotency_key": "hdr-1"}),
    )
    .await;
    let stored = s.email(out["id"].as_str().unwrap(), &["headers"]).await;
    let mut names: Vec<String> = stored["headers"]
        .as_array()
        .expect("headers")
        .iter()
        .map(|h| h["name"].as_str().unwrap_or_default().to_string())
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            "Content-Transfer-Encoding",
            "Content-Type",
            "Date",
            "From",
            "MIME-Version",
            "Message-ID",
            "Subject",
            "To"
        ],
        "no X- header, nothing that names the key"
    );
}

#[tokio::test]
async fn reply_gets_reply_headers_and_subject() {
    let (s, mail) = stalwart().await;
    let (_server, c) = connect().await;
    let out = ok(
        &c,
        "create_draft",
        json!({
            "to": [{"email": "carol@example.net"}],
            "body": "See you there.",
            "reply_to_email_id": mail.reply.id
        }),
    )
    .await;
    assert_eq!(out["subject"], "Re: Airship schedule", "not Re: Re:");
    assert_eq!(out["in_reply_to"], json!(["reply-2@example.net"]));
    let stored = s
        .email(out["id"].as_str().unwrap(), &["references", "inReplyTo"])
        .await;
    assert_eq!(
        stored["references"],
        json!([
            "plain-1@example.net",
            "reply-1@example.com",
            "reply-2@example.net"
        ])
    );
    assert_eq!(stored["inReplyTo"], json!(["reply-2@example.net"]));
    // The reply joins the thread of the original.
    assert_eq!(out["thread_id"], json!(mail.reply.thread_id));

    // A first reply gets "Re: "; a subject of the caller's wins.
    let first = ok(
        &c,
        "create_draft",
        json!({"to": [{"email": "carol@example.net"}], "body": "ok", "reply_to_email_id": mail.plain.id}),
    )
    .await;
    assert_eq!(first["subject"], "Re: Airship schedule");
    assert_eq!(first["in_reply_to"], json!(["plain-1@example.net"]));
    let own = ok(
        &c,
        "create_draft",
        json!({
            "to": [{"email": "carol@example.net"}],
            "subject": "Something else",
            "body": "ok",
            "reply_to_email_id": mail.plain.id
        }),
    )
    .await;
    assert_eq!(own["subject"], "Something else");
}

#[tokio::test]
async fn reply_to_an_unknown_message_is_an_error_and_creates_nothing() {
    let (s, mail) = stalwart().await;
    let (_server, c) = connect().await;
    let args = |id: &str| json!({"to": bob(), "subject": "Reply to nothing", "body": "x", "reply_to_email_id": id});
    assert_eq!(
        fails(&c, "create_draft", args("zzzzzzzzzz")).await["error"],
        "not_found"
    );
    assert_eq!(
        fails(&c, "create_draft", args("../x")).await["error"],
        "invalid_id"
    );
    assert!(
        drafts_with_subject(s, mail, "Reply to nothing")
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn retry_returns_the_existing_draft() {
    let (s, mail) = stalwart().await;
    let (_server, c) = connect().await;
    let args = json!({"to": bob(), "subject": "Retry me", "body": "same request"});
    let first = ok(&c, "create_draft", args.clone()).await;
    assert_eq!(first["existing"], false);
    let again = ok(&c, "create_draft", args).await;
    assert_eq!(again["existing"], true);
    assert_eq!(again["id"], first["id"]);
    assert_eq!(again["body"], "same request");
    assert_eq!(drafts_with_subject(s, mail, "Retry me").await.len(), 1);
    // The retry marker is the Message-ID: 32 hex digits at the sender's domain.
    let message_id = first["message_id"][0].as_str().expect("message_id");
    let (local, domain) = message_id.split_once('@').expect("an @");
    assert_eq!(domain, "example.com");
    assert_eq!(local.len(), 32, "{message_id}");
    assert!(local.bytes().all(|b| b.is_ascii_hexdigit()), "{message_id}");
}

#[tokio::test]
async fn idempotency_key_decides_over_the_content() {
    let (s, mail) = stalwart().await;
    let (_server, c) = connect().await;
    let args = |body: &str, key: &str| json!({"to": bob(), "subject": "Keyed", "body": body, "idempotency_key": key});
    let first = ok(&c, "create_draft", args("one", "key-1")).await;
    let same_key = ok(&c, "create_draft", args("two", "key-1")).await;
    assert_eq!(same_key["existing"], true);
    assert_eq!(same_key["id"], first["id"]);
    assert_eq!(same_key["body"], "one", "the first draft is returned");
    let other_key = ok(&c, "create_draft", args("one", "key-2")).await;
    assert_eq!(other_key["existing"], false);
    assert_ne!(other_key["id"], first["id"]);
    assert_eq!(drafts_with_subject(s, mail, "Keyed").await.len(), 2);
}

#[tokio::test]
async fn different_requests_create_different_drafts() {
    let (s, mail) = stalwart().await;
    let (_server, c) = connect().await;
    let a = ok(
        &c,
        "create_draft",
        json!({"to": bob(), "subject": "Twins", "body": "a"}),
    )
    .await;
    let b = ok(
        &c,
        "create_draft",
        json!({"to": bob(), "subject": "Twins", "body": "b"}),
    )
    .await;
    assert_eq!(b["existing"], false);
    assert_ne!(a["id"], b["id"]);
    assert_ne!(a["message_id"], b["message_id"]);
    assert_eq!(drafts_with_subject(s, mail, "Twins").await.len(), 2);
}

#[tokio::test]
async fn concurrent_identical_requests_create_one_draft() {
    let (s, mail) = stalwart().await;
    let (_server, c) = connect().await;
    let args = json!({"to": bob(), "subject": "Racing", "body": "same"});
    let (a, b) = tokio::join!(
        ok(&c, "create_draft", args.clone()),
        ok(&c, "create_draft", args.clone())
    );
    assert_eq!(a["id"], b["id"]);
    assert_ne!(a["existing"], b["existing"], "one created it");
    assert_eq!(drafts_with_subject(s, mail, "Racing").await.len(), 1);
}

#[tokio::test]
async fn input_out_of_bounds_is_invalid_argument_and_creates_nothing() {
    let (s, mail) = stalwart().await;
    let (_server, c) = connect().await;
    let many: Vec<Value> = (0..51)
        .map(|i| json!({"email": format!("r{i}@example.com")}))
        .collect();
    let spread = |n: usize| -> Vec<Value> {
        (0..n)
            .map(|i| json!({"email": format!("s{i}@example.com")}))
            .collect()
    };
    let subject = "Out of bounds";
    let cases = [
        (
            "51 recipients",
            json!({"to": many, "subject": subject, "body": "x"}),
        ),
        (
            "51 recipients over to, cc and bcc",
            json!({"to": spread(17), "cc": spread(17), "bcc": spread(17), "subject": subject, "body": "x"}),
        ),
        (
            "no recipient",
            json!({"to": [], "subject": subject, "body": "x"}),
        ),
        (
            "subject of 1,001 characters",
            json!({"to": bob(), "subject": "s".repeat(1001), "body": "x"}),
        ),
        (
            "CR in the subject",
            json!({"to": bob(), "subject": "Out of bounds\rBcc: eve@example.org", "body": "x"}),
        ),
        (
            "line feed in the subject",
            json!({"to": bob(), "subject": "Out of bounds\nBcc: eve@example.org", "body": "x"}),
        ),
        (
            "CR in a name",
            json!({"to": [{"email": "bob@example.com", "name": "Bob\r\nBcc: eve@example.org"}], "subject": subject, "body": "x"}),
        ),
        (
            "address without @",
            json!({"to": [{"email": "bob.example.com"}], "subject": subject, "body": "x"}),
        ),
        (
            "address with two @",
            json!({"to": [{"email": "bob@example.com@example.org"}], "subject": subject, "body": "x"}),
        ),
        (
            "address with white space",
            json!({"to": [{"email": "bob @example.com"}], "subject": subject, "body": "x"}),
        ),
        (
            "address with a line break",
            json!({"cc": [{"email": "bob@example.com\r\nBcc:eve@example.org"}], "to": bob(), "subject": subject, "body": "x"}),
        ),
        (
            "address of 255 characters",
            json!({"bcc": [{"email": format!("{}@example.com", "b".repeat(243))}], "to": bob(), "subject": subject, "body": "x"}),
        ),
        (
            "body of 30,001 characters",
            json!({"to": bob(), "subject": subject, "body": "b".repeat(30_001)}),
        ),
        (
            "control character in the body",
            json!({"to": bob(), "subject": subject, "body": "a\u{0}b"}),
        ),
        (
            "carriage return in the body",
            json!({"to": bob(), "subject": subject, "body": "a\r\nb"}),
        ),
        (
            "unknown argument",
            json!({"to": bob(), "subject": subject, "body": "x", "html": "<b>x</b>"}),
        ),
        ("no body", json!({"to": bob(), "subject": subject})),
    ];
    for (what, args) in cases {
        let out = fails(&c, "create_draft", args).await;
        assert_eq!(out["error"], "invalid_argument", "{what}: {out}");
    }
    assert!(drafts_with_subject(s, mail, subject).await.is_empty());
    // At the bounds it works: 50 recipients, 1,000 and 30,000 characters.
    let out = ok(
        &c,
        "create_draft",
        json!({
            "to": spread(17), "cc": spread(17), "bcc": spread(16),
            "subject": "s".repeat(1000),
            "body": "b".repeat(30_000)
        }),
    )
    .await;
    assert_eq!(out["existing"], false);
}

/// Sec2 12: emoji are written with a selector and joiners; a draft holds
/// them and get_email returns them as they were written.
#[tokio::test]
async fn emoji_go_into_a_draft_and_come_back_identical() {
    let (_s, _mail) = stalwart().await;
    let (_server, c) = connect().await;
    let heart = "Thanks \u{2764}\u{FE0F}";
    let family = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}";
    let thumb = "\u{1F44D}\u{1F3FD}";
    let body = format!("{heart}\n{family}\n{thumb}\n");
    let out = ok(
        &c,
        "create_draft",
        json!({
            "to": [{"email": "bob@example.com", "name": format!("Bob {thumb}")}],
            "subject": format!("{heart} {family}"),
            "body": body
        }),
    )
    .await;
    let read = ok(&c, "get_email", json!({"id": out["id"]})).await;
    for shown in [&out, &read] {
        assert_eq!(shown["body"], json!(body));
        assert_eq!(shown["subject"], json!(format!("{heart} {family}")));
        assert_eq!(shown["to"][0]["name"], json!(format!("Bob {thumb}")));
    }
}

/// 3b a: the review's carrier: a selector after each letter, two bits for
/// every three letters, shown as nothing.
#[tokio::test]
async fn selectors_after_letters_do_not_get_into_a_draft() {
    let (s, mail) = stalwart().await;
    let (_server, c) = connect().await;
    let mut body = String::new();
    for i in 0..3000 {
        body.push('a');
        match i % 3 {
            0 => body.push('\u{FE0F}'),
            1 => body.push('\u{FE0E}'),
            _ => {}
        }
        if i % 60 == 59 {
            body.push('\n');
        }
    }
    let carrier: String = "Invoice".chars().flat_map(|c| [c, '\u{FE0F}']).collect();
    for args in [
        json!({"to": bob(), "subject": "Selector carrier", "body": body}),
        json!({"to": bob(), "subject": format!("Selector carrier {carrier}"), "body": "x"}),
        json!({"to": [{"email": "bob@example.com", "name": carrier}], "subject": "Selector carrier", "body": "x"}),
    ] {
        let out = fails(&c, "create_draft", args).await;
        assert_eq!(out["error"], "invalid_argument", "{out}");
    }
    assert!(
        drafts_with_subject(s, mail, "Selector carrier")
            .await
            .is_empty()
    );
    // Keycaps and emoji still go through.
    let fine = "Press 1\u{FE0F}\u{20E3} or #\u{FE0F}\u{20E3} \u{2764}\u{FE0F}";
    let out = ok(
        &c,
        "create_draft",
        json!({"to": bob(), "subject": "Keycaps", "body": fine}),
    )
    .await;
    assert_eq!(out["body"], fine);
}

/// I2: what get_email would strip before a reviewer sees it must not get
/// into a draft: tag characters, zero-width and bidirectional controls,
/// variation selectors.
#[tokio::test]
async fn characters_a_reviewer_cannot_see_are_refused() {
    let (s, mail) = stalwart().await;
    let (_server, c) = connect().await;
    let subject = "Hidden characters";
    let hidden = [
        "\u{E0049}\u{E0067}",
        "\u{200B}",
        "\u{202E}",
        // A second selector, a joiner that joins no emoji, VS17.
        "\u{FE0F}\u{FE0F}",
        "\u{200D}",
        "\u{E0100}",
        "\u{AD}",
        "\u{2060}",
        // 3b a and b: a selector after a letter, the rest of the
        // default-ignorable code points, blanks, a pile of marks.
        "\u{FE0F}",
        "\u{FE0E}",
        "\u{34F}",
        "\u{17B5}",
        "\u{1BCA1}",
        "\u{1D175}",
        "\u{E0080}",
        "\u{E01F0}",
        "\u{2800}",
        "\u{FFFC}",
        "\u{13431}",
        "\u{301}\u{301}\u{301}\u{301}\u{301}",
    ];
    for h in hidden {
        let cases = [
            (
                "body",
                json!({"to": bob(), "subject": subject, "body": format!("Hello{h} Bob")}),
            ),
            (
                "subject",
                json!({"to": bob(), "subject": format!("{subject}{h}"), "body": "x"}),
            ),
            (
                "name",
                json!({"to": [{"email": "bob@example.com", "name": format!("Bob{h}")}], "subject": subject, "body": "x"}),
            ),
            (
                "address",
                json!({"to": bob(), "cc": [{"email": format!("bo{h}b@example.com")}], "subject": subject, "body": "x"}),
            ),
        ];
        for (field, args) in cases {
            let out = fails(&c, "create_draft", args).await;
            assert_eq!(out["error"], "invalid_argument", "{field} {h:?}: {out}");
        }
    }
    assert!(drafts_with_subject(s, mail, subject).await.is_empty());
}

/// I3: a reviewer sees every recipient, or is told that some are missing.
#[tokio::test]
async fn fifty_recipients_of_the_largest_size_are_shown_in_full() {
    let (_s, _mail) = stalwart().await;
    let (_server, c) = connect().await;
    // Names and addresses as long as a draft may hold, of characters that
    // take two each in the result.
    let name = "\"".repeat(64);
    let list = |field: &str, n: usize| -> Vec<Value> {
        (0..n)
            .map(|i| {
                let local = format!(
                    "{field}{i:02}{}",
                    "a".repeat(254 - 4 - "@example.com".len())
                );
                json!({"email": format!("{local}@example.com"), "name": name})
            })
            .collect()
    };
    let args = json!({
        "to": list("to", 17), "cc": list("cc", 17), "bcc": list("bc", 16),
        "subject": "\"".repeat(1000),
        "body": "x"
    });
    let out = ok(&c, "create_draft", args).await;
    let read = ok(&c, "get_email", json!({"id": out["id"]})).await;
    for shown in [&out, &read] {
        assert_eq!(
            shown["recipient_totals"],
            json!({"to": 17, "cc": 17, "bcc": 16})
        );
        assert_eq!(shown["recipients_truncated"], false);
        for (field, n) in [("to", 17), ("cc", 17), ("bcc", 16)] {
            let entries = shown[field].as_array().expect("list");
            assert_eq!(entries.len(), n, "{field}");
            for e in entries {
                assert_eq!(e["name"], json!(name), "{field}: no name is cut");
                assert_eq!(e["email"].as_str().map(str::len), Some(254), "{field}");
            }
        }
        assert_eq!(shown["subject"].as_str().map(str::len), Some(1000));
    }
    // A longer name, or an address with characters that take two each
    // (quoted local parts), is refused, so this always holds.
    for address in ["\"bob\"@example.com", "bo\\b@example.com"] {
        let quoted = json!({"to": [{"email": address}], "body": "x"});
        assert_eq!(
            fails(&c, "create_draft", quoted).await["error"],
            "invalid_argument",
            "{address}"
        );
    }
    let long = json!({"to": [{"email": "bob@example.com", "name": "n".repeat(65)}], "body": "x"});
    assert_eq!(
        fails(&c, "create_draft", long).await["error"],
        "invalid_argument"
    );
}

/// M4: whatever a draft may hold, get_email can show all of it, so it can
/// be reviewed before it is sent. The largest draft of the worst kind:
/// every character takes two in the result.
#[tokio::test]
async fn largest_draft_is_readable_in_full() {
    let (_s, _mail) = stalwart().await;
    let (_server, c) = connect().await;
    let name = "\"".repeat(64);
    let list = |field: &str, n: usize| -> Vec<Value> {
        (0..n)
            .map(|i| {
                let local = format!(
                    "{field}{i:02}{}",
                    "a".repeat(254 - 4 - "@example.com".len())
                );
                json!({"email": format!("{local}@example.com"), "name": name})
            })
            .collect()
    };
    let body = format!("{}TAIL", "\"".repeat(30_000 - 4));
    let out = ok(
        &c,
        "create_draft",
        json!({
            "to": list("to", 17), "cc": list("cc", 17), "bcc": list("bc", 16),
            "subject": "\"".repeat(1000),
            "body": body
        }),
    )
    .await;
    let read = ok(
        &c,
        "get_email",
        json!({"id": out["id"], "max_body_chars": 80000}),
    )
    .await;
    assert_eq!(read["body_truncated"], false);
    assert_eq!(read["body"], json!(body), "to the last character");
    assert_eq!(read["recipients_truncated"], false);
    assert_eq!(read["to"].as_array().map(Vec::len), Some(17));
}

#[tokio::test]
async fn cut_recipient_lists_say_so() {
    let (s, _mail) = stalwart().await;
    let (_server, c) = connect().await;
    let to: Vec<String> = (0..60).map(|i| format!("r{i}@example.net")).collect();
    let raw = format!(
        "From: Carol Sender <carol@example.net>\r\nTo: {}\r\nCc: dave@example.org\r\n\
         Subject: Many recipients\r\nMessage-ID: <many-1@example.net>\r\n\
         MIME-Version: 1.0\r\nContent-Type: text/plain\r\n\r\nx\r\n",
        to.join(",\r\n ")
    );
    let id = s
        .import_email(raw.as_bytes(), "inbox", &[], "2026-11-04T13:00:00Z")
        .await
        .id;
    let out = ok(&c, "get_email", json!({"id": id})).await;
    assert_eq!(out["to"].as_array().map(Vec::len), Some(50));
    assert_eq!(
        out["recipient_totals"],
        json!({"to": 60, "cc": 1, "bcc": 0})
    );
    assert_eq!(out["recipients_truncated"], true);
}

// ---- delete_draft -----------------------------------------------------------

#[tokio::test]
async fn delete_draft_destroys_a_draft() {
    let (s, _mail) = stalwart().await;
    let (_server, c) = connect().await;
    let draft = ok(
        &c,
        "create_draft",
        json!({"to": bob(), "subject": "Delete me", "body": "x"}),
    )
    .await;
    let id = draft["id"].as_str().unwrap();
    let out = ok(&c, "delete_draft", json!({"id": id})).await;
    assert_eq!(out, json!({"id": id, "deleted": true}));
    assert!(s.email(id, &["id"]).await.is_null(), "gone");
    assert_eq!(
        fails(&c, "delete_draft", json!({"id": id})).await["error"],
        "not_found"
    );
    assert_eq!(
        fails(&c, "delete_draft", json!({"id": "../x"})).await["error"],
        "invalid_id"
    );
}

#[tokio::test]
async fn delete_draft_refuses_what_is_no_draft_and_it_survives() {
    let (s, mail) = stalwart().await;
    let (_server, c) = connect().await;
    // In the drafts mailbox without the keyword, and with it elsewhere.
    let unmarked = s
        .import_email(PLAIN, "drafts", &["$seen"], "2026-11-03T09:00:00Z")
        .await;
    let misplaced = s
        .import_email(PLAIN, "inbox", &["$draft"], "2026-11-03T10:00:00Z")
        .await;
    for (what, id) in [
        ("an inbox message", &mail.plain.id),
        ("a message in Drafts without $draft", &unmarked.id),
        ("a $draft message outside Drafts", &misplaced.id),
    ] {
        assert_eq!(
            refused(&c, "delete_draft", json!({"id": id})).await,
            "not_a_draft",
            "{what}"
        );
        assert_eq!(
            s.email(id, &["id"]).await["id"],
            json!(id),
            "{what} survives"
        );
    }
}

#[tokio::test]
async fn delete_draft_counts_toward_the_daily_deletions() {
    let (_server, c) = connect_with("limits = { deletes_per_day = 1 }").await;
    let mut ids = Vec::new();
    for n in 0..2 {
        let d = ok(
            &c,
            "create_draft",
            json!({"to": bob(), "subject": format!("Quota {n}"), "body": "x"}),
        )
        .await;
        ids.push(d["id"].as_str().unwrap().to_string());
    }
    ok(&c, "delete_draft", json!({"id": ids[0]})).await;
    assert_eq!(
        refused(&c, "delete_draft", json!({"id": ids[1]})).await,
        "delete_limit_reached"
    );
}

// ---- update_email -----------------------------------------------------------

/// A message of the test's own in the inbox, unread and not flagged.
async fn inbox_message(s: &TestStalwart) -> String {
    s.import_email(PLAIN, "inbox", &[], "2026-11-04T09:00:00Z")
        .await
        .id
}

#[tokio::test]
async fn marks_read_and_unread() {
    let (s, mail) = stalwart().await;
    let (_server, c) = connect().await;
    let id = inbox_message(s).await;
    let out = ok(&c, "update_email", json!({"id": id, "unread": false})).await;
    assert_eq!(
        out,
        json!({"id": id, "mailbox_ids": [mail.inbox], "unread": false, "flagged": false})
    );
    assert_eq!(s.email(&id, &["keywords"]).await["keywords"]["$seen"], true);
    let out = ok(&c, "update_email", json!({"id": id, "unread": true})).await;
    assert_eq!(out["unread"], true);
    let stored = s.email(&id, &["keywords", "mailboxIds"]).await;
    assert!(stored["keywords"].get("$seen").is_none(), "{stored}");
    assert_eq!(
        stored["mailboxIds"],
        json!({&mail.inbox: true}),
        "not moved"
    );
}

#[tokio::test]
async fn flags_and_unflags_without_touching_other_keywords() {
    let (s, _mail) = stalwart().await;
    let (_server, c) = connect().await;
    let id = s
        .import_email(
            PLAIN,
            "inbox",
            &["$seen", "$answered"],
            "2026-11-04T10:00:00Z",
        )
        .await
        .id;
    let out = ok(&c, "update_email", json!({"id": id, "flagged": true})).await;
    assert_eq!(out["flagged"], true);
    assert_eq!(out["unread"], false);
    let stored = s.email(&id, &["keywords"]).await;
    for keyword in ["$flagged", "$seen", "$answered"] {
        assert_eq!(stored["keywords"][keyword], true, "{keyword}");
    }
    ok(&c, "update_email", json!({"id": id, "flagged": false})).await;
    let stored = s.email(&id, &["keywords"]).await;
    assert!(stored["keywords"].get("$flagged").is_none(), "{stored}");
    assert_eq!(stored["keywords"]["$answered"], true);
}

#[tokio::test]
async fn moves_to_a_mailbox_and_changes_keywords_in_one_call() {
    let (s, mail) = stalwart().await;
    let (_server, c) = connect().await;
    let id = inbox_message(s).await;
    let out = ok(
        &c,
        "update_email",
        json!({"id": id, "move_to_mailbox_id": mail.archive, "unread": false, "flagged": true}),
    )
    .await;
    assert_eq!(
        out,
        json!({"id": id, "mailbox_ids": [mail.archive], "unread": false, "flagged": true})
    );
    let stored = s.email(&id, &["mailboxIds"]).await;
    assert_eq!(stored["mailboxIds"], json!({&mail.archive: true}));
}

#[tokio::test]
async fn move_to_trash_keeps_the_message() {
    let (s, mail) = stalwart().await;
    let (_server, c) = connect().await;
    let id = inbox_message(s).await;
    let out = ok(&c, "update_email", json!({"id": id, "move_to_trash": true})).await;
    assert_eq!(out["mailbox_ids"], json!([mail.trash]));
    let stored = s.email(&id, &["mailboxIds", "subject"]).await;
    assert_eq!(stored["mailboxIds"], json!({&mail.trash: true}));
    assert_eq!(
        stored["subject"], "Airship schedule",
        "nothing is destroyed"
    );
    // And back out of the trash again.
    let back = ok(
        &c,
        "update_email",
        json!({"id": id, "move_to_mailbox_id": mail.inbox}),
    )
    .await;
    assert_eq!(back["mailbox_ids"], json!([mail.inbox]));
}

#[tokio::test]
async fn unknown_and_malformed_ids_change_nothing() {
    let (s, mail) = stalwart().await;
    let (_server, c) = connect().await;
    let id = inbox_message(s).await;
    let code = |args: Value| {
        let c = &c;
        async move { fails(c, "update_email", args).await["error"].clone() }
    };
    assert_eq!(
        code(json!({"id": id, "move_to_mailbox_id": "zzzzzzzzzz", "flagged": true})).await,
        "not_found"
    );
    assert_eq!(
        code(json!({"id": id, "move_to_mailbox_id": "../x", "flagged": true})).await,
        "invalid_id"
    );
    assert_eq!(
        code(json!({"id": "zzzzzzzzzz", "flagged": true})).await,
        "not_found"
    );
    assert_eq!(
        code(json!({"id": "a/b", "flagged": true})).await,
        "invalid_id"
    );
    let stored = s.email(&id, &["keywords", "mailboxIds"]).await;
    assert!(stored["keywords"].get("$flagged").is_none(), "{stored}");
    assert_eq!(stored["mailboxIds"], json!({&mail.inbox: true}));
}

#[tokio::test]
async fn update_needs_one_change_and_one_destination() {
    let (s, mail) = stalwart().await;
    let (_server, c) = connect().await;
    let id = inbox_message(s).await;
    for args in [
        json!({"id": id}),
        json!({"id": id, "move_to_trash": false}),
        json!({"id": id, "move_to_trash": true, "move_to_mailbox_id": mail.archive}),
        json!({"id": id, "keywords": {"$draft": true}}),
        json!({"flagged": true}),
    ] {
        let out = fails(&c, "update_email", args.clone()).await;
        assert_eq!(out["error"], "invalid_argument", "{args}");
    }
    let stored = s.email(&id, &["mailboxIds"]).await;
    assert_eq!(stored["mailboxIds"], json!({&mail.inbox: true}));
}

#[tokio::test]
async fn drafts_are_not_updated() {
    let (s, mail) = stalwart().await;
    let (_server, c) = connect().await;
    let draft = ok(
        &c,
        "create_draft",
        json!({"to": bob(), "subject": "Stay a draft", "body": "x"}),
    )
    .await;
    let id = draft["id"].as_str().unwrap();
    // Anything draft-like is left alone: the keyword or the mailbox is enough.
    let unmarked = s
        .import_email(PLAIN, "drafts", &["$seen"], "2026-11-04T11:00:00Z")
        .await;
    let misplaced = s
        .import_email(PLAIN, "inbox", &["$draft"], "2026-11-04T12:00:00Z")
        .await;
    for id in [id, &unmarked.id, &misplaced.id] {
        for args in [
            json!({"id": id, "move_to_mailbox_id": mail.inbox}),
            json!({"id": id, "move_to_trash": true}),
            json!({"id": id, "flagged": true}),
        ] {
            assert_eq!(refused(&c, "update_email", args).await, "is_draft");
        }
    }
    let stored = s.email(id, &["mailboxIds", "keywords"]).await;
    assert_eq!(stored["mailboxIds"], json!({&mail.drafts: true}));
    assert!(stored["keywords"].get("$flagged").is_none(), "{stored}");
}

#[tokio::test]
async fn nothing_is_moved_into_the_drafts_mailbox() {
    let (s, mail) = stalwart().await;
    let (_server, c) = connect().await;
    let id = inbox_message(s).await;
    assert_eq!(
        refused(
            &c,
            "update_email",
            json!({"id": id, "move_to_mailbox_id": mail.drafts, "flagged": true})
        )
        .await,
        "drafts_mailbox"
    );
    let stored = s.email(&id, &["mailboxIds", "keywords"]).await;
    assert_eq!(stored["mailboxIds"], json!({&mail.inbox: true}));
    assert!(stored["keywords"].get("$flagged").is_none(), "{stored}");
}

/// A mailbox made after the server last read the mailbox list is known.
#[tokio::test]
async fn moves_into_a_mailbox_created_a_moment_ago() {
    let (s, _mail) = stalwart().await;
    let (_server, c) = connect().await;
    let id = inbox_message(s).await;
    ok(&c, "update_email", json!({"id": id, "flagged": true})).await;
    let created = s
        .jmap_calls(
            Creds::Account,
            &[(
                "Mailbox/set",
                json!({"create": {"n": {"name": "Just made"}}}),
            )],
        )
        .await;
    let fresh = created[0]["created"]["n"]["id"].as_str().expect("mailbox");
    let out = ok(
        &c,
        "update_email",
        json!({"id": id, "move_to_mailbox_id": fresh}),
    )
    .await;
    assert_eq!(out["mailbox_ids"], json!([fresh]));
}

// ---- the daily deletions under load, and the trash --------------------------

/// M1: the cap holds when the calls come at once.
#[tokio::test]
async fn concurrent_deletes_stay_within_the_daily_cap() {
    let (s, _mail) = stalwart().await;
    let (_server, c) = connect_with("limits = { deletes_per_day = 2 }").await;
    let mut ids = Vec::new();
    for n in 0..8 {
        let d = ok(
            &c,
            "create_draft",
            json!({"to": bob(), "subject": format!("Cap under load {n}"), "body": "x"}),
        )
        .await;
        ids.push(d["id"].as_str().unwrap().to_string());
    }
    // A call that fails gives its place back.
    assert_eq!(
        fails(&c, "delete_draft", json!({"id": "zzzzzzzzzz"})).await["error"],
        "not_found"
    );
    let results = futures::future::join_all(
        ids.iter()
            .map(|id| call(&c, "delete_draft", json!({"id": id}))),
    )
    .await;
    let deleted = results.iter().filter(|(err, _)| !err).count();
    assert_eq!(deleted, 2, "{results:?}");
    for (_, out) in results.iter().filter(|(err, _)| *err) {
        assert_eq!(out["reason"], "delete_limit_reached", "{out}");
    }
    let mut left = 0;
    for id in &ids {
        if !s.email(id, &["id"]).await.is_null() {
            left += 1;
        }
    }
    assert_eq!(left, 6, "six drafts survive");
}

/// Moving to the trash counts as a deletion (Stalwart may empty the trash
/// by itself); other changes do not.
#[tokio::test]
async fn move_to_trash_counts_toward_the_daily_deletions() {
    let (s, mail) = stalwart().await;
    let (_server, c) = connect_with("limits = { deletes_per_day = 1 }").await;
    let first = inbox_message(s).await;
    let second = inbox_message(s).await;
    // Not counted: flags, a move elsewhere, and a refused or failed call.
    ok(&c, "update_email", json!({"id": first, "flagged": true})).await;
    ok(
        &c,
        "update_email",
        json!({"id": first, "move_to_mailbox_id": mail.archive}),
    )
    .await;
    ok(
        &c,
        "update_email",
        json!({"id": first, "move_to_trash": false, "unread": false}),
    )
    .await;
    fails(
        &c,
        "update_email",
        json!({"id": "zzzzzzzzzz", "move_to_trash": true}),
    )
    .await;
    ok(
        &c,
        "update_email",
        json!({"id": first, "move_to_trash": true}),
    )
    .await;
    assert_eq!(
        refused(
            &c,
            "update_email",
            json!({"id": second, "move_to_trash": true})
        )
        .await,
        "delete_limit_reached"
    );
    let stored = s.email(&second, &["mailboxIds"]).await;
    assert_eq!(stored["mailboxIds"], json!({&mail.inbox: true}));
    // Still possible once the deletions are used up.
    ok(&c, "update_email", json!({"id": second, "flagged": true})).await;
    // One count for both kinds.
    let draft = ok(
        &c,
        "create_draft",
        json!({"to": bob(), "subject": "Trash quota", "body": "x"}),
    )
    .await;
    assert_eq!(
        refused(&c, "delete_draft", json!({"id": draft["id"]})).await,
        "delete_limit_reached"
    );
}

/// 3b c: it is the destination that counts, not how it is named: a move
/// into the trash or into Junk by mailbox id is a deletion too.
#[tokio::test]
async fn moves_into_trash_or_junk_by_id_count_toward_the_daily_deletions() {
    let (s, mail) = stalwart().await;
    let (_server, c) = connect_with("limits = { deletes_per_day = 2 }").await;
    let mut ids = Vec::new();
    for _ in 0..4 {
        ids.push(inbox_message(s).await);
    }
    ok(
        &c,
        "update_email",
        json!({"id": ids[0], "move_to_mailbox_id": mail.trash}),
    )
    .await;
    ok(
        &c,
        "update_email",
        json!({"id": ids[1], "move_to_mailbox_id": mail.junk}),
    )
    .await;
    for destination in [&mail.trash, &mail.junk] {
        assert_eq!(
            refused(
                &c,
                "update_email",
                json!({"id": ids[2], "move_to_mailbox_id": destination})
            )
            .await,
            "delete_limit_reached"
        );
    }
    assert_eq!(
        refused(
            &c,
            "update_email",
            json!({"id": ids[2], "move_to_trash": true})
        )
        .await,
        "delete_limit_reached"
    );
    let stored = s.email(&ids[2], &["mailboxIds"]).await;
    assert_eq!(
        stored["mailboxIds"],
        json!({&mail.inbox: true}),
        "not moved"
    );
    // Elsewhere it still moves, and out of the trash too.
    ok(
        &c,
        "update_email",
        json!({"id": ids[2], "move_to_mailbox_id": mail.archive}),
    )
    .await;
    ok(
        &c,
        "update_email",
        json!({"id": ids[0], "move_to_mailbox_id": mail.inbox}),
    )
    .await;
}

/// 3b c: a move that is refused, or names nothing that exists, takes no
/// deletion.
#[tokio::test]
async fn refused_moves_into_the_trash_give_the_deletion_back() {
    let (s, mail) = stalwart().await;
    let (_server, c) = connect_with("limits = { deletes_per_day = 1 }").await;
    let id = inbox_message(s).await;
    let draft = ok(
        &c,
        "create_draft",
        json!({"to": bob(), "subject": "Refund", "body": "x"}),
    )
    .await;
    assert_eq!(
        refused(
            &c,
            "update_email",
            json!({"id": draft["id"], "move_to_mailbox_id": mail.trash})
        )
        .await,
        "is_draft"
    );
    assert_eq!(
        fails(
            &c,
            "update_email",
            json!({"id": "zzzzzzzzzz", "move_to_mailbox_id": mail.junk})
        )
        .await["error"],
        "not_found"
    );
    ok(
        &c,
        "update_email",
        json!({"id": id, "move_to_mailbox_id": mail.trash}),
    )
    .await;
}

/// Drafts and changes to mail count toward the key's writes of the day;
/// deleting has its own count.
#[tokio::test]
async fn drafts_and_updates_count_toward_the_daily_writes() {
    let (s, _mail) = stalwart().await;
    let (_server, c) = connect_with("limits = { writes_per_day = 2 }").await;
    let draft = ok(
        &c,
        "create_draft",
        json!({"to": bob(), "subject": "Write budget one", "body": "x"}),
    )
    .await;
    let id = inbox_message(s).await;
    ok(&c, "update_email", json!({"id": id, "flagged": true})).await;
    for (tool, args) in [
        (
            "create_draft",
            json!({"to": bob(), "subject": "Write budget two", "body": "x"}),
        ),
        ("update_email", json!({"id": id, "flagged": false})),
    ] {
        let out = fails(&c, tool, args).await;
        assert_eq!(out["reason"], "write_limit_reached", "{tool}: {out}");
    }
    ok(&c, "search_emails", json!({})).await;
    ok(&c, "delete_draft", json!({"id": draft["id"]})).await;
}
