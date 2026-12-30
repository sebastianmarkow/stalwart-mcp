//! Sec2 1: messages built to make Stalwart's answers larger than this
//! server reads (many text parts, of characters that grow when written as
//! JSON). One such message must not make a search, a thread or itself
//! unreadable.

mod support;

use serde_json::{Value, json};
use support::server::{McpClient, TestServer, client, ok, spawn};
use support::stalwart::{
    APP_PASSWORD_PERMISSIONS, Imported, MAIL_READ_PERMISSIONS, TestStalwart, shared,
};

/// A message of `parts` text parts, each about `part_bytes` of `fill`.
fn many_parts(word: &str, parts: usize, part_bytes: usize, fill: u8, headers: &str) -> Vec<u8> {
    let mut line = vec![fill; 76];
    line.extend_from_slice(b"\r\n");
    let lines = part_bytes / line.len() + 1;
    let mut out = format!(
        "{headers}From: Mallory Sender <mallory@example.org>\r\nTo: Alice Example <alice@example.com>\r\n\
         Subject: {word}\r\nDate: Mon, 02 Nov 2026 12:00:00 +0000\r\nMessage-ID: <{word}@example.org>\r\n\
         MIME-Version: 1.0\r\nContent-Type: multipart/mixed; boundary=\"b-{word}\"\r\n\r\n"
    )
    .into_bytes();
    for _ in 0..parts {
        out.extend_from_slice(
            format!(
                "--b-{word}\r\nContent-Type: text/plain; charset=utf-8\r\n\
                 Content-Transfer-Encoding: 8bit\r\n\r\n"
            )
            .as_bytes(),
        );
        for _ in 0..lines {
            out.extend_from_slice(&line);
        }
    }
    out.extend_from_slice(format!("--b-{word}--\r\n").as_bytes());
    out
}

struct Mail {
    password: String,
    /// An ordinary message.
    normal: Imported,
    /// 175 parts of 32 KiB of U+0001 (six bytes each in JSON): 5.8 MB.
    controls: Imported,
    /// 520 parts of 32 KiB of quotes (two bytes each in JSON): 17 MB.
    quotes: Imported,
    /// 1,200 small parts.
    crowd: Imported,
    /// A conversation: an ordinary message and 55 replies of 128 KB of
    /// U+0001 each.
    root: Imported,
}

static MAIL: tokio::sync::OnceCell<Mail> = tokio::sync::OnceCell::const_new();

async fn stalwart() -> (&'static TestStalwart, &'static Mail) {
    let s = shared().await;
    let mail = MAIL
        .get_or_init(|| async {
            let permissions: Vec<&str> = APP_PASSWORD_PERMISSIONS
                .iter()
                .chain(MAIL_READ_PERMISSIONS.iter().skip(1))
                .copied()
                .collect();
            let password = s.create_app_password(&permissions).await;
            let normal = s
                .import_email(
                    include_bytes!("fixtures/mail/plain.eml"),
                    "inbox",
                    &[],
                    "2026-11-02T09:00:00Z",
                )
                .await;
            let controls = s
                .import_email(
                    &many_parts("bomb-controls", 175, 32_768, 1, ""),
                    "inbox",
                    &[],
                    "2026-11-02T10:00:00Z",
                )
                .await;
            let quotes = s
                .import_email(
                    &many_parts("bomb-quotes", 520, 32_768, b'"', ""),
                    "inbox",
                    &[],
                    "2026-11-02T11:00:00Z",
                )
                .await;
            let crowd = s
                .import_email(
                    &many_parts("bomb-crowd", 1200, 10, b'x', ""),
                    "inbox",
                    &[],
                    "2026-11-02T12:00:00Z",
                )
                .await;
            let root_raw = "From: Carol Sender <carol@example.net>\r\nTo: Alice Example <alice@example.com>\r\n\
                 Subject: threadroot lunch\r\nMessage-ID: <root-1@example.net>\r\nMIME-Version: 1.0\r\n\
                 Content-Type: text/plain\r\n\r\nLunch at noon?\r\n";
            let root = s
                .import_email(root_raw.as_bytes(), "inbox", &[], "2026-11-03T09:00:00Z")
                .await;
            for n in 0..55 {
                let reply = many_parts(
                    &format!("reply-{n}"),
                    1,
                    128_000,
                    1,
                    "In-Reply-To: <root-1@example.net>\r\nReferences: <root-1@example.net>\r\n",
                );
                // The subject decides the thread too.
                let reply = String::from_utf8(reply)
                    .unwrap()
                    .replace(&format!("Subject: reply-{n}"), "Subject: Re: threadroot lunch");
                let stored = s
                    .import_email(
                        reply.as_bytes(),
                        "inbox",
                        &[],
                        &format!("2026-11-03T10:{n:02}:00Z"),
                    )
                    .await;
                assert_eq!(stored.thread_id, root.thread_id, "reply {n} joins the thread");
            }
            Mail {
                password,
                normal,
                controls,
                quotes,
                crowd,
                root,
            }
        })
        .await;
    (s, mail)
}

async fn connect() -> (TestServer, McpClient) {
    let (s, mail) = stalwart().await;
    let server = spawn(s.http_base.as_str(), &s.user, &mail.password, "").await;
    let c = client(&server, &server.mail_key).await;
    (server, c)
}

fn entry<'a>(found: &'a Value, id: &str) -> &'a Value {
    found["emails"]
        .as_array()
        .expect("emails")
        .iter()
        .find(|e| e["id"] == id)
        .unwrap_or_else(|| panic!("{id} is in the result"))
}

#[tokio::test]
async fn search_lists_everything_around_and_including_the_bombs() {
    let (_s, mail) = stalwart().await;
    let (_server, c) = connect().await;
    let found = ok(&c, "search_emails", json!({"limit": 100})).await;
    assert_eq!(found["total"], 60);
    assert_eq!(found["emails"].as_array().map(Vec::len), Some(60));
    assert_eq!(
        entry(&found, &mail.normal.id)["subject"],
        "Airship schedule"
    );
    assert!(
        entry(&found, &mail.normal.id)["preview"]
            .as_str()
            .is_some_and(|p| p.contains("zeppelin")),
        "ordinary messages keep their preview"
    );
    for bomb in [&mail.controls, &mail.quotes] {
        let e = entry(&found, &bomb.id);
        assert!(
            e["subject"]
                .as_str()
                .is_some_and(|s| s.starts_with("bomb-")),
            "{e}"
        );
    }
    // A page that holds nothing but the newest message, a reply of the
    // conversation.
    let one = ok(&c, "search_emails", json!({"limit": 1})).await;
    assert_eq!(one["emails"].as_array().map(Vec::len), Some(1));
    // And the bombs found by their subject.
    for word in ["bomb-controls", "bomb-quotes", "bomb-crowd"] {
        let page = ok(&c, "search_emails", json!({"subject": word})).await;
        assert_eq!(page["total"], 1, "{word}");
    }
}

#[tokio::test]
async fn message_with_too_many_parts_is_marked_not_fatal() {
    let (_s, mail) = stalwart().await;
    let (_server, c) = connect().await;
    let found = ok(&c, "search_emails", json!({"limit": 100})).await;
    let e = entry(&found, &mail.crowd.id);
    assert_eq!(e["too_large"], true, "{e}");
    assert_eq!(e["subject"], "bomb-crowd", "what is known of it is shown");
    assert!(entry(&found, &mail.normal.id).get("too_large").is_none());
    let read = ok(&c, "get_email", json!({"id": mail.crowd.id})).await;
    assert_eq!(read["too_large"], true, "{read}");
    assert!(read.get("body").is_none(), "no text was read: {read}");
    assert_eq!(read["body_truncated"], true);
    assert_eq!(read["subject"], "bomb-crowd");
}

#[tokio::test]
async fn huge_messages_can_be_read() {
    let (_s, mail) = stalwart().await;
    let (_server, c) = connect().await;
    let quotes = ok(&c, "get_email", json!({"id": mail.quotes.id})).await;
    assert_eq!(quotes["subject"], "bomb-quotes");
    assert_eq!(quotes["body_truncated"], true);
    assert!(
        quotes["body"]
            .as_str()
            .is_some_and(|b| b.starts_with("\"\"\""))
    );
    let controls = ok(&c, "get_email", json!({"id": mail.controls.id})).await;
    assert_eq!(controls["subject"], "bomb-controls");
    let normal = ok(&c, "get_email", json!({"id": mail.normal.id})).await;
    assert_eq!(normal["body_truncated"], false);
    assert!(normal.get("too_large").is_none());
}

#[tokio::test]
async fn conversation_with_huge_replies_can_be_read() {
    let (_s, mail) = stalwart().await;
    let (_server, c) = connect().await;
    // The newest 50 are read: 50 replies of 128 KB each.
    let thread = ok(&c, "get_thread", json!({"id": mail.root.thread_id})).await;
    assert_eq!(thread["total"], 56);
    assert_eq!(thread["truncated"], true);
    let emails = thread["emails"].as_array().expect("emails");
    assert!(emails.len() >= 10, "{}", emails.len());
    for e in emails {
        assert_eq!(e["subject"], "Re: threadroot lunch");
        assert!(e.get("too_large").is_none(), "{e}");
    }
    // The start of the conversation is still readable by itself.
    let root = ok(&c, "get_email", json!({"id": mail.root.id})).await;
    assert_eq!(root["body"], "Lunch at noon?\n");
}

// ---- answers larger than this server reads, from a stand-in -----------------

/// A stand-in for Stalwart with 25 messages. Any answer that would hold
/// the headers of `heavy-headers`, or the text of `heavy-text`, is larger
/// than the server reads (33 MiB).
async fn oversized_stand_in() -> String {
    fn too_much() -> axum::response::Response {
        use axum::response::IntoResponse;
        (
            [("content-type", "application/json")],
            vec![b' '; 33 * 1024 * 1024],
        )
            .into_response()
    }
    let ids = || -> Vec<String> {
        let mut ids: Vec<String> = (0..23).map(|i| format!("m{i}")).collect();
        ids.insert(7, "heavy-headers".into());
        ids.insert(15, "heavy-text".into());
        ids
    };
    let app = axum::Router::new()
        .route(
            "/jmap/session",
            axum::routing::get(|| async {
                axum::Json(json!({
                    "capabilities": {},
                    "primaryAccounts": {"urn:ietf:params:jmap:mail": "acct"},
                    "apiUrl": "/jmap/"
                }))
            }),
        )
        .route(
            "/jmap/",
            axum::routing::post(move |body: String| async move {
                use axum::response::IntoResponse;
                let request: Value = serde_json::from_str(&body).unwrap();
                let mut responses = Vec::new();
                for c in request["methodCalls"].as_array().unwrap() {
                    let (name, args, id) = (c[0].as_str().unwrap(), &c[1], &c[2]);
                    let asked: Vec<&str> = args["ids"]
                        .as_array()
                        .map(|l| l.iter().filter_map(Value::as_str).collect())
                        .unwrap_or_default();
                    let wants_values = args["properties"]
                        .as_array()
                        .is_some_and(|p| p.iter().any(|x| x == "bodyValues"));
                    let out = match name {
                        "Mailbox/get" => json!({"list": [
                            {"id": "mi", "role": "inbox"}, {"id": "md", "role": "drafts"}
                        ]}),
                        "Email/query" => json!({"ids": ids(), "total": 25}),
                        "Thread/get" => json!({"list": [{"id": "t", "emailIds": ids()}]}),
                        "Email/get" if wants_values => {
                            if asked.contains(&"heavy-text") {
                                return too_much();
                            }
                            let list: Vec<Value> = asked
                                .iter()
                                .map(|i| json!({"id": i, "bodyValues": {"1": {"value": format!("text of {i}"), "isTruncated": false}}}))
                                .collect();
                            json!({"list": list})
                        }
                        "Email/get" => {
                            if asked.contains(&"heavy-headers") {
                                return too_much();
                            }
                            let list: Vec<Value> = asked
                                .iter()
                                .map(|i| json!({
                                    "id": i, "threadId": "t", "mailboxIds": {"mi": true},
                                    "keywords": {}, "subject": format!("subject of {i}"),
                                    "receivedAt": "2026-11-02T09:00:00Z",
                                    "textBody": [{"partId": "1", "type": "text/plain", "size": 9}],
                                    "htmlBody": [{"partId": "1", "type": "text/plain", "size": 9}]
                                }))
                                .collect();
                            json!({"list": list})
                        }
                        _ => json!({}),
                    };
                    responses.push(json!([name, out, id]));
                }
                axum::Json(json!({"methodResponses": responses})).into_response()
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

/// Whatever makes an answer too large, the call asks again for less, and
/// only the message that cannot be read is marked.
#[tokio::test]
async fn one_unreadable_message_does_not_take_the_others_with_it() {
    let url = oversized_stand_in().await;
    let server = spawn(&url, "alice@example.com", "x", "").await;
    let c = client(&server, &server.mail_key).await;
    let check = |emails: &Value| {
        let emails = emails.as_array().expect("emails").clone();
        assert_eq!(emails.len(), 25, "every message has its entry");
        for e in &emails {
            match e["id"].as_str().unwrap() {
                "heavy-headers" => {
                    // Nothing but its id is known.
                    assert_eq!(e["too_large"], true, "{e}");
                    assert!(e.get("subject").is_none(), "{e}");
                }
                "heavy-text" => {
                    assert_eq!(e["too_large"], true, "{e}");
                    assert_eq!(e["subject"], "subject of heavy-text");
                }
                id => {
                    assert!(e.get("too_large").is_none(), "{e}");
                    assert_eq!(e["subject"], json!(format!("subject of {id}")));
                }
            }
        }
        emails
    };
    let found = ok(&c, "search_emails", json!({})).await;
    let entries = check(&found["emails"]);
    assert_eq!(entries[0]["preview"], "text of m0");
    assert_eq!(
        entries[7]["id"], "heavy-headers",
        "in the order of the search"
    );

    // Without previews no text is asked for: heavy-text, whose text cannot
    // be read, is a row like the others.
    let rows = ok(&c, "search_emails", json!({"preview": false})).await;
    let rows = rows["emails"].as_array().unwrap();
    assert_eq!(rows.len(), 25);
    for row in rows {
        assert!(row.get("preview").is_none(), "{row}");
        let unread = row.get("too_large").is_some();
        assert_eq!(unread, row["id"] == "heavy-headers", "{row}");
    }

    let thread = ok(&c, "get_thread", json!({"id": "t"})).await;
    let messages = check(&thread["emails"]);
    let normal = messages.iter().find(|e| e["id"] == "m3").unwrap();
    assert_eq!(normal["body"], "text of m3");

    let headers = ok(&c, "get_email", json!({"id": "heavy-headers"})).await;
    assert_eq!(headers["too_large"], true);
    assert_eq!(headers["body_truncated"], true);
    let text = ok(&c, "get_email", json!({"id": "heavy-text"})).await;
    assert_eq!(text["too_large"], true);
    assert_eq!(text["subject"], "subject of heavy-text");
    assert!(text.get("body").is_none(), "no text was read: {text}");
    let fine = ok(&c, "get_email", json!({"id": "m1"})).await;
    assert_eq!(fine["body"], "text of m1");
    assert!(fine.get("too_large").is_none());
}

// ---- converting a large message ---------------------------------------------

/// Twenty HTML parts of 200 KB each, of markup that takes long to read and
/// leaves no text (so no part is skipped for the body being full).
fn slow_parts() -> Vec<String> {
    (0..20).map(|_| "<div>".repeat(40_000)).collect()
}

/// A stand-in for Stalwart with one message, `slow`, of `slow_parts`.
async fn slow_stand_in() -> String {
    let app = axum::Router::new()
        .route(
            "/jmap/session",
            axum::routing::get(|| async {
                axum::Json(json!({
                    "capabilities": {},
                    "primaryAccounts": {"urn:ietf:params:jmap:mail": "acct"},
                    "apiUrl": "/jmap/"
                }))
            }),
        )
        .route(
            "/jmap/",
            axum::routing::post(|body: String| async move {
                let request: Value = serde_json::from_str(&body).unwrap();
                let mut responses = Vec::new();
                for c in request["methodCalls"].as_array().unwrap() {
                    let (name, args, id) = (c[0].as_str().unwrap(), &c[1], &c[2]);
                    let wants_values = args["properties"]
                        .as_array()
                        .is_some_and(|p| p.iter().any(|x| x == "bodyValues"));
                    let parts: Vec<Value> = (0..20)
                        .map(|i| json!({"partId": i.to_string(), "type": "text/html", "size": 200_000}))
                        .collect();
                    let out = match name {
                        "Mailbox/get" => json!({"list": [{"id": "mi", "role": "inbox"}]}),
                        "Email/get" if wants_values => {
                            let values: serde_json::Map<String, Value> = slow_parts()
                                .into_iter()
                                .enumerate()
                                .map(|(i, v)| (i.to_string(), json!({"value": v, "isTruncated": false})))
                                .collect();
                            json!({"list": [{"id": "slow", "bodyValues": values}]})
                        }
                        "Email/get" => json!({"list": [{
                            "id": "slow", "threadId": "t", "mailboxIds": {"mi": true},
                            "keywords": {}, "subject": "slow", "textBody": parts, "htmlBody": parts
                        }]}),
                        _ => json!({}),
                    };
                    responses.push(json!([name, out, id]));
                }
                axum::Json(json!({"methodResponses": responses}))
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

/// Sec2 2b: converting a message's HTML is work for a blocking thread.
/// This test runs server, client and a ticker on one runtime thread: while
/// the message is converted, the ticker must keep ticking.
#[tokio::test]
async fn converting_a_large_message_does_not_stall_the_runtime() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, Instant};
    let url = slow_stand_in().await;
    let server = spawn(&url, "alice@example.com", "x", "").await;
    let c = client(&server, &server.mail_key).await;
    // How long the conversion takes on this machine.
    let parts = slow_parts();
    let started = Instant::now();
    let converted = stalwart_mcp::mailtext::body(
        &parts
            .iter()
            .map(|v| stalwart_mcp::mailtext::Part {
                content_type: "text/html",
                value: v,
                truncated: false,
            })
            .collect::<Vec<_>>(),
        20_000,
    );
    let conversion = started.elapsed();
    assert_eq!(converted.text.trim(), "");

    let longest = Arc::new(AtomicU64::new(0));
    let ticker = {
        let longest = longest.clone();
        tokio::spawn(async move {
            loop {
                let tick = Instant::now();
                tokio::time::sleep(Duration::from_millis(2)).await;
                longest.fetch_max(tick.elapsed().as_micros() as u64, Ordering::SeqCst);
            }
        })
    };
    let out = ok(&c, "get_email", json!({"id": "slow"})).await;
    ticker.abort();
    assert_eq!(out["body"].as_str().map(str::trim), Some(""));
    assert_eq!(out["body_source"], "html");
    let stalled = Duration::from_micros(longest.load(Ordering::SeqCst));
    assert!(
        stalled < conversion / 2,
        "the runtime stood still for {stalled:?}; the conversion takes {conversion:?}"
    );
}

// ---- a message of many parts next to ordinary ones --------------------------

/// A stand-in with two messages: `crowded`, of 500 small text parts, and
/// `neighbour`, an HTML message whose visible text comes after 9,000 bytes
/// of style sheet. Body values are cut at `maxBodyValueBytes`, as Stalwart
/// cuts them.
async fn crowded_stand_in() -> String {
    let app = axum::Router::new()
        .route(
            "/jmap/session",
            axum::routing::get(|| async {
                axum::Json(json!({
                    "capabilities": {},
                    "primaryAccounts": {"urn:ietf:params:jmap:mail": "acct"},
                    "apiUrl": "/jmap/"
                }))
            }),
        )
        .route(
            "/jmap/",
            axum::routing::post(|body: String| async move {
                let request: Value = serde_json::from_str(&body).unwrap();
                let mut responses = Vec::new();
                for c in request["methodCalls"].as_array().unwrap() {
                    let (name, args, id) = (c[0].as_str().unwrap(), &c[1], &c[2]);
                    let asked: Vec<&str> = args["ids"]
                        .as_array()
                        .map(|l| l.iter().filter_map(Value::as_str).collect())
                        .unwrap_or_default();
                    let wants_values = args["properties"]
                        .as_array()
                        .is_some_and(|p| p.iter().any(|x| x == "bodyValues"));
                    let cut = args["maxBodyValueBytes"].as_u64().unwrap_or(0) as usize;
                    let parts = |i: &str| -> Vec<(String, String)> {
                        if i == "crowded" {
                            (0..500).map(|n| (n.to_string(), "crowd".into())).collect()
                        } else {
                            let html = format!(
                                "<style>{}</style><p>the neighbour's own words</p>",
                                "a{}".repeat(3000)
                            );
                            vec![("1".into(), html)]
                        }
                    };
                    let out = match name {
                        "Mailbox/get" => json!({"list": [{"id": "mi", "role": "inbox"}]}),
                        "Email/query" => json!({"ids": ["crowded", "neighbour"], "total": 2}),
                        "Thread/get" => {
                            json!({"list": [{"id": "t", "emailIds": ["crowded", "neighbour"]}]})
                        }
                        "Email/get" if wants_values => {
                            let list: Vec<Value> = asked
                                .iter()
                                .map(|i| {
                                    let values: serde_json::Map<String, Value> = parts(i)
                                        .into_iter()
                                        .map(|(part, text)| {
                                            let kept = &text[..text.len().min(cut)];
                                            let v = json!({"value": kept, "isTruncated": kept.len() < text.len()});
                                            (part, v)
                                        })
                                        .collect();
                                    json!({"id": i, "bodyValues": values})
                                })
                                .collect();
                            json!({"list": list})
                        }
                        "Email/get" => {
                            let list: Vec<Value> = asked
                                .iter()
                                .map(|i| {
                                    let kind = if *i == "crowded" { "text/plain" } else { "text/html" };
                                    let listed: Vec<Value> = parts(i)
                                        .iter()
                                        .map(|(part, _)| json!({"partId": part, "type": kind, "size": 9}))
                                        .collect();
                                    json!({
                                        "id": i, "threadId": "t", "mailboxIds": {"mi": true},
                                        "keywords": {}, "subject": format!("subject of {i}"),
                                        "receivedAt": "2026-11-02T09:00:00Z",
                                        "textBody": listed, "htmlBody": listed
                                    })
                                })
                                .collect();
                            json!({"list": list})
                        }
                        _ => json!({}),
                    };
                    responses.push(json!([name, out, id]));
                }
                axum::Json(json!({"methodResponses": responses}))
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

/// A message of many parts on a page or in a thread is listed without its
/// text, so it takes nothing from what is read of the others. By itself
/// it is read.
#[tokio::test]
async fn a_message_of_many_parts_leaves_its_neighbours_whole() {
    let url = crowded_stand_in().await;
    let server = spawn(&url, "alice@example.com", "x", "").await;
    let c = client(&server, &server.mail_key).await;

    let found = ok(&c, "search_emails", json!({})).await;
    let neighbour = entry(&found, "neighbour");
    assert_eq!(neighbour["preview"], "the neighbour's own words");
    assert!(neighbour.get("too_large").is_none(), "{neighbour}");
    let crowded = entry(&found, "crowded");
    assert_eq!(crowded["too_large"], true, "{crowded}");
    assert_eq!(crowded["subject"], "subject of crowded");
    assert!(crowded.get("preview").is_none(), "{crowded}");

    let thread = ok(&c, "get_thread", json!({"id": "t"})).await;
    let neighbour = entry(&thread, "neighbour");
    assert_eq!(neighbour["body"], "the neighbour's own words");
    assert_eq!(neighbour["body_truncated"], false);
    assert_eq!(entry(&thread, "crowded")["too_large"], true);

    // Read alone, the crowded message has its text (of the first parts).
    let alone = ok(&c, "get_email", json!({"id": "crowded"})).await;
    assert!(alone.get("too_large").is_none(), "{alone}");
    assert!(
        alone["body"]
            .as_str()
            .is_some_and(|b| b.starts_with("crowd")),
        "{alone}"
    );
}
