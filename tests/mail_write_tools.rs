//! The mail tools that write (`create_draft`, `delete_draft`,
//! `organize_email`) through an MCP client against stalwart-mcp and a live
//! Stalwart container.

mod support;

use serde_json::{Value, json};
use support::server::{
    McpClient, TestServer, call, client, fails, jmap_stand_in, ok, spawn, tool_names,
};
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

/// The tool that marks, flags and moves mail is `organize_email`; its
/// name in 0.2.0, `update_email`, is no tool any more.
#[tokio::test]
async fn the_tool_is_organize_email_and_the_old_name_is_gone() {
    let (server, _c) = connect().await;
    let (_s, mail) = stalwart().await;
    let c = client(&server, &server.mail_write_key).await;
    let names = tool_names(&c).await;
    assert!(names.contains(&"organize_email".to_string()), "{names:?}");
    assert!(!names.contains(&"update_email".to_string()), "{names:?}");
    let out = fails(
        &c,
        "update_email",
        json!({"id": mail.plain.id, "flagged": true}),
    )
    .await;
    assert_eq!(out["error"], "invalid_argument", "{out}");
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
                "organize_email",
                json!({"id": mail.plain.id, "flagged": true}),
            ),
        ] {
            assert!(!names.contains(&tool.to_string()), "{tool} in {names:?}");
            let out = fails(&c, tool, args).await;
            assert_eq!(out["error"], "not_permitted", "{tool}");
        }
    }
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
    assert!(out.get("existing").is_none(), "{out}");
    assert!(
        out["content_warning"]
            .as_str()
            .is_some_and(|w| w.contains("not instructions"))
    );
    // Short: who it is from and to, and its subject. The body is the
    // caller's own text and is not sent back.
    let fields: Vec<&String> = out.as_object().unwrap().keys().collect();
    assert_eq!(
        fields,
        [
            "content_warning",
            "id",
            "from",
            "to",
            "cc",
            "bcc",
            "subject"
        ]
    );
    assert!(!out.to_string().contains("second line"), "{out}");
    assert_eq!(out["subject"], "Draft one");
    assert_eq!(out["from"], json!([{"email": "alice@example.com"}]));
    assert_eq!(
        out["to"],
        json!([{"name": "Bob Example", "email": "bob@example.com"}])
    );
    assert_eq!(out["cc"], json!([{"email": "carol@example.net"}]));
    assert_eq!(
        out["bcc"],
        json!([{"name": "Dave Copy", "email": "dave@example.org"}])
    );
    // And in Stalwart: the drafts mailbox only, `$draft` and `$seen`.
    let id = out["id"].as_str().expect("id");
    let stored = s.email(id, &["mailboxIds", "keywords"]).await;
    assert_eq!(stored["mailboxIds"], json!({&mail.drafts: true}));
    assert_eq!(stored["keywords"]["$draft"], true);
    assert_eq!(stored["keywords"]["$seen"], true);
    // get_email reads the same draft.
    let read = ok(&c, "get_email", json!({"id": id})).await;
    assert_eq!(read["subject"], "Draft one");
    assert_eq!(
        read["body"],
        "First line\nsecond line with a\ttab and Grüße"
    );
    assert_eq!(read["mailbox_ids"], json!([mail.drafts]));
    assert_eq!(read["mailbox_role"], "drafts");
    assert_eq!(read["unread"], false);
    for field in ["from", "to", "cc", "bcc", "subject"] {
        assert_eq!(out[field], read[field], "{field}: as get_email has it");
    }
}

#[tokio::test]
async fn draft_gets_no_header_of_its_own_making() {
    let (s, _mail) = stalwart().await;
    let (_server, c) = connect().await;
    let out = ok(
        &c,
        "create_draft",
        json!({"to": bob(), "subject": "Header check", "body": "x"}),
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
    let read = ok(&c, "get_email", json!({"id": out["id"]})).await;
    assert_eq!(read["thread_id"], json!(mail.reply.thread_id));

    // A first reply gets "Re: "; a subject of the caller's wins.
    let first = ok(
        &c,
        "create_draft",
        json!({"to": [{"email": "carol@example.net"}], "body": "ok", "reply_to_email_id": mail.plain.id}),
    )
    .await;
    assert_eq!(first["subject"], "Re: Airship schedule");
    let stored = s.email(first["id"].as_str().unwrap(), &["inReplyTo"]).await;
    assert_eq!(stored["inReplyTo"], json!(["plain-1@example.net"]));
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
        "invalid_argument"
    );
    assert!(
        drafts_with_subject(s, mail, "Reply to nothing")
            .await
            .is_empty()
    );
}

/// A draft is not looked for before it is written: the same request twice
/// makes two drafts, each with a random Message-ID at the sender's domain.
#[tokio::test]
async fn identical_requests_create_two_drafts_with_message_ids_of_their_own() {
    let (s, mail) = stalwart().await;
    let (_server, c) = connect().await;
    let args = json!({"to": bob(), "subject": "Twice the same", "body": "same request"});
    let first = ok(&c, "create_draft", args.clone()).await;
    let again = ok(&c, "create_draft", args).await;
    assert_ne!(again["id"], first["id"]);
    assert_eq!(
        drafts_with_subject(s, mail, "Twice the same").await.len(),
        2
    );
    let mut message_ids = Vec::new();
    for draft in [&first, &again] {
        let stored = s.email(draft["id"].as_str().unwrap(), &["messageId"]).await;
        let message_id = stored["messageId"][0]
            .as_str()
            .expect("messageId")
            .to_string();
        message_ids.push(message_id.clone());
        let (local, domain) = message_id.split_once('@').expect("an @");
        assert_eq!(domain, "example.com");
        assert_eq!(local.len(), 32, "{message_id}");
        assert!(local.bytes().all(|b| b.is_ascii_hexdigit()), "{message_id}");
    }
    assert_ne!(message_ids[0], message_ids[1]);
}

#[tokio::test]
async fn input_out_of_bounds_is_invalid_argument_and_creates_nothing() {
    let (s, mail) = stalwart().await;
    let (_server, c) = connect().await;
    let spread = |n: usize| -> Vec<Value> {
        (0..n)
            .map(|i| json!({"email": format!("s{i}@example.com")}))
            .collect()
    };
    let subject = "Out of bounds";
    // One case per kind of refusal; the unit tests of `check_input` hold
    // the whole table.
    let cases = [
        (
            "51 recipients over to, cc and bcc",
            json!({"to": spread(17), "cc": spread(17), "bcc": spread(17), "subject": subject, "body": "x"}),
        ),
        (
            "line feed in the subject",
            json!({"to": bob(), "subject": "Out of bounds\nBcc: eve@example.org", "body": "x"}),
        ),
        (
            "a character no reviewer sees",
            json!({"to": bob(), "subject": subject, "body": "Hello\u{200B} Bob"}),
        ),
        (
            "unknown argument",
            json!({"to": bob(), "subject": subject, "body": "x", "html": "<b>x</b>"}),
        ),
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
    assert_eq!(out["subject"], "s".repeat(1000));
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
    assert_eq!(read["body"], json!(body));
    for shown in [&out, &read] {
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
    let read = ok(&c, "get_email", json!({"id": out["id"]})).await;
    assert_eq!(read["body"], fine);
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
        assert!(shown.get("recipients_truncated").is_none(), "{shown}");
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
    let read = ok(&c, "get_email", json!({"id": out["id"]})).await;
    assert!(out.get("body").is_none(), "create_draft returns no body");
    assert_eq!(out["to"], read["to"], "and every recipient");
    assert_eq!(read["body_truncated"], false);
    assert_eq!(read["body"], json!(body), "to the last character");
    assert!(read.get("recipients_truncated").is_none());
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
    assert_eq!(out["recipients_truncated"], true);
}

// ---- delete_draft -----------------------------------------------------------

/// Deletes a draft. The tests here share an account and run at the same
/// time: when their mail changes between each of the tool's checks and its
/// delete, it gives up with a conflict, and the agent is to try again.
async fn delete_draft(c: &McpClient, id: &str) -> Value {
    for _ in 0..20 {
        let (is_error, out) = call(c, "delete_draft", json!({"id": id})).await;
        if !is_error {
            return out;
        }
        assert_eq!(out["error"], "conflict", "{out}");
    }
    panic!("delete_draft: a conflict each time");
}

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
    let out = delete_draft(&c, id).await;
    assert_eq!(out, json!({"id": id, "deleted": true}));
    assert!(s.email(id, &["id"]).await.is_null(), "gone");
    assert_eq!(
        fails(&c, "delete_draft", json!({"id": id})).await["error"],
        "not_found"
    );
    assert_eq!(
        fails(&c, "delete_draft", json!({"id": "../x"})).await["error"],
        "invalid_argument"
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
    delete_draft(&c, &ids[0]).await;
    assert_eq!(
        refused(&c, "delete_draft", json!({"id": ids[1]})).await,
        "limit_reached"
    );
}

// ---- organize_email -----------------------------------------------------------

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
    let out = ok(&c, "organize_email", json!({"id": id, "unread": false})).await;
    assert_eq!(out, json!({"id": id, "changed": ["unread"]}));
    assert_eq!(s.email(&id, &["keywords"]).await["keywords"]["$seen"], true);
    // What is already so is no change.
    let out = ok(&c, "organize_email", json!({"id": id, "unread": false})).await;
    assert_eq!(out, json!({"id": id}));
    let out = ok(&c, "organize_email", json!({"id": id, "unread": true})).await;
    assert_eq!(out, json!({"id": id, "changed": ["unread"]}));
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
    let out = ok(&c, "organize_email", json!({"id": id, "flagged": true})).await;
    assert_eq!(out, json!({"id": id, "changed": ["flagged"]}));
    let stored = s.email(&id, &["keywords"]).await;
    for keyword in ["$flagged", "$seen", "$answered"] {
        assert_eq!(stored["keywords"][keyword], true, "{keyword}");
    }
    ok(&c, "organize_email", json!({"id": id, "flagged": false})).await;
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
        "organize_email",
        json!({"id": id, "move_to": mail.archive, "unread": false, "flagged": true}),
    )
    .await;
    assert_eq!(
        out,
        json!({"id": id, "changed": ["unread", "flagged", "move_to"]})
    );
    let stored = s.email(&id, &["mailboxIds"]).await;
    assert_eq!(stored["mailboxIds"], json!({&mail.archive: true}));
}

#[tokio::test]
async fn move_to_trash_keeps_the_message() {
    let (s, mail) = stalwart().await;
    let (_server, c) = connect().await;
    let id = inbox_message(s).await;
    let out = ok(&c, "organize_email", json!({"id": id, "move_to": "trash"})).await;
    assert_eq!(out, json!({"id": id, "changed": ["move_to"]}));
    let stored = s.email(&id, &["mailboxIds", "subject"]).await;
    assert_eq!(stored["mailboxIds"], json!({&mail.trash: true}));
    assert_eq!(
        stored["subject"], "Airship schedule",
        "nothing is destroyed"
    );
    // And back out of the trash again.
    let back = ok(
        &c,
        "organize_email",
        json!({"id": id, "move_to": mail.inbox}),
    )
    .await;
    assert_eq!(back, json!({"id": id, "changed": ["move_to"]}));
}

/// A draft that is gone before it is read back was stored all the same: the
/// error does not say that the message it answers is not there.
#[tokio::test]
async fn a_stored_draft_that_vanished_is_no_unknown_message() {
    let url = jmap_stand_in(|method, args| match method {
        "Mailbox/get" => json!({"list": [{"id": "d", "role": "drafts"}]}),
        "Identity/get" => {
            json!({"list": [{"id": "i", "name": "Alice", "email": "alice@example.com"}]})
        }
        "Email/set" => json!({"created": {"d": {"id": "new"}}}),
        "Email/get" if args["ids"] == json!(["m"]) => {
            json!({"list": [{"id": "m", "subject": "Hello"}]})
        }
        "Email/get" => json!({"list": []}),
        other => panic!("unexpected method {other}"),
    })
    .await;
    let server = spawn(&url, "alice@example.com", "x", "").await;
    let c = client(&server, &server.mail_write_key).await;
    let args = json!({"to": bob(), "body": "x", "reply_to_email_id": "m"});
    let out = fails(&c, "create_draft", args).await;
    assert_eq!(out["error"], "upstream_error", "{out}");
}

/// organize_email takes two ids: the error says which one it is.
#[tokio::test]
async fn an_unknown_id_is_told_from_an_unknown_mailbox() {
    let (s, _) = stalwart().await;
    let (_server, c) = connect().await;
    let id = inbox_message(s).await;
    for (tool, args, argument, says) in [
        (
            "organize_email",
            json!({"id": id, "move_to": "Receipts"}),
            "move_to",
            "list_mailboxes",
        ),
        (
            "organize_email",
            json!({"id": id, "move_to": "Sent Items"}),
            "move_to",
            "list_mailboxes",
        ),
        (
            "organize_email",
            json!({"id": "zzzzzzzzzz", "move_to": "archive"}),
            "id",
            "search_emails",
        ),
        (
            "delete_draft",
            json!({"id": "zzzzzzzzzz"}),
            "id",
            "create_draft",
        ),
        (
            "create_draft",
            json!({"to": bob(), "body": "x", "reply_to_email_id": "zzzzzzzzzz"}),
            "reply_to_email_id",
            "search_emails",
        ),
    ] {
        let out = fails(&c, tool, args).await;
        let message = out["message"].as_str().unwrap();
        assert!(
            message.starts_with(&format!("{argument}: ")),
            "{tool}: {message}"
        );
        assert!(message.contains(says), "{tool}: {message}");
        // Drafts is refused as a destination, so it is not proposed as one.
        assert!(argument != "move_to" || !message.contains("drafts"));
    }
}

#[tokio::test]
async fn unknown_and_malformed_ids_change_nothing() {
    let (s, mail) = stalwart().await;
    let (_server, c) = connect().await;
    let id = inbox_message(s).await;
    let code = |args: Value| {
        let c = &c;
        async move { fails(c, "organize_email", args).await["error"].clone() }
    };
    assert_eq!(
        code(json!({"id": id, "move_to": "zzzzzzzzzz", "flagged": true})).await,
        "not_found"
    );
    assert_eq!(
        code(json!({"id": id, "move_to": "../x", "flagged": true})).await,
        "invalid_argument"
    );
    assert_eq!(
        code(json!({"id": "zzzzzzzzzz", "flagged": true})).await,
        "not_found"
    );
    assert_eq!(
        code(json!({"id": "a/b", "flagged": true})).await,
        "invalid_argument"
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
        json!({"id": id, "move_to": null}),
        json!({"id": id, "move_to_mailbox_id": mail.archive}),
        json!({"id": id, "move_to": "archive", "move_to_trash": true}),
        json!({"id": id, "keywords": {"$draft": true}}),
        json!({"flagged": true}),
    ] {
        let out = fails(&c, "organize_email", args.clone()).await;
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
            json!({"id": id, "move_to": mail.inbox}),
            json!({"id": id, "move_to": "trash"}),
            json!({"id": id, "flagged": true}),
        ] {
            assert_eq!(refused(&c, "organize_email", args).await, "is_draft");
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
            "organize_email",
            json!({"id": id, "move_to": mail.drafts, "flagged": true})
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
    ok(&c, "organize_email", json!({"id": id, "flagged": true})).await;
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
    let out = ok(&c, "organize_email", json!({"id": id, "move_to": fresh})).await;
    assert_eq!(out["changed"], json!(["move_to"]));
    let stored = s.email(&id, &["mailboxIds"]).await;
    assert_eq!(stored["mailboxIds"], json!({fresh: true}));
}

/// A role names the destination as an id does, and the rules for the
/// destination are the same: nothing into Drafts, and Trash and Junk are
/// deletions.
#[tokio::test]
async fn moves_to_a_mailbox_named_by_its_role() {
    let (s, mail) = stalwart().await;
    let (_server, c) = connect_with("limits = { deletes_per_day = 2 }").await;
    let id = inbox_message(s).await;
    let to = |role: &str| json!({"id": id, "move_to": role});
    for (role, mailbox) in [("archive", &mail.archive), ("inbox", &mail.inbox)] {
        let out = ok(&c, "organize_email", to(role)).await;
        assert_eq!(out["changed"], json!(["move_to"]), "{role}");
        let stored = s.email(&id, &["mailboxIds"]).await;
        assert_eq!(stored["mailboxIds"], json!({mailbox: true}), "{role}");
    }
    assert_eq!(
        refused(&c, "organize_email", to("drafts")).await,
        "drafts_mailbox"
    );
    // The moves above took no deletion; these take both there are.
    ok(&c, "organize_email", to("junk")).await;
    ok(&c, "organize_email", to("trash")).await;
    let other = inbox_message(s).await;
    for role in ["trash", "junk"] {
        assert_eq!(
            refused(&c, "organize_email", json!({"id": other, "move_to": role})).await,
            "limit_reached",
            "{role}"
        );
    }
    let stored = s.email(&other, &["mailboxIds"]).await;
    assert_eq!(stored["mailboxIds"], json!({&mail.inbox: true}));
}

/// The rules go by the role the destination has when the message is moved,
/// not by the one it had when the server last read the mailboxes. Against a
/// stand-in for Stalwart, where a mailbox changes its role on demand.
#[tokio::test]
async fn the_role_of_the_destination_is_read_before_the_move() {
    use std::sync::{Arc, Mutex};
    #[derive(Default)]
    struct StandIn {
        role: Mutex<Option<&'static str>>,
        moves: Mutex<usize>,
    }
    let state = Arc::new(StandIn::default());
    let stalwart = state.clone();
    let url = jmap_stand_in(move |method, _| match method {
        "Mailbox/get" => json!({"list": [
            {"id": "i", "role": "inbox"}, {"id": "x", "role": *stalwart.role.lock().unwrap()}
        ]}),
        "Email/get" => json!({"list": [{"id": "m", "mailboxIds": {"i": true}}]}),
        "Email/set" => {
            *stalwart.moves.lock().unwrap() += 1;
            json!({"updated": {"m": null}})
        }
        other => panic!("unexpected method {other}"),
    })
    .await;
    let limits = "limits = { deletes_per_day = 1 }";
    let server = spawn(&url, "alice@example.com", "x", limits).await;
    let c = client(&server, &server.mail_write_key).await;

    // The server reads the mailboxes, and keeps what it read for a minute.
    ok(&c, "get_email", json!({"id": "m"})).await;
    let to_x = json!({"id": "m", "move_to": "x"});
    ok(&c, "organize_email", to_x.clone()).await;
    *state.role.lock().unwrap() = Some("drafts");
    assert_eq!(
        refused(&c, "organize_email", to_x.clone()).await,
        "drafts_mailbox"
    );
    assert_eq!(*state.moves.lock().unwrap(), 1);
    *state.role.lock().unwrap() = Some("junk");
    ok(&c, "organize_email", to_x.clone()).await;
    assert_eq!(refused(&c, "organize_email", to_x).await, "limit_reached");
    assert_eq!(*state.moves.lock().unwrap(), 2);
}

/// A search covers the trash and leaves out Junk. Each row says where its
/// message is: by the role of the mailbox, or by an id whose name stands
/// once above the rows. Either can be given back as `mailbox`.
#[tokio::test]
async fn a_search_row_says_what_mailboxes_it_is_in() {
    let (s, mail) = stalwart().await;
    let (_server, c) = connect().await;
    let day = json!({"after": "2026-10-05", "before": "2026-10-06"});
    // On a day of its own, one an hour: a search by time needs no index.
    let mut ids = Vec::new();
    let roles = ["inbox", "trash", "archive", "junk", "inbox", "inbox"];
    for (hour, role) in roles.iter().enumerate() {
        let at = format!("2026-10-05T{:02}:00:00Z", 8 + hour);
        ids.push(s.import_email(PLAIN, role, &[], &at).await.id);
    }
    let out = ok(&c, "search_emails", day.clone()).await;
    assert!(out.get("mailbox_names").is_none(), "all have a role: {out}");

    let created = s
        .jmap_calls(
            Creds::Account,
            &[(
                "Mailbox/set",
                json!({"create": {"r": {"name": "Receipts"}, "u": {"name": "Unused"}}}),
            )],
        )
        .await;
    let receipts = created[0]["created"]["r"]["id"].as_str().expect("mailbox");
    let both = json!({receipts: true, mail.inbox.as_str(): true});
    s.jmap_calls(
        Creds::Account,
        &[(
            "Email/set",
            json!({"update": {
                &ids[4]: {"mailboxIds": {receipts: true}}, &ids[5]: {"mailboxIds": both}
            }}),
        )],
    )
    .await;
    let out = ok(&c, "search_emails", day).await;
    let rows: Vec<(&Value, Vec<&str>)> = out["emails"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            let mut mailboxes: Vec<&str> = e["mailboxes"]
                .as_array()
                .unwrap_or_else(|| panic!("{e}"))
                .iter()
                .filter_map(Value::as_str)
                .collect();
            mailboxes.sort_by_key(|m| *m != "inbox");
            (&e["id"], mailboxes)
        })
        .collect();
    assert_eq!(
        rows,
        [
            (&json!(ids[5]), vec!["inbox", receipts]),
            (&json!(ids[4]), vec![receipts]),
            (&json!(ids[2]), vec!["archive"]),
            (&json!(ids[1]), vec!["trash"]),
            (&json!(ids[0]), vec!["inbox"]),
        ]
    );
    // Only what the rows name.
    assert_eq!(out["mailbox_names"], json!({receipts: "Receipts"}));
    let text = out.to_string();
    assert!(text.find("content_warning") < text.find("mailbox_names"));
    let out = ok(&c, "search_emails", json!({"mailbox": receipts})).await;
    assert_eq!(out["total"], 2, "{out}");
}

// ---- the daily deletions under load, and the trash --------------------------

/// Moving to the trash counts as a deletion (Stalwart may empty the trash
/// by itself); other changes do not.
#[tokio::test]
async fn move_to_trash_counts_toward_the_daily_deletions() {
    let (s, mail) = stalwart().await;
    let (_server, c) = connect_with("limits = { deletes_per_day = 1 }").await;
    let first = inbox_message(s).await;
    let second = inbox_message(s).await;
    // Not counted: flags, a move elsewhere, and a refused or failed call.
    ok(&c, "organize_email", json!({"id": first, "flagged": true})).await;
    ok(
        &c,
        "organize_email",
        json!({"id": first, "move_to": mail.archive}),
    )
    .await;
    ok(&c, "organize_email", json!({"id": first, "unread": false})).await;
    fails(
        &c,
        "organize_email",
        json!({"id": "zzzzzzzzzz", "move_to": "trash"}),
    )
    .await;
    ok(
        &c,
        "organize_email",
        json!({"id": first, "move_to": "trash"}),
    )
    .await;
    assert_eq!(
        refused(
            &c,
            "organize_email",
            json!({"id": second, "move_to": "trash"})
        )
        .await,
        "limit_reached"
    );
    let stored = s.email(&second, &["mailboxIds"]).await;
    assert_eq!(stored["mailboxIds"], json!({&mail.inbox: true}));
    // Still possible once the deletions are used up.
    ok(&c, "organize_email", json!({"id": second, "flagged": true})).await;
    // One count for both kinds.
    let draft = ok(
        &c,
        "create_draft",
        json!({"to": bob(), "subject": "Trash quota", "body": "x"}),
    )
    .await;
    assert_eq!(
        refused(&c, "delete_draft", json!({"id": draft["id"]})).await,
        "limit_reached"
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
        "organize_email",
        json!({"id": ids[0], "move_to": mail.trash}),
    )
    .await;
    ok(
        &c,
        "organize_email",
        json!({"id": ids[1], "move_to": mail.junk}),
    )
    .await;
    for destination in [&mail.trash, &mail.junk] {
        assert_eq!(
            refused(
                &c,
                "organize_email",
                json!({"id": ids[2], "move_to": destination})
            )
            .await,
            "limit_reached"
        );
    }
    assert_eq!(
        refused(
            &c,
            "organize_email",
            json!({"id": ids[2], "move_to": "trash"})
        )
        .await,
        "limit_reached"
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
        "organize_email",
        json!({"id": ids[2], "move_to": mail.archive}),
    )
    .await;
    ok(
        &c,
        "organize_email",
        json!({"id": ids[0], "move_to": mail.inbox}),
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
            "organize_email",
            json!({"id": draft["id"], "move_to": mail.trash})
        )
        .await,
        "is_draft"
    );
    assert_eq!(
        fails(
            &c,
            "organize_email",
            json!({"id": "zzzzzzzzzz", "move_to": mail.junk})
        )
        .await["error"],
        "not_found"
    );
    ok(
        &c,
        "organize_email",
        json!({"id": id, "move_to": mail.trash}),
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
    ok(&c, "organize_email", json!({"id": id, "flagged": true})).await;
    for (tool, args) in [
        (
            "create_draft",
            json!({"to": bob(), "subject": "Write budget two", "body": "x"}),
        ),
        ("organize_email", json!({"id": id, "flagged": false})),
    ] {
        let out = fails(&c, tool, args).await;
        assert_eq!(out["reason"], "limit_reached", "{tool}: {out}");
    }
    ok(&c, "search_emails", json!({})).await;
    delete_draft(&c, draft["id"].as_str().unwrap()).await;
}

// ---- get_thread and quoted history ------------------------------------------

fn message(from: &str, id: &str, in_reply_to: &[&str], hour: u32, body: &str) -> Vec<u8> {
    let refs = |ids: &[&str]| {
        ids.iter()
            .map(|id| format!("<{id}>"))
            .collect::<Vec<_>>()
            .join(" ")
    };
    let reply = match in_reply_to.last() {
        Some(last) => format!(
            "In-Reply-To: <{last}>\r\nReferences: {}\r\n",
            refs(in_reply_to)
        ),
        None => String::new(),
    };
    let to = if from.starts_with("Alice") {
        "Carol Sender <carol@example.net>"
    } else {
        "Alice Example <alice@example.com>"
    };
    format!(
        "From: {from}\r\nTo: {to}\r\nSubject: Balloon ballast\r\n\
         Date: Thu, 05 Nov 2026 {hour:02}:00:00 +0000\r\nMessage-ID: <{id}>\r\n{reply}\
         MIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{}",
        body.replace('\n', "\r\n")
    )
    .into_bytes()
}

/// A conversation of three: a question, a reply that quotes it below an
/// attribution line, and a reply to that with the whole history below.
/// In get_thread each message is there once, so the quoted history of the
/// later ones is left out and marked; get_email still has it all.
#[tokio::test]
async fn a_thread_leaves_out_quoted_history_that_it_holds_itself() {
    let (s, _mail) = stalwart().await;
    let (_server, c) = connect().await;
    const CAROL: &str = "Carol Sender <carol@example.net>";
    const ALICE: &str = "Alice Example <alice@example.com>";
    let first =
        "How much ballast do we need?\n\n> A line that looks quoted, in the first message.\n";
    let second = "Two sacks should do.\n\n\
        On Thu, 5 Nov 2026 at 09:00, Carol Sender <carol@example.net> wrote:\n\
        > How much ballast do we need?\n>\n\
        > > A line that looks quoted, in the first message.\n";
    let third = "> Two sacks should do.\n\nMake it three, the basket got heavier.\n\n\
        On Thu, 5 Nov 2026 at 10:00, Alice Example\n<alice@example.com> wrote:\n\
        > Two sacks should do.\n>\n\
        > On Thu, 5 Nov 2026 at 09:00, Carol Sender <carol@example.net> wrote:\n\
        >> How much ballast do we need?\n\n";
    let mut ids = Vec::new();
    let mut thread = String::new();
    for (from, id, refs, hour, body) in [
        (CAROL, "ballast-1@example.net", &[][..], 9, first),
        (
            ALICE,
            "ballast-2@example.com",
            &["ballast-1@example.net"][..],
            10,
            second,
        ),
        (
            CAROL,
            "ballast-3@example.net",
            &["ballast-1@example.net", "ballast-2@example.com"][..],
            11,
            third,
        ),
    ] {
        let raw = message(from, id, refs, hour, body);
        let at = format!("2026-11-05T{hour:02}:00:00Z");
        let imported = s.import_email(&raw, "inbox", &["$seen"], &at).await;
        ids.push(imported.id);
        thread = imported.thread_id;
    }
    let out = ok(&c, "get_thread", json!({"id": thread})).await;
    let emails = out["emails"].as_array().unwrap();
    assert_eq!(emails.len(), 3, "{out}");
    assert_eq!(out["total"], 3);
    // The first message is never cut, whatever it looks like.
    assert_eq!(emails[0]["body"], first);
    assert!(emails[0].get("quoted_trimmed").is_none(), "{}", emails[0]);
    // The reply: its own words, without the attribution and the quote.
    assert_eq!(emails[1]["body"], "Two sacks should do.\n");
    assert_eq!(emails[1]["quoted_trimmed"], true);
    assert_eq!(emails[1]["body_truncated"], false);
    // The third: a quote it answers in line stays; the history at its end
    // goes, with the attribution that ran over two lines.
    assert_eq!(
        emails[2]["body"],
        "> Two sacks should do.\n\nMake it three, the basket got heavier.\n"
    );
    assert_eq!(emails[2]["quoted_trimmed"], true);
    let text = out.to_string();
    assert_eq!(text.matches("How much ballast").count(), 1, "{text}");
    assert_eq!(text.matches("wrote:").count(), 0, "{text}");
    // get_email is unchanged: the whole body, and no mark.
    for (id, body) in ids.iter().zip([first, second, third]) {
        let read = ok(&c, "get_email", json!({"id": id})).await;
        assert_eq!(read["body"], body);
        assert!(read.get("quoted_trimmed").is_none(), "{read}");
    }
}
