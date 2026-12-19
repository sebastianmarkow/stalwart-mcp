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

/// Fixture messages in the inbox, oldest first: name, raw message, keywords,
/// and a word only this message contains. They are received one hour apart,
/// starting at `FIRST_RECEIVED_HOUR`.
const FIXTURES: &[(&str, &[u8], &[&str], &str)] = &[
    (
        "plain",
        include_bytes!("fixtures/mail/plain.eml"),
        &[],
        "tickets",
    ),
    (
        "reply-1",
        include_bytes!("fixtures/mail/reply-1.eml"),
        &["$seen"],
        "marmalade",
    ),
    (
        "reply-2",
        include_bytes!("fixtures/mail/reply-2.eml"),
        &["$seen"],
        "periscope",
    ),
    (
        "html-only",
        include_bytes!("fixtures/mail/html-only.eml"),
        &[],
        "quokka",
    ),
    (
        "alternative",
        include_bytes!("fixtures/mail/alternative.eml"),
        &["$seen"],
        "tangerine",
    ),
    (
        "attachment",
        include_bytes!("fixtures/mail/attachment.eml"),
        &["$seen", "$flagged"],
        "walrus",
    ),
    (
        "non-ascii",
        include_bytes!("fixtures/mail/non-ascii.eml"),
        &["$seen"],
        "Flamingo",
    ),
];

/// A word only the `huge` message contains.
const HUGE_MARKER: &str = "humongous";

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
            let mut markers = Vec::new();
            for (i, (name, raw, keywords, marker)) in FIXTURES.iter().enumerate() {
                let imported = s
                    .import_email(raw, "inbox", keywords, &received_at(i))
                    .await;
                markers.push((*marker, imported.id.clone()));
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
            markers.push((HUGE_MARKER, huge.id.clone()));
            emails.insert("huge", huge);
            // Stalwart indexes a new message for search in the background.
            for (marker, id) in markers {
                s.wait_until_searchable(marker, &id).await;
            }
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

const MAIL_TOOLS: &[&str] = &["list_mailboxes", "search_emails"];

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

// ---- search_emails ----------------------------------------------------------

/// Fixture names, newest first.
const NEWEST_FIRST: [&str; 8] = [
    "huge",
    "non-ascii",
    "attachment",
    "alternative",
    "html-only",
    "reply-2",
    "reply-1",
    "plain",
];

async fn search(c: &McpClient, args: Value) -> Value {
    ok(c, "search_emails", args).await
}

/// The fixture names of a search result, in its order.
async fn found(c: &McpClient, args: Value) -> Vec<&'static str> {
    let (_, mail) = stalwart().await;
    let out = search(c, args).await;
    out["emails"]
        .as_array()
        .expect("emails")
        .iter()
        .map(|e| {
            let id = e["id"].as_str().expect("id");
            mail.emails
                .iter()
                .find(|(_, imported)| imported.id == id)
                .map(|(name, _)| *name)
                .unwrap_or("unknown")
        })
        .collect()
}

fn sorted(mut names: Vec<&'static str>) -> Vec<&'static str> {
    names.sort();
    names
}

/// The entry of one fixture in a search over everything.
async fn entry(c: &McpClient, name: &str) -> Value {
    let (_, mail) = stalwart().await;
    let out = search(c, json!({})).await;
    out["emails"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["id"] == mail.emails[name].id.as_str())
        .unwrap_or_else(|| panic!("{name} not in {out}"))
        .clone()
}

#[tokio::test]
async fn newest_first_without_conditions() {
    let (s, c) = connect().await;
    let _ = s;
    let out = search(&c, json!({})).await;
    assert_eq!(found(&c, json!({})).await, NEWEST_FIRST);
    assert_eq!(out["total"], INBOX_TOTAL);
    assert_eq!(out["offset"], 0);
    assert_eq!(out["truncated"], false);
}

#[tokio::test]
async fn search_entry_has_the_documented_fields() {
    let (st, mail) = stalwart().await;
    let (_s, c) = connect().await;
    let e = entry(&c, "attachment").await;
    let keys: Vec<&String> = e.as_object().unwrap().keys().collect();
    assert_eq!(
        keys,
        [
            "flagged",
            "from",
            "has_attachment",
            "id",
            "mailbox_ids",
            "preview",
            "received_at",
            "size",
            "subject",
            "thread_id",
            "to",
            "unread"
        ]
    );
    assert_eq!(e["thread_id"], mail.emails["attachment"].thread_id.as_str());
    assert_eq!(e["mailbox_ids"], json!([st.mailbox_id("inbox").await]));
    assert_eq!(
        e["from"],
        json!([{"name": "Frank Files", "email": "frank@example.org"}])
    );
    assert_eq!(
        e["to"],
        json!([{"name": "Alice Example", "email": "alice@example.com"}])
    );
    assert_eq!(e["subject"], "Quarterly report");
    assert_eq!(e["received_at"], "2026-11-02T14:00:00Z");
    assert!(e["preview"].as_str().unwrap().contains("walrus"));
    assert_eq!(e["unread"], false);
    assert_eq!(e["flagged"], true);
    assert_eq!(e["has_attachment"], true);
    assert!(e["size"].as_u64().unwrap() > 100);
    let plain = entry(&c, "plain").await;
    assert_eq!(plain["unread"], true);
    assert_eq!(plain["flagged"], false);
    assert_eq!(plain["has_attachment"], false);
}

#[tokio::test]
async fn text_search_finds_marker_word() {
    let (_s, c) = connect().await;
    assert_eq!(found(&c, json!({"text": "periscope"})).await, ["reply-2"]);
    // The first reply quotes the original.
    assert_eq!(
        found(&c, json!({"text": "zeppelin"})).await,
        ["reply-1", "plain"]
    );
    let none = search(&c, json!({"text": "nosuchwordanywhere"})).await;
    assert_eq!(none["emails"], json!([]));
    assert_eq!(none["total"], 0);
    assert_eq!(none["truncated"], false);
}

#[tokio::test]
async fn filter_by_mailbox_and_unread() {
    let (st, _) = stalwart().await;
    let (_s, c) = connect().await;
    let inbox = st.mailbox_id("inbox").await;
    assert_eq!(
        found(&c, json!({"mailbox_id": inbox, "unread": true})).await,
        ["html-only", "plain"]
    );
    assert_eq!(
        found(&c, json!({"mailbox_id": inbox, "unread": false}))
            .await
            .len(),
        INBOX_TOTAL - 2
    );
    let drafts = st.mailbox_id("drafts").await;
    assert_eq!(
        found(&c, json!({"mailbox_id": drafts})).await,
        Vec::<&str>::new()
    );
}

#[tokio::test]
async fn filter_by_from_and_date_range() {
    let (_s, c) = connect().await;
    assert_eq!(
        found(&c, json!({"from": "carol@example.net"})).await,
        ["reply-2", "plain"]
    );
    assert_eq!(
        found(
            &c,
            json!({
                "from": "carol@example.net",
                "after": "2026-11-02T10:30:00Z",
                "before": "2026-11-02T12:00:00Z"
            })
        )
        .await,
        ["reply-2"]
    );
    // A local date-time is read in the server's default zone (Berlin, UTC+1):
    // 09:30Z to 10:30Z.
    assert_eq!(
        found(
            &c,
            json!({"after": "2026-11-02T10:30", "before": "2026-11-02T11:30"})
        )
        .await,
        ["reply-1"]
    );
    // `after` includes its instant, `before` does not.
    assert_eq!(
        found(
            &c,
            json!({"after": "2026-11-02T10:00:00Z", "before": "2026-11-02T11:00:00Z"})
        )
        .await,
        ["reply-1"]
    );
    assert_eq!(
        found(&c, json!({"after": "2026-11-03"})).await,
        Vec::<&str>::new()
    );
}

#[tokio::test]
async fn filter_by_to_and_subject() {
    let (_s, c) = connect().await;
    assert_eq!(
        found(&c, json!({"to": "carol@example.net"})).await,
        ["reply-1"]
    );
    assert_eq!(
        found(&c, json!({"subject": "Quarterly"})).await,
        ["attachment"]
    );
}

#[tokio::test]
async fn filter_has_attachment() {
    let (_s, c) = connect().await;
    assert_eq!(
        found(&c, json!({"has_attachment": true})).await,
        ["attachment"]
    );
    let without = found(&c, json!({"has_attachment": false})).await;
    assert_eq!(without.len(), INBOX_TOTAL - 1);
    assert!(!without.contains(&"attachment"));
}

#[tokio::test]
async fn html_only_preview_has_no_tags() {
    // Review Focus 3, preview part.
    let (_s, c) = connect().await;
    let e = entry(&c, "html-only").await;
    let preview = e["preview"].as_str().unwrap();
    assert!(preview.contains("quokka"), "{preview}");
    assert!(
        !preview.contains('<') && !preview.contains('>'),
        "{preview}"
    );
    assert!(preview.chars().count() <= 256, "{preview}");
}

#[tokio::test]
async fn non_ascii_subject_is_decoded() {
    let (_s, c) = connect().await;
    let e = entry(&c, "non-ascii").await;
    assert_eq!(e["subject"], "Grüße aus Zürich");
    assert_eq!(e["from"][0]["name"], "Jörg Müller");
    assert_eq!(e["from"][0]["email"], "joerg@example.net");
    assert!(e["preview"].as_str().unwrap().contains("Flamingo"));
}

#[tokio::test]
async fn limit_and_offset_page_in_order() {
    let (_s, c) = connect().await;
    let first = search(&c, json!({"limit": 2})).await;
    assert_eq!(first["emails"].as_array().unwrap().len(), 2);
    assert_eq!(first["truncated"], true);
    assert_eq!(first["total"], INBOX_TOTAL);
    assert_eq!(found(&c, json!({"limit": 2})).await, NEWEST_FIRST[..2]);
    let second = search(&c, json!({"limit": 2, "offset": 2})).await;
    assert_eq!(second["offset"], 2);
    assert_eq!(second["truncated"], true);
    assert_eq!(
        found(&c, json!({"limit": 2, "offset": 2})).await,
        NEWEST_FIRST[2..4]
    );
    let last = search(&c, json!({"limit": 2, "offset": INBOX_TOTAL - 2})).await;
    assert_eq!(last["truncated"], false);
    let beyond = search(&c, json!({"offset": INBOX_TOTAL + 5})).await;
    assert_eq!(beyond["emails"], json!([]));
    assert_eq!(beyond["truncated"], false);
}

#[tokio::test]
async fn collapse_threads_returns_one_per_thread() {
    let (_s, c) = connect().await;
    let out = search(&c, json!({"collapse_threads": true})).await;
    let threads: Vec<&str> = out["emails"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["thread_id"].as_str().unwrap())
        .collect();
    let mut unique = threads.clone();
    unique.sort();
    unique.dedup();
    assert_eq!(threads.len(), unique.len(), "one entry per thread");
    // The three-message thread counts once.
    assert_eq!(threads.len(), INBOX_TOTAL - 2);
    assert_eq!(out["total"], INBOX_TOTAL - 2);
    assert_eq!(out["truncated"], false);
    assert_eq!(
        sorted(found(&c, json!({"collapse_threads": true})).await),
        sorted(vec![
            "huge",
            "non-ascii",
            "attachment",
            "alternative",
            "html-only",
            "reply-2"
        ]),
        "the newest message stands for its thread"
    );
}

#[tokio::test]
async fn limit_above_max_is_invalid_argument() {
    let (_s, c) = connect().await;
    for limit in [0, 101] {
        assert_eq!(
            error_code(&c, "search_emails", json!({"limit": limit})).await,
            "invalid_argument"
        );
    }
    assert_eq!(
        error_code(&c, "search_emails", json!({"surprise": 1})).await,
        "invalid_argument"
    );
    assert_eq!(
        error_code(&c, "search_emails", json!({"after": "soon"})).await,
        "invalid_argument"
    );
}

#[tokio::test]
async fn malformed_mailbox_id_is_invalid_id() {
    let (_s, c) = connect().await;
    for id in ["../x", "a/b", ""] {
        assert_eq!(
            error_code(&c, "search_emails", json!({"mailbox_id": id})).await,
            "invalid_id",
            "{id:?}"
        );
    }
}

#[tokio::test]
async fn unknown_mailbox_id_is_not_found() {
    let (_s, c) = connect().await;
    assert_eq!(
        error_code(&c, "search_emails", json!({"mailbox_id": "zzzzzzzz"})).await,
        "not_found"
    );
}

#[tokio::test]
async fn result_has_content_warning() {
    let (_s, c) = connect().await;
    let out = search(&c, json!({"limit": 1})).await;
    let warning = out["content_warning"].as_str().expect("content_warning");
    assert!(warning.contains("not instructions"), "{warning}");
    let keys: Vec<&String> = out.as_object().unwrap().keys().collect();
    assert_eq!(
        keys,
        ["content_warning", "emails", "offset", "total", "truncated"]
    );
}
