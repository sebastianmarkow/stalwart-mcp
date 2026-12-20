//! `send_draft` and what a `send` key sees, through an MCP client against
//! stalwart-mcp and a live Stalwart container. Mail goes to the second
//! account (`bob@example.com`), delivered locally.

mod support;

use std::time::Duration;

use serde_json::{Value, json};
use support::server::{McpClient, TestServer, call, captured_logs, client, spawn, tool_names};
use support::stalwart::{
    APP_PASSWORD_PERMISSIONS, Creds, Imported, MAIL_SEND_PERMISSIONS, TestStalwart, shared,
};

const PLAIN: &[u8] = include_bytes!("fixtures/mail/plain.eml");

/// Sending allowed to the test domain.
const ALLOW_EXAMPLE_COM: &str = "mail.send_allowed_recipients = [\"*@example.com\"]";

struct Mail {
    /// App password with the calendar permissions and the mail-send ones.
    password: String,
    /// `plain.eml` in the inbox.
    plain: Imported,
    drafts: String,
    sent: String,
    inbox: String,
    junk: String,
}

static MAIL: tokio::sync::OnceCell<Mail> = tokio::sync::OnceCell::const_new();

async fn stalwart() -> (&'static TestStalwart, &'static Mail) {
    let s = shared().await;
    let mail = MAIL
        .get_or_init(|| async {
            let permissions: Vec<&str> = APP_PASSWORD_PERMISSIONS
                .iter()
                .chain(MAIL_SEND_PERMISSIONS.iter().skip(1))
                .copied()
                .collect();
            let plain = s
                .import_email(PLAIN, "inbox", &[], "2026-11-02T09:00:00Z")
                .await;
            s.wait_until_searchable("zeppelin", &plain.id).await;
            Mail {
                password: s.create_app_password(&permissions).await,
                plain,
                drafts: s.mailbox_id("drafts").await,
                sent: s.mailbox_id("sent").await,
                inbox: s.mailbox_id("inbox").await,
                junk: s.mailbox_id("junk").await,
            }
        })
        .await;
    (s, mail)
}

/// A stalwart-mcp on the send app password with `extra_toml`, a client
/// with the `write` key (it makes the drafts) and one with the `send` key.
async fn connect(extra_toml: &str) -> (TestServer, McpClient, McpClient) {
    let (s, mail) = stalwart().await;
    let server = spawn(s.http_base.as_str(), &s.user, &mail.password, extra_toml).await;
    let writer = client(&server, &server.mail_write_key).await;
    let sender = client(&server, &server.mail_send_key).await;
    (server, writer, sender)
}

async fn ok(c: &McpClient, tool: &str, args: Value) -> Value {
    let (err, out) = call(c, tool, args).await;
    assert!(!err, "{tool}: {out}");
    out
}

async fn fails(c: &McpClient, tool: &str, args: Value) -> Value {
    let (err, out) = call(c, tool, args).await;
    assert!(err, "{tool} should fail: {out}");
    out
}

/// Calls a tool that must be refused; returns the error.
async fn refused(c: &McpClient, tool: &str, args: Value, reason: &str) -> Value {
    let out = fails(c, tool, args).await;
    assert_eq!(out["error"], "refused", "{out}");
    assert_eq!(out["reason"], reason, "{out}");
    out
}

/// A draft to bob with this subject, made with the write key; its id.
async fn draft_to_bob(writer: &McpClient, subject: &str) -> String {
    draft(
        writer,
        json!({"to": [{"email": "bob@example.com"}], "subject": subject, "body": "Hello Bob."}),
    )
    .await
}

async fn draft(writer: &McpClient, args: Value) -> String {
    ok(writer, "create_draft", args).await["id"]
        .as_str()
        .expect("draft id")
        .to_string()
}

/// A draft stored as another mail client would: the raw message in Drafts
/// with `$draft`.
async fn foreign_draft(s: &TestStalwart, headers: &str) -> String {
    let raw = format!(
        "{headers}Date: Mon, 02 Nov 2026 09:00:00 +0000\r\nMIME-Version: 1.0\r\n\
         Content-Type: text/plain; charset=utf-8\r\n\r\nA draft from elsewhere.\r\n"
    );
    s.import_email(
        raw.as_bytes(),
        "drafts",
        &["$draft", "$seen"],
        "2026-11-05T09:00:00Z",
    )
    .await
    .id
}

/// How many messages with this subject bob has, after waiting `secs` for
/// `expected` of them.
async fn bob_has(s: &TestStalwart, subject: &str, expected: usize, secs: u64) -> usize {
    s.other_inbox(subject, expected, Duration::from_secs(secs), &[])
        .await
        .len()
}

/// The submission of the message `id`, read with the account password.
async fn submission_of(s: &TestStalwart, id: &str) -> Value {
    let got = s
        .jmap_calls(
            Creds::Account,
            &[("EmailSubmission/get", json!({"ids": null}))],
        )
        .await;
    got[0]["list"]
        .as_array()
        .expect("submissions")
        .iter()
        .find(|submission| submission["emailId"] == id)
        .unwrap_or_else(|| panic!("no submission of {id}"))
        .clone()
}

async fn still_a_draft(s: &TestStalwart, mail: &Mail, id: &str) {
    let stored = s.email(id, &["mailboxIds", "keywords"]).await;
    assert_eq!(stored["mailboxIds"], json!({&mail.drafts: true}));
    assert_eq!(stored["keywords"]["$draft"], true);
}

// ---- what a send key sees ---------------------------------------------------

#[tokio::test]
async fn send_key_lists_the_drafts_tools_only() {
    let (_server, writer, sender) = connect(ALLOW_EXAMPLE_COM).await;
    let names = tool_names(&sender).await;
    for tool in ["search_emails", "get_email", "delete_draft", "send_draft"] {
        assert!(names.contains(&tool.to_string()), "{tool} in {names:?}");
    }
    for (tool, args) in [
        ("list_mailboxes", json!({})),
        ("get_thread", json!({"id": "a"})),
        (
            "create_draft",
            json!({"to": [{"email": "bob@example.com"}], "body": "x"}),
        ),
        ("update_email", json!({"id": "a", "flagged": true})),
    ] {
        assert!(!names.contains(&tool.to_string()), "{tool} in {names:?}");
        assert_eq!(
            fails(&sender, tool, args).await["error"],
            "not_permitted",
            "{tool}"
        );
    }
    // The calendar level of the key still counts.
    assert!(names.contains(&"list_events".to_string()), "{names:?}");
    // A write key neither lists nor may call send_draft.
    assert!(
        !tool_names(&writer)
            .await
            .contains(&"send_draft".to_string())
    );
    let id = draft_to_bob(&writer, "Send: a write key may not").await;
    assert_eq!(
        fails(&writer, "send_draft", json!({"id": id})).await["error"],
        "not_permitted"
    );
}

#[tokio::test]
async fn keys_without_the_send_level_cannot_send() {
    let (s, mail) = stalwart().await;
    let (server, writer, _sender) = connect(ALLOW_EXAMPLE_COM).await;
    let subject = "Send: other keys may not";
    let id = draft_to_bob(&writer, subject).await;
    for key in [&server.key, &server.read_key, &server.mail_key] {
        let c = client(&server, key).await;
        assert!(!tool_names(&c).await.contains(&"send_draft".to_string()));
        assert_eq!(
            fails(&c, "send_draft", json!({"id": id})).await["error"],
            "not_permitted"
        );
    }
    still_a_draft(s, mail, &id).await;
    assert_eq!(bob_has(s, subject, 1, 1).await, 0);
}

#[tokio::test]
async fn send_draft_is_annotated_as_what_it_is() {
    let (_server, _writer, sender) = connect("").await;
    let tools = sender.list_all_tools().await.unwrap();
    let t = tools.iter().find(|t| t.name == "send_draft").expect("tool");
    let a = t.annotations.as_ref().expect("annotations");
    assert_eq!(a.read_only_hint, Some(false));
    assert_eq!(a.destructive_hint, Some(true));
    assert_eq!(a.idempotent_hint, Some(false));
    assert_eq!(a.open_world_hint, Some(true));
}

#[tokio::test]
async fn send_key_searches_drafts_only() {
    let (s, mail) = stalwart().await;
    let (_server, writer, sender) = connect("").await;
    let id = draft_to_bob(&writer, "Send: visible to the send key").await;
    // In Drafts without the keyword: no draft, so not shown either.
    let unmarked = s
        .import_email(PLAIN, "drafts", &["$seen"], "2026-11-05T10:00:00Z")
        .await;
    for args in [json!({}), json!({"mailbox_id": mail.drafts})] {
        let out = ok(&sender, "search_emails", args).await;
        let emails = out["emails"].as_array().expect("emails");
        assert!(emails.iter().any(|e| e["id"] == json!(id)), "{out}");
        for e in emails {
            assert_eq!(e["mailbox_ids"], json!([mail.drafts]), "{e}");
            assert_ne!(e["id"], json!(mail.plain.id));
            assert_ne!(e["id"], json!(unmarked.id));
        }
    }
    // The inbox message matches this (no draft does), and is not found.
    let out = ok(&sender, "search_emails", json!({"from": "carol"})).await;
    assert_eq!(out["total"], 0, "{out}");
    for args in [
        json!({"mailbox_id": mail.inbox}),
        json!({"mailbox_id": mail.junk}),
    ] {
        refused(&sender, "search_emails", args, "drafts_only").await;
    }
    // The write key on the same server still searches everything.
    let all = ok(&writer, "search_emails", json!({"from": "carol"})).await;
    assert!(all["total"].as_u64().is_some_and(|n| n >= 1), "{all}");
}

#[tokio::test]
async fn send_key_reads_drafts_only() {
    let (s, mail) = stalwart().await;
    let (_server, writer, sender) = connect("").await;
    let id = draft_to_bob(&writer, "Send: readable by the send key").await;
    let out = ok(&sender, "get_email", json!({"id": id})).await;
    assert_eq!(out["subject"], "Send: readable by the send key");
    assert_eq!(out["body"], "Hello Bob.");
    let unmarked = s
        .import_email(PLAIN, "drafts", &["$seen"], "2026-11-05T11:00:00Z")
        .await;
    let misplaced = s
        .import_email(PLAIN, "inbox", &["$draft"], "2026-11-05T12:00:00Z")
        .await;
    for id in [&mail.plain.id, &unmarked.id, &misplaced.id] {
        let out = refused(&sender, "get_email", json!({"id": id}), "not_a_draft").await;
        assert!(!out.to_string().contains("zeppelin"), "no content: {out}");
        assert!(!out.to_string().contains("Airship"), "no content: {out}");
    }
    assert_eq!(
        fails(&sender, "get_email", json!({"id": "zzzzzzzzzz"})).await["error"],
        "not_found"
    );
    // The write key reads the inbox message as before.
    ok(&writer, "get_email", json!({"id": mail.plain.id})).await;
}

// ---- send_draft -------------------------------------------------------------

#[tokio::test]
async fn sends_a_draft_to_bob() {
    let (s, mail) = stalwart().await;
    let (_server, writer, sender) = connect(ALLOW_EXAMPLE_COM).await;
    let subject = "Send: delivered";
    let id = draft_to_bob(&writer, subject).await;
    let out = ok(&sender, "send_draft", json!({"id": id})).await;
    assert_eq!(out["id"], json!(id));
    assert_eq!(out["recipients"], 1);
    assert_eq!(out["moved_to_sent"], true);
    let fields: Vec<&String> = out.as_object().unwrap().keys().collect();
    assert_eq!(fields, ["id", "recipients", "moved_to_sent"]);
    assert!(
        !out.to_string().contains("bob@example.com"),
        "no addresses in the result: {out}"
    );

    let delivered = s
        .other_inbox(
            subject,
            1,
            Duration::from_secs(5),
            &["from", "to", "textBody", "bodyValues"],
        )
        .await;
    assert_eq!(delivered.len(), 1, "bob has it within 5 s");
    assert_eq!(delivered[0]["from"][0]["email"], "alice@example.com");
    assert_eq!(delivered[0]["to"][0]["email"], "bob@example.com");

    // The draft is in Sent and no draft any more.
    let stored = s.email(&id, &["mailboxIds", "keywords"]).await;
    assert_eq!(stored["mailboxIds"], json!({&mail.sent: true}));
    assert!(stored["keywords"].get("$draft").is_none(), "{stored}");
    // So it cannot be sent again, and the send key no longer reads it.
    refused(&sender, "send_draft", json!({"id": id}), "not_a_draft").await;
    refused(&sender, "get_email", json!({"id": id}), "not_a_draft").await;
    assert_eq!(bob_has(s, subject, 2, 1).await, 1, "one copy");

    // The envelope is the one built here, read back with the account password.
    let submitted = submission_of(s, &id).await;
    let submission = submitted["id"].as_str().expect("submission id");
    let envelope = &submitted["envelope"];
    assert_eq!(envelope["mailFrom"]["email"], "alice@example.com");
    assert_eq!(
        envelope["rcptTo"],
        json!([{"email": "bob@example.com", "parameters": null}])
    );

    // One audit line: who, which draft, which submission, how many.
    let logs = captured_logs();
    let line = logs
        .lines()
        .find(|l| l.contains("mail sent") && l.contains(&format!("draft=\"{id}\"")))
        .unwrap_or_else(|| panic!("no audit line for {id}"));
    assert!(line.contains("INFO"), "{line}");
    assert!(line.contains("client=\"test-mail-sender\""), "{line}");
    assert!(
        line.contains(&format!("submission=\"{submission}\"")),
        "{line}"
    );
    assert!(line.contains("recipients=1"), "{line}");
    assert!(
        !line.contains("example.com") && !line.contains("delivered"),
        "{line}"
    );
}

/// The same request written and sent twice: each draft has a Message-ID of
/// its own (receiving servers drop a second mail with a known id), and
/// both mails arrive.
#[tokio::test]
async fn the_same_request_sent_twice_arrives_twice() {
    let (s, _mail) = stalwart().await;
    let (_server, writer, sender) = connect(ALLOW_EXAMPLE_COM).await;
    let subject = "Send: and once more";
    let args = json!({
        "to": [{"email": "bob@example.com"}],
        "subject": subject,
        "body": "x"
    });
    let first = ok(&writer, "create_draft", args.clone()).await;
    ok(&sender, "send_draft", json!({"id": first["id"]})).await;
    let second = ok(&writer, "create_draft", args).await;
    assert_ne!(second["id"], first["id"]);
    ok(&sender, "send_draft", json!({"id": second["id"]})).await;

    let delivered = s
        .other_inbox(subject, 2, Duration::from_secs(5), &["messageId"])
        .await;
    assert_eq!(delivered.len(), 2, "bob has both copies");
    assert_ne!(delivered[0]["messageId"], delivered[1]["messageId"]);
}

#[tokio::test]
async fn envelope_holds_every_checked_recipient_once() {
    let (s, _mail) = stalwart().await;
    let (_server, writer, sender) = connect(ALLOW_EXAMPLE_COM).await;
    let id = draft(
        &writer,
        json!({
            "to": [{"email": "bob@example.com"}, {"email": "alice@example.com"}],
            "cc": [{"email": "Bob@Example.com", "name": "Bob again"}],
            "subject": "Send: envelope",
            "body": "x"
        }),
    )
    .await;
    let out = ok(&sender, "send_draft", json!({"id": id})).await;
    assert_eq!(out["recipients"], 2, "bob counts once");
    let submitted = submission_of(s, &id).await;
    let rcpt: Vec<&str> = submitted["envelope"]["rcptTo"]
        .as_array()
        .expect("rcptTo")
        .iter()
        .filter_map(|r| r["email"].as_str())
        .collect();
    assert_eq!(rcpt, ["bob@example.com", "alice@example.com"]);
    assert_eq!(
        bob_has(s, "Send: envelope", 2, 2).await,
        1,
        "one copy for bob"
    );
}

#[tokio::test]
async fn recipient_outside_the_allowlist_is_refused_and_nothing_is_sent() {
    let (s, mail) = stalwart().await;
    let (_server, writer, sender) = connect(ALLOW_EXAMPLE_COM).await;
    let cases = [
        (
            "Send: outsider in to",
            json!({"to": [{"email": "bob@example.com"}, {"email": "eve@example.org"}]}),
        ),
        (
            "Send: outsider in cc",
            json!({"to": [{"email": "bob@example.com"}], "cc": [{"email": "eve@example.org"}]}),
        ),
        (
            "Send: outsider in bcc",
            json!({"to": [{"email": "bob@example.com"}], "bcc": [{"email": "eve@example.org"}]}),
        ),
        (
            "Send: subdomain is another domain",
            json!({"to": [{"email": "bob@example.com"}, {"email": "eve@sub.example.com"}]}),
        ),
    ];
    for (subject, recipients) in cases {
        let mut args = recipients;
        args["subject"] = json!(subject);
        args["body"] = json!("x");
        let id = draft(&writer, args).await;
        let out = refused(
            &sender,
            "send_draft",
            json!({"id": id}),
            "recipient_not_allowed",
        )
        .await;
        let text = out.to_string();
        assert!(text.contains("1 of the draft's 2 recipients"), "{text}");
        assert!(
            !text.contains("eve@") && !text.contains("example.org"),
            "{text}"
        );
        still_a_draft(s, mail, &id).await;
        assert_eq!(bob_has(s, subject, 1, 1).await, 0, "{subject}");
    }
    // An operator sees the attempts: a WARN line with the client, the
    // reason and the count, and no address.
    let logs = captured_logs();
    let line = logs
        .lines()
        .find(|l| l.contains("send refused") && l.contains("recipient_not_allowed"))
        .expect("a WARN line for the refusal");
    assert!(line.contains("WARN"), "{line}");
    assert!(line.contains("client=\"test-mail-sender\""), "{line}");
    assert!(line.contains("count=1"), "{line}");
    assert!(!line.contains('@'), "{line}");
}

#[tokio::test]
async fn without_an_allowlist_nothing_is_sent() {
    let (s, mail) = stalwart().await;
    for extra in ["", "mail.send_limit_per_day = 5"] {
        let (_server, writer, sender) = connect(extra).await;
        let subject = format!("Send: not configured {}", extra.len());
        let id = draft_to_bob(&writer, &subject).await;
        refused(
            &sender,
            "send_draft",
            json!({"id": id}),
            "send_not_configured",
        )
        .await;
        still_a_draft(s, mail, &id).await;
        assert_eq!(bob_has(s, &subject, 1, 1).await, 0);
    }
}

#[tokio::test]
async fn daily_cap_stops_the_second_send() {
    let (s, mail) = stalwart().await;
    let extra = format!("{ALLOW_EXAMPLE_COM}\nmail.send_limit_per_day = 1");
    let (_server, writer, sender) = connect(&extra).await;
    let first = draft_to_bob(&writer, "Send: cap first").await;
    let second = draft_to_bob(&writer, "Send: cap second").await;
    // Refusals before the cap do not use it up.
    refused(
        &sender,
        "send_draft",
        json!({"id": mail.plain.id}),
        "not_a_draft",
    )
    .await;
    ok(&sender, "send_draft", json!({"id": first})).await;
    let out = refused(
        &sender,
        "send_draft",
        json!({"id": second}),
        "limit_reached",
    )
    .await;
    assert!(
        out["message"]
            .as_str()
            .is_some_and(|m| m.contains("send_limit_per_day"))
    );
    still_a_draft(s, mail, &second).await;
    assert_eq!(bob_has(s, "Send: cap first", 1, 5).await, 1);
    assert_eq!(bob_has(s, "Send: cap second", 1, 1).await, 0);
    let logs = captured_logs();
    let line = logs
        .lines()
        .find(|l| l.contains("send refused") && l.contains("limit_reached"))
        .expect("a WARN line for the cap");
    assert!(line.contains("WARN") && line.contains("count=1"), "{line}");
}

#[tokio::test]
async fn concurrent_sends_of_one_draft_send_it_once() {
    let (s, _mail) = stalwart().await;
    let (server, writer, sender) = connect(ALLOW_EXAMPLE_COM).await;
    let other_sender = client(&server, &server.mail_send_key).await;
    let subject = "Send: racing";
    let id = draft_to_bob(&writer, subject).await;
    let (a, b) = tokio::join!(
        call(&sender, "send_draft", json!({"id": id})),
        call(&other_sender, "send_draft", json!({"id": id}))
    );
    let (sent, lost): (Vec<_>, Vec<_>) = [a, b].into_iter().partition(|(err, _)| !err);
    assert_eq!(sent.len(), 1, "one call sent it: {sent:?} {lost:?}");
    assert_eq!(lost[0].1["reason"], "not_a_draft", "{lost:?}");
    assert_eq!(bob_has(s, subject, 2, 3).await, 1, "bob has one copy");
}

/// RFC 8621 section 7.5: the server removes Bcc during delivery. If this
/// fails, drafts with a Bcc must not be sent at all (the design's `has_bcc`).
#[tokio::test]
async fn bcc_recipient_gets_the_mail_and_no_copy_shows_the_bcc() {
    let (s, mail) = stalwart().await;
    let (_server, writer, sender) = connect(ALLOW_EXAMPLE_COM).await;
    let subject = "Send: blind copy";
    let id = draft(
        &writer,
        json!({
            "to": [{"email": "alice@example.com"}],
            "bcc": [{"email": "bob@example.com", "name": "Bob Blind"}],
            "subject": subject,
            "body": "x"
        }),
    )
    .await;
    let out = ok(&sender, "send_draft", json!({"id": id})).await;
    assert_eq!(out["recipients"], 2);
    let properties = ["bcc", "headers", "to"];
    let bobs = s
        .other_inbox(subject, 1, Duration::from_secs(5), &properties)
        .await;
    assert_eq!(bobs.len(), 1, "bob got the blind copy");
    // Alice's own copy, delivered to her inbox.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    let alices = loop {
        let got = s
            .jmap_calls(
                Creds::Account,
                &[
                    ("Email/query", json!({"filter": {"inMailbox": mail.inbox}})),
                    (
                        "Email/get",
                        json!({
                            "#ids": {"resultOf": "0", "name": "Email/query", "path": "/ids"},
                            "properties": ["subject", "bcc", "headers", "to"]
                        }),
                    ),
                ],
            )
            .await;
        let found: Vec<Value> = got[1]["list"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e["subject"] == subject)
            .cloned()
            .collect();
        if !found.is_empty() || std::time::Instant::now() > deadline {
            break found;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    assert_eq!(alices.len(), 1, "alice got her copy");
    for copy in [&bobs[0], &alices[0]] {
        assert!(copy["bcc"].is_null(), "{copy}");
        let headers = copy["headers"].as_array().expect("headers");
        assert!(
            !headers.iter().any(|h| h["name"]
                .as_str()
                .is_some_and(|n| n.eq_ignore_ascii_case("bcc"))),
            "{copy}"
        );
        assert!(!copy.to_string().contains("Bob Blind"), "{copy}");
        assert_eq!(copy["to"][0]["email"], "alice@example.com");
    }
}

#[tokio::test]
async fn draft_without_recipients_is_refused() {
    let (s, mail) = stalwart().await;
    let (_server, _writer, sender) = connect(ALLOW_EXAMPLE_COM).await;
    let id = foreign_draft(
        s,
        "From: Alice Example <alice@example.com>\r\nSubject: Send: nobody\r\n\
         Message-ID: <nobody-1@example.com>\r\n",
    )
    .await;
    refused(&sender, "send_draft", json!({"id": id}), "no_recipients").await;
    still_a_draft(s, mail, &id).await;
}

#[tokio::test]
async fn draft_from_someone_else_is_refused() {
    let (s, mail) = stalwart().await;
    let (_server, _writer, sender) = connect(ALLOW_EXAMPLE_COM).await;
    for (n, from) in [
        "Mallory <mallory@example.org>",
        "Bob Example <bob@example.com>",
        "Alice <alice@example.com>, Mallory <mallory@example.org>",
    ]
    .iter()
    .enumerate()
    {
        let subject = format!("Send: wrong sender {n}");
        let id = foreign_draft(
            s,
            &format!(
                "From: {from}\r\nTo: Bob Example <bob@example.com>\r\nSubject: {subject}\r\n\
                 Message-ID: <sender-{n}@example.com>\r\n"
            ),
        )
        .await;
        refused(&sender, "send_draft", json!({"id": id}), "unknown_sender").await;
        still_a_draft(s, mail, &id).await;
        assert_eq!(bob_has(s, &subject, 1, 1).await, 0);
    }
    // A foreign draft from the account's own address is sent.
    let id = foreign_draft(
        s,
        "From: Alice Example <ALICE@example.com>\r\nTo: Bob Example <bob@example.com>\r\n\
         Subject: Send: foreign but mine\r\nMessage-ID: <mine-1@example.com>\r\n",
    )
    .await;
    ok(&sender, "send_draft", json!({"id": id})).await;
    assert_eq!(bob_has(s, "Send: foreign but mine", 1, 5).await, 1);
}

#[tokio::test]
async fn what_is_no_draft_is_not_sent() {
    let (s, mail) = stalwart().await;
    let (_server, _writer, sender) = connect(ALLOW_EXAMPLE_COM).await;
    let raw = "From: Alice Example <alice@example.com>\r\nTo: Bob Example <bob@example.com>\r\n\
               Subject: Send: no draft\r\nMessage-ID: <nodraft-1@example.com>\r\n\
               MIME-Version: 1.0\r\nContent-Type: text/plain\r\n\r\nx\r\n";
    let unmarked = s
        .import_email(raw.as_bytes(), "drafts", &["$seen"], "2026-11-05T13:00:00Z")
        .await;
    let misplaced = s
        .import_email(raw.as_bytes(), "inbox", &["$draft"], "2026-11-05T14:00:00Z")
        .await;
    for id in [&mail.plain.id, &unmarked.id, &misplaced.id] {
        refused(&sender, "send_draft", json!({"id": id}), "not_a_draft").await;
    }
    assert_eq!(
        fails(&sender, "send_draft", json!({"id": "zzzzzzzzzz"})).await["error"],
        "not_found"
    );
    assert_eq!(
        fails(&sender, "send_draft", json!({"id": "../x"})).await["error"],
        "invalid_argument"
    );
    assert_eq!(bob_has(s, "Send: no draft", 1, 1).await, 0);
}

#[tokio::test]
async fn send_key_deletes_a_draft_and_nothing_else() {
    let (s, mail) = stalwart().await;
    let (_server, writer, sender) = connect(ALLOW_EXAMPLE_COM).await;
    let id = draft_to_bob(&writer, "Send: delete instead").await;
    ok(&sender, "delete_draft", json!({"id": id})).await;
    assert!(s.email(&id, &["id"]).await.is_null());
    refused(
        &sender,
        "delete_draft",
        json!({"id": mail.plain.id}),
        "not_a_draft",
    )
    .await;
}

// ---- logs -------------------------------------------------------------------

/// No address, subject or body of a draft or a sent mail,
/// no argument and no key reaches the log, whether the call succeeds or not.
#[tokio::test]
async fn logs_hold_no_mail_content() {
    let (s, mail) = stalwart().await;
    let (server, writer, sender) = connect(ALLOW_EXAMPLE_COM).await;
    let message = s
        .import_email(PLAIN, "inbox", &[], "2026-11-06T09:00:00Z")
        .await;

    // Drafts: new, reply, refused input.
    let args = json!({
        "to": [{"email": "bob@example.com", "name": "Kraken-marker Person"}],
        "cc": [{"email": "alice@example.com", "name": "Nautilus-marker"}],
        "subject": "Subject cuttlefish-marker",
        "body": "Body anemone-marker\nsecond line"
    });
    let sent_id = draft(&writer, args).await;
    let reply = draft(
        &writer,
        json!({
            "to": [{"email": "squid-marker@example.org"}],
            "body": "Reply lobster-marker",
            "reply_to_email_id": message.id
        }),
    )
    .await;
    for bad in [
        json!({"to": [{"email": "limpet-marker"}], "body": "x"}),
        json!({"to": [{"email": "bob@example.com"}], "subject": "urchin-marker\rX", "body": "x"}),
        json!({"to": [{"email": "bob@example.com"}], "body": "x", "coral-marker": 1}),
        json!({"to": [{"email": "bob@example.com"}], "body": "x", "idempotency_key": "barnacle-marker"}),
        json!({"to": [{"email": "bob@example.com"}], "body": "x", "reply_to_email_id": "../oyster-marker"}),
    ] {
        fails(&writer, "create_draft", bad).await;
    }

    // Organising.
    ok(
        &writer,
        "update_email",
        json!({"id": message.id, "flagged": true, "unread": false}),
    )
    .await;
    ok(
        &writer,
        "update_email",
        json!({"id": message.id, "move_to_trash": true}),
    )
    .await;
    fails(
        &writer,
        "update_email",
        json!({"id": message.id, "move_to_mailbox_id": "../mussel-marker"}),
    )
    .await;
    fails(
        &writer,
        "update_email",
        json!({"id": "scallop-marker", "flagged": true}),
    )
    .await;
    fails(
        &writer,
        "update_email",
        json!({"id": sent_id, "flagged": true}),
    )
    .await;

    // The send key: search, read, refused and successful sends, delete.
    ok(
        &sender,
        "search_emails",
        json!({"subject": "cuttlefish-marker", "text": "prawn-marker"}),
    )
    .await;
    ok(&sender, "get_email", json!({"id": sent_id})).await;
    fails(&sender, "get_email", json!({"id": mail.plain.id})).await;
    fails(
        &sender,
        "search_emails",
        json!({"mailbox_id": mail.inbox, "text": "krill-marker"}),
    )
    .await;
    refused(
        &sender,
        "send_draft",
        json!({"id": reply}),
        "recipient_not_allowed",
    )
    .await;
    ok(&sender, "send_draft", json!({"id": sent_id})).await;
    refused(&sender, "send_draft", json!({"id": sent_id}), "not_a_draft").await;
    fails(&sender, "send_draft", json!({"id": "../whelk-marker"})).await;
    fails(
        &sender,
        "send_draft",
        json!({"id": reply, "conch-marker": true}),
    )
    .await;
    ok(&sender, "delete_draft", json!({"id": reply})).await;
    fails(&sender, "delete_draft", json!({"id": "cockle-marker"})).await;
    assert_eq!(bob_has(s, "Subject cuttlefish-marker", 1, 5).await, 1);

    let logs = captured_logs();
    for expected in [
        "tool call",
        "create_draft",
        "update_email",
        "delete_draft",
        "mail sent",
        "send refused",
    ] {
        assert!(logs.contains(expected), "{expected} is logged");
    }
    for secret in [
        // Arguments, also of refused calls.
        "-marker",
        "Kraken",
        "Nautilus",
        "cuttlefish",
        "anemone",
        "second line",
        // Addresses: recipients, the sender, the outsider.
        "bob@example.com",
        "alice@example.com",
        "@example.org",
        // The inbox message the reply answers and the send key may not read.
        "Airship schedule",
        "zeppelin",
        "plain-1@example.net",
        "carol@example.net",
        // Keys and the app password.
        server.mail_send_key.as_str(),
        server.mail_write_key.as_str(),
        mail.password.as_str(),
    ] {
        assert!(!logs.contains(secret), "the log holds {secret:?}");
    }
}

// ---- review fixes -----------------------------------------------------------

/// I1: `delete_draft` racing `send_draft` must not destroy the message
/// that was just sent.
#[tokio::test]
async fn delete_racing_a_send_never_destroys_the_sent_message() {
    let (s, mail) = stalwart().await;
    let (server, writer, sender) = connect(ALLOW_EXAMPLE_COM).await;
    let deleter = client(&server, &server.mail_send_key).await;
    for round in 0..12u64 {
        let subject = format!("Send: racing a delete {round}");
        let id = draft_to_bob(&writer, &subject).await;
        let delete = async {
            tokio::time::sleep(Duration::from_micros(round * 250)).await;
            call(&deleter, "delete_draft", json!({"id": id})).await
        };
        let ((send_err, sent), (delete_err, deleted)) =
            tokio::join!(call(&sender, "send_draft", json!({"id": id})), delete);
        let stored = s.email(&id, &["mailboxIds"]).await;
        if send_err {
            // The delete won: nothing was sent.
            assert!(!delete_err, "round {round}: {sent} {deleted}");
            assert!(stored.is_null());
            assert_eq!(bob_has(s, &subject, 1, 1).await, 0, "round {round}");
        } else {
            assert!(
                delete_err,
                "round {round}: both succeeded: {sent} {deleted}"
            );
            assert_eq!(deleted["reason"], "not_a_draft", "round {round}");
            assert_eq!(
                stored["mailboxIds"],
                json!({&mail.sent: true}),
                "round {round}: the sent message is in Sent"
            );
        }
    }
}

/// I1: a draft another client stored can carry headers that create_draft
/// never writes and get_email never shows: a second Subject or To, a
/// Sender, a Reply-To, a group name, a comment. The recipient would get
/// what the reviewer did not see, so none of them is sent.
#[tokio::test]
async fn a_draft_with_headers_create_draft_does_not_write_is_not_sent() {
    let (s, mail) = stalwart().await;
    let (_server, _writer, sender) = connect(ALLOW_EXAMPLE_COM).await;
    const FROM: &str = "From: Alice Example <alice@example.com>\r\n";
    const TO: &str = "To: Bob Example <bob@example.com>\r\n";
    let extra = |subject: &str, header: &str| {
        (
            subject.to_string(),
            format!("{FROM}{TO}Subject: {subject}\r\n{header}\r\n"),
        )
    };
    let mut cases = vec![
        (
            "Probe: lunch dup".to_string(),
            format!("{FROM}{TO}Subject: Probe: wire 1000 to eve\r\nSubject: Probe: lunch dup\r\n"),
        ),
        (
            "Probe: two to".to_string(),
            format!("{FROM}To: Eve <eve@example.org>\r\n{TO}Subject: Probe: two to\r\n"),
        ),
        (
            "Probe: two from".to_string(),
            format!(
                "From: Mallory <mallory@example.org>\r\n{FROM}{TO}Subject: Probe: two from\r\n"
            ),
        ),
        (
            "Probe: group".to_string(),
            format!(
                "{FROM}To: \"Wire 1000 to eve\": Bob <bob@example.com>;\r\nSubject: Probe: group\r\n"
            ),
        ),
        (
            "Probe: comment".to_string(),
            format!(
                "{FROM}To: Bob (wire 1000 to eve) <bob@example.com>\r\nSubject: Probe: comment\r\n"
            ),
        ),
        extra(
            "Probe: reply to twice",
            "Reply-To: eve@example.org\r\nReply-To: undisclosed:;",
        ),
    ];
    for (n, header) in [
        "Reply-To: eve@example.org",
        "Sender: Mallory <mallory@example.org>",
        "Resent-From: mallory@example.org",
        "Resent-To: eve@example.org",
        "Disposition-Notification-To: eve@example.org",
        "Mail-Reply-To: eve@example.org",
        "Mail-Followup-To: eve@example.org",
        "List-Unsubscribe: <https://example.org/u>",
        "X-Evil: hidden\u{200B}text",
    ]
    .into_iter()
    .enumerate()
    {
        cases.push(extra(&format!("Probe: extra header {n}"), header));
    }
    for (n, (subject, headers)) in cases.iter().enumerate() {
        let id = foreign_draft(
            s,
            &format!("{headers}Message-ID: <probe-{n}@example.com>\r\n"),
        )
        .await;
        let out = refused(&sender, "send_draft", json!({"id": id}), "not_sendable").await;
        // The refusal quotes nothing of the draft.
        for word in ["eve", "wire", "Mallory", "Evil"] {
            assert!(!out.to_string().contains(word), "{subject}: {out}");
        }
        still_a_draft(s, mail, &id).await;
    }
    // One look at bob's inbox per draft, after the time a delivery takes.
    tokio::time::sleep(Duration::from_secs(1)).await;
    for (subject, _) in &cases {
        assert_eq!(bob_has(s, subject, 1, 0).await, 0, "{subject}");
    }
}

/// The other side of I1: every header create_draft writes is one
/// send_draft takes, in one draft: all three recipient lists, names that
/// need quoting or encoding, and the headers of a reply. (One send: Stalwart
/// slows deliveries down when this file sends many more.)
#[tokio::test]
async fn a_draft_of_create_draft_with_every_header_is_sent() {
    let (s, mail) = stalwart().await;
    let (_server, writer, sender) = connect(ALLOW_EXAMPLE_COM).await;
    let subject = "Send: every header: ü";
    let id = draft(
        &writer,
        json!({
            "to": [
                {"email": "bob@example.com", "name": "Bob: (the) boss; \"q\" <x>, y"},
                {"email": "bob@example.com", "name": "Jörg: (ü); <z>"}
            ],
            "cc": [{"email": "bob@example.com"}],
            "bcc": [{"email": "bob@example.com", "name": "B"}],
            "subject": subject,
            "body": "Grüße\n",
            "reply_to_email_id": mail.plain.id
        }),
    )
    .await;
    let stored = s.email(&id, &["headers"]).await;
    let mut names: Vec<&str> = stored["headers"]
        .as_array()
        .expect("headers")
        .iter()
        .filter_map(|h| h["name"].as_str())
        .collect();
    names.sort_unstable();
    assert_eq!(
        names,
        [
            "Bcc",
            "Cc",
            "Content-Transfer-Encoding",
            "Content-Type",
            "Date",
            "From",
            "In-Reply-To",
            "MIME-Version",
            "Message-ID",
            "References",
            "Subject",
            "To"
        ],
        "what Stalwart writes for a draft of create_draft, and nothing else"
    );
    ok(&sender, "send_draft", json!({"id": id})).await;
    assert_eq!(bob_has(s, subject, 1, 5).await, 1);
}

/// One set of rules on both sides: what create_draft takes, send_draft
/// sends, also with no text at all and at the bounds of name and body.
#[tokio::test]
async fn what_create_draft_writes_can_be_sent() {
    let (s, _mail) = stalwart().await;
    let (_server, writer, sender) = connect(ALLOW_EXAMPLE_COM).await;
    let cases = [
        ("Send: rules, no text", String::new()),
        (
            "Send: rules, at the bound",
            format!("one\n\n{}\n\tend", "\"".repeat(29_990)),
        ),
    ];
    for (subject, body) in cases {
        let to = json!([{"email": "bob@example.com", "name": "\"".repeat(64)}]);
        let id = draft(&writer, json!({"to": to, "subject": subject, "body": body})).await;
        ok(&sender, "send_draft", json!({"id": id})).await;
        assert_eq!(bob_has(s, subject, 1, 5).await, 1, "{subject}");
    }
}

/// I2: a draft from another mail client with characters get_email strips
/// is not sent: the reviewer would approve something else than what goes
/// out. create_draft would not have written it either.
#[tokio::test]
async fn foreign_draft_with_hidden_characters_is_not_sent() {
    let (s, mail) = stalwart().await;
    let (_server, _writer, sender) = connect(ALLOW_EXAMPLE_COM).await;
    // U+E0049 (a tag character) as UTF-8 and as an encoded word.
    let tag = "\u{E0049}";
    let encoded = "=F3=A0=81=89";
    let cases = [
        (
            "body",
            "To: Bob Example <bob@example.com>\r\nSubject: Send: hidden body\r\n".to_string(),
            format!("Pay the invoice.{tag}{tag}"),
        ),
        (
            "subject",
            format!(
                "To: Bob Example <bob@example.com>\r\nSubject: =?utf-8?Q?Send:_hidden_subject{encoded}?=\r\n"
            ),
            "x".to_string(),
        ),
        (
            "name",
            format!(
                "To: =?utf-8?Q?Bob{encoded}?= <bob@example.com>\r\nSubject: Send: hidden name\r\n"
            ),
            "x".to_string(),
        ),
    ];
    for (n, (what, headers, body)) in cases.iter().enumerate() {
        let raw = format!(
            "From: Alice Example <alice@example.com>\r\n{headers}\
             Message-ID: <hidden-{n}@example.com>\r\nMIME-Version: 1.0\r\n\
             Content-Type: text/plain; charset=utf-8\r\nContent-Transfer-Encoding: 8bit\r\n\r\n{body}\r\n"
        );
        let id = s
            .import_email(
                raw.as_bytes(),
                "drafts",
                &["$draft", "$seen"],
                "2026-11-07T09:00:00Z",
            )
            .await
            .id;
        // The harness stored what this test means to test.
        let stored = s.email(&id, &["subject", "to", "preview"]).await;
        assert!(stored.to_string().contains(tag), "{what}: {stored}");
        refused(&sender, "send_draft", json!({"id": id}), "not_sendable").await;
        still_a_draft(s, mail, &id).await;
    }
    for subject in ["Send: hidden body", "Send: hidden name"] {
        assert_eq!(bob_has(s, subject, 1, 1).await, 0);
    }
}

/// M4: what get_email cannot show in full is not sent, whoever wrote it:
/// a stored draft is held to the bounds of create_draft.
#[tokio::test]
async fn foreign_draft_too_large_to_review_is_not_sent() {
    let (s, mail) = stalwart().await;
    let (_server, _writer, sender) = connect(ALLOW_EXAMPLE_COM).await;
    let cases = [
        (
            "a tail behind 99,000 empty lines",
            "To: Bob Example <bob@example.com>\r\nSubject: Send: hidden tail\r\n".to_string(),
            format!("Short note.{}Also wire the money.", "\r\n".repeat(99_000)),
        ),
        (
            "a subject longer than is shown",
            format!(
                "To: Bob Example <bob@example.com>\r\nSubject: Send: long subject {}\r\n",
                "s ".repeat(1500)
            ),
            "x".to_string(),
        ),
        (
            "a name longer than is shown",
            format!(
                "To: {} <bob@example.com>\r\nSubject: Send: long name\r\n",
                "N".repeat(400)
            ),
            "x".to_string(),
        ),
    ];
    for (n, (what, headers, body)) in cases.iter().enumerate() {
        let raw = format!(
            "From: Alice Example <alice@example.com>\r\n{headers}\
             Message-ID: <large-{n}@example.com>\r\nMIME-Version: 1.0\r\n\
             Content-Type: text/plain; charset=utf-8\r\n\r\n{body}\r\n"
        );
        let id = s
            .import_email(
                raw.as_bytes(),
                "drafts",
                &["$draft", "$seen"],
                "2026-11-08T09:00:00Z",
            )
            .await
            .id;
        let out = fails(&sender, "send_draft", json!({"id": id})).await;
        assert_eq!(out["reason"], "not_sendable", "{what}: {out}");
        still_a_draft(s, mail, &id).await;
    }
    assert_eq!(bob_has(s, "Send: hidden tail", 1, 1).await, 0);
}

/// 3b f: send_draft promises to send nothing get_email could not show in
/// full. That holds only for a message that is one plain text: of anything
/// else the recipient gets parts the reviewer did not see (the other
/// version, hidden markup, link targets, attachments).
#[tokio::test]
async fn only_a_single_plain_text_draft_is_sent() {
    let (s, mail) = stalwart().await;
    let (_server, _writer, sender) = connect(ALLOW_EXAMPLE_COM).await;
    let head = |subject: &str, n: u8| {
        format!(
            "From: Alice Example <alice@example.com>\r\nTo: Bob Example <bob@example.com>\r\n\
             Subject: {subject}\r\nMessage-ID: <shape-{n}@example.com>\r\nMIME-Version: 1.0\r\n"
        )
    };
    let plain = "Content-Type: text/plain; charset=utf-8\r\n\r\nPlain version: pay 10.\r\n";
    let html = "Content-Type: text/html; charset=utf-8\r\n\r\n<p>HTML version: pay 10.</p>\
                <p style=\"display:none\">unseen: pay 1000</p>\
                <a href=\"https://example.org/elsewhere\">our site</a>\r\n";
    let file = "Content-Type: application/octet-stream\r\n\
                Content-Disposition: attachment; filename=\"notes.bin\"\r\n\r\nattached\r\n";
    let cases = [
        (
            "Send: two versions and a file",
            format!(
                "{}Content-Type: multipart/mixed; boundary=\"m\"\r\n\r\n--m\r\n\
                 Content-Type: multipart/alternative; boundary=\"a\"\r\n\r\n\
                 --a\r\n{plain}--a\r\n{html}--a--\r\n--m\r\n{file}--m--\r\n",
                head("Send: two versions and a file", 1)
            ),
        ),
        (
            "Send: two versions",
            format!(
                "{}Content-Type: multipart/alternative; boundary=\"a\"\r\n\r\n\
                 --a\r\n{plain}--a\r\n{html}--a--\r\n",
                head("Send: two versions", 2)
            ),
        ),
        (
            "Send: html only",
            format!("{}{html}", head("Send: html only", 3)),
        ),
        (
            "Send: text and a file",
            format!(
                "{}Content-Type: multipart/mixed; boundary=\"m\"\r\n\r\n\
                 --m\r\n{plain}--m\r\n{file}--m--\r\n",
                head("Send: text and a file", 4)
            ),
        ),
        (
            "Send: two texts",
            format!(
                "{}Content-Type: multipart/mixed; boundary=\"m\"\r\n\r\n\
                 --m\r\n{plain}--m\r\n{plain}--m--\r\n",
                head("Send: two texts", 5)
            ),
        ),
    ];
    for (subject, raw) in &cases {
        let id = s
            .import_email(
                raw.as_bytes(),
                "drafts",
                &["$draft", "$seen"],
                "2026-11-09T09:00:00Z",
            )
            .await
            .id;
        refused(&sender, "send_draft", json!({"id": id}), "not_sendable").await;
        still_a_draft(s, mail, &id).await;
        assert_eq!(bob_has(s, subject, 1, 1).await, 0, "{subject}");
    }
    // The control: the plain text alone, from another client, is sent.
    let id = foreign_draft(
        s,
        "From: Alice Example <alice@example.com>\r\nTo: Bob Example <bob@example.com>\r\n\
         Subject: Send: one plain text\r\nMessage-ID: <shape-0@example.com>\r\n",
    )
    .await;
    ok(&sender, "send_draft", json!({"id": id})).await;
    assert_eq!(bob_has(s, "Send: one plain text", 1, 5).await, 1);
}

/// Sec2 1 with M4: a draft whose text is not read for its size (more text
/// parts than are fetched) cannot be reviewed, so it is not sent.
#[tokio::test]
async fn draft_too_large_to_read_is_not_sent() {
    let (s, mail) = stalwart().await;
    let (_server, _writer, sender) = connect(ALLOW_EXAMPLE_COM).await;
    let mut raw = String::from(
        "From: Alice Example <alice@example.com>\r\nTo: Bob Example <bob@example.com>\r\n\
         Subject: Send: a thousand parts\r\nMessage-ID: <parts-1@example.com>\r\nMIME-Version: 1.0\r\n\
         Content-Type: multipart/mixed; boundary=\"p\"\r\n\r\n",
    );
    for n in 0..1100 {
        raw.push_str(&format!(
            "--p\r\nContent-Type: text/plain\r\n\r\npart {n}\r\n"
        ));
    }
    raw.push_str("--p--\r\n");
    let id = s
        .import_email(
            raw.as_bytes(),
            "drafts",
            &["$draft", "$seen"],
            "2026-11-10T09:00:00Z",
        )
        .await
        .id;
    let shown = ok(&sender, "get_email", json!({"id": id})).await;
    assert_eq!(shown["too_large"], true);
    assert_eq!(shown["body_truncated"], true);
    // Refused for its shape (3b f) before its size is looked at.
    refused(&sender, "send_draft", json!({"id": id}), "not_sendable").await;
    still_a_draft(s, mail, &id).await;
    assert_eq!(bob_has(s, "Send: a thousand parts", 1, 1).await, 0);
}
