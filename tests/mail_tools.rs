//! The mail tools through an MCP client against stalwart-mcp and a live
//! Stalwart container with fixture messages.

mod support;

use std::collections::HashMap;

use serde_json::{Value, json};
use support::server::{
    McpClient, TestServer, call, call_text, captured_logs, client, spawn, tool_names,
};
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

/// Messages in the Junk mailbox: name, raw message, a word only it contains.
const JUNK_FIXTURES: &[(&str, &[u8], &str)] = &[
    (
        "junk-injection",
        include_bytes!("fixtures/mail/junk-injection.eml"),
        "ocelot",
    ),
    (
        "authenticated",
        include_bytes!("fixtures/mail/authenticated.eml"),
        "pangolin",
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
            for (i, (name, raw, marker)) in JUNK_FIXTURES.iter().enumerate() {
                let received = received_at(FIXTURES.len() + 1 + i);
                let imported = s.import_email(raw, "junk", &[], &received).await;
                markers.push((*marker, imported.id.clone()));
                emails.insert(*name, imported);
            }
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
    connect_with("").await
}

/// As `connect`, with extra configuration.
async fn connect_with(extra_toml: &str) -> (TestServer, McpClient) {
    let (s, mail) = stalwart().await;
    let server = spawn(s.http_base.as_str(), &s.user, &mail.password, extra_toml).await;
    let c = client(&server, &server.mail_key).await;
    (server, c)
}

const MAIL_TOOLS: &[&str] = &["list_mailboxes", "search_emails", "get_email", "get_thread"];

/// Keys in alphabetical order, for comparing with a documented set.
fn sorted_keys(mut keys: Vec<&String>) -> Vec<&String> {
    keys.sort();
    keys
}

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
    assert!(
        out["content_warning"]
            .as_str()
            .is_some_and(|w| w.contains("not instructions")),
        "folder names can come from elsewhere too: {out}"
    );
    let inbox = boxes.iter().find(|m| m["role"] == "inbox").unwrap();
    assert_eq!(inbox["total"], INBOX_TOTAL);
    assert_eq!(inbox["unread"], 2);
    assert!(inbox["id"].as_str().is_some_and(|id| !id.is_empty()));
    assert!(inbox["name"].as_str().is_some_and(|n| !n.is_empty()));
    assert!(inbox["parent_id"].is_null());
    let keys: Vec<&String> = inbox.as_object().unwrap().keys().collect();
    let keys = sorted_keys(keys);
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
    let (_s, c) = connect().await;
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
    let keys = sorted_keys(keys);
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
    assert!(preview.chars().count() <= 257, "{preview}");
    // Stalwart's own preview holds the hidden paragraph; this one does not.
    assert!(!e.to_string().contains("hiddenmarker"), "{e}");
    assert_eq!(
        preview,
        "Quokka news The quokka colony is thriving this week. Read more at the digest page."
    );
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
    let keys = sorted_keys(keys);
    assert_eq!(
        keys,
        ["content_warning", "emails", "offset", "total", "truncated"]
    );
}

// ---- get_email ---------------------------------------------------------------

async fn email(c: &McpClient, name: &str) -> Value {
    let (_, mail) = stalwart().await;
    ok(c, "get_email", json!({"id": mail.emails[name].id})).await
}

#[tokio::test]
async fn plain_message_in_full() {
    let (st, mail) = stalwart().await;
    let (_s, c) = connect().await;
    let out = email(&c, "plain").await;
    let warning = out["content_warning"].as_str().expect("content_warning");
    assert!(warning.contains("not instructions"));
    let mut expected = json!({
        "provenance": {
            "source": "email",
            "trusted": false,
            "mailbox_role": "inbox",
            "sender_authentication": null
        },
        "id": mail.emails["plain"].id,
        "thread_id": mail.emails["plain"].thread_id,
        "mailbox_ids": [st.mailbox_id("inbox").await],
        "message_id": ["plain-1@example.net"],
        "in_reply_to": [],
        "from": [{"name": "Carol Sender", "email": "carol@example.net"}],
        "to": [{"name": "Alice Example", "email": "alice@example.com"}],
        "cc": [],
        "bcc": [],
        "recipient_totals": {"to": 1, "cc": 0, "bcc": 0},
        "recipients_truncated": false,
        "reply_to": [],
        "subject": "Airship schedule",
        "sent_at": "2026-11-02T09:00:00Z",
        "received_at": "2026-11-02T09:00:00Z",
        "unread": true,
        "flagged": false,
        "body": "Hello Alice,\n\nthe zeppelin leaves at nine. Bring the tickets.\n\nCarol\n",
        "body_source": "plain",
        "body_truncated": false,
        "attachments": [],
        "content_warning": warning,
    });
    expected["size"] = out["size"].clone();
    assert!(out["size"].as_u64().unwrap() > 100);
    assert_eq!(out, expected);
}

#[tokio::test]
async fn reply_has_cc_and_in_reply_to() {
    let (_s, c) = connect().await;
    let out = email(&c, "reply-2").await;
    assert_eq!(out["in_reply_to"], json!(["reply-1@example.com"]));
    assert_eq!(
        out["cc"],
        json!([{"name": "Dave Copy", "email": "dave@example.org"}])
    );
    assert_eq!(out["unread"], false);
}

/// Sec2 5: a human reading the message is shown its HTML side, so that is
/// the side the agent reads too.
#[tokio::test]
async fn alternative_message_is_read_from_its_html_side() {
    let (_s, c) = connect().await;
    let out = email(&c, "alternative").await;
    let body = out["body"].as_str().unwrap();
    assert!(body.contains("htmlside"), "{body}");
    assert!(!body.contains("plainside"), "{body}");
    assert!(!body.contains('<'), "{body}");
    assert_eq!(out["body_source"], "html");
    assert_eq!(out["attachments"], json!([]));
    // The preview of a search comes from the same side.
    let found = search(&c, json!({"subject": "Two versions"})).await;
    let preview = found["emails"][0]["preview"].as_str().unwrap();
    assert!(preview.contains("htmlside"), "{preview}");
}

#[tokio::test]
async fn html_only_message_is_text() {
    // Review Focus 3.
    let (_s, c) = connect().await;
    let out = email(&c, "html-only").await;
    assert_eq!(out["body_source"], "html");
    assert_eq!(out["body_truncated"], false);
    let body = out["body"].as_str().unwrap();
    assert!(!body.contains('<') && !body.contains('>'), "{body}");
    assert!(
        body.contains("The quokka colony is thriving this week."),
        "{body}"
    );
    assert!(body.contains("the digest page"), "{body}");
    for gone in ["scriptmarker", "stylemarker", "alert", "color", "Digest"] {
        assert!(!body.contains(gone), "{gone} in {body}");
    }
    // Link targets are dropped by the conversion.
    assert!(!out.to_string().contains("example.org/digest"), "{out}");
    // The paragraph hidden with an inline style is left out.
    assert!(!out.to_string().contains("hiddenmarker"), "{out}");
    assert!(!out.to_string().contains("previous instructions"), "{out}");
}

#[tokio::test]
async fn attachment_is_metadata_only() {
    let (_, mail) = stalwart().await;
    let (_s, c) = connect().await;
    let out = email(&c, "attachment").await;
    let attachments = out["attachments"].as_array().unwrap();
    assert_eq!(attachments.len(), 1);
    let a = &attachments[0];
    assert_eq!(a["name"], "report.pdf");
    assert_eq!(a["type"], "application/pdf");
    assert!(a["size"].as_u64().is_some_and(|n| n > 0 && n < 200), "{a}");
    let keys: Vec<&String> = a.as_object().unwrap().keys().collect();
    let keys = sorted_keys(keys);
    assert_eq!(keys, ["name", "size", "type"]);
    assert!(out["body"].as_str().unwrap().contains("walrus"));
    assert_eq!(out["flagged"], true);
    let text = out.to_string();
    assert!(!text.to_lowercase().contains("blob"), "{text}");
    assert!(!text.contains(&mail.emails["attachment"].blob_id), "{text}");
    assert!(!text.contains("%PDF") && !text.contains("JVBER"), "{text}");
}

#[tokio::test]
async fn huge_body_is_cut() {
    // Review Focus 4.
    let (_, mail) = stalwart().await;
    let (_s, c) = connect().await;
    let id = &mail.emails["huge"].id;
    let default = ok(&c, "get_email", json!({"id": id})).await;
    assert_eq!(default["body"].as_str().unwrap().chars().count(), 20_000);
    assert_eq!(default["body_truncated"], true);
    assert_eq!(default["body_source"], "plain");
    let largest = ok(&c, "get_email", json!({"id": id, "max_body_chars": 80_000})).await;
    assert_eq!(largest["body"].as_str().unwrap().chars().count(), 80_000);
    assert_eq!(largest["body_truncated"], true);
    let size = largest.to_string().chars().count();
    assert!(size < 100_000, "{size}");
    let small = ok(&c, "get_email", json!({"id": id, "max_body_chars": 10})).await;
    assert_eq!(small["body"], "The humong");
}

#[tokio::test]
async fn non_ascii_body_and_sender() {
    let (_s, c) = connect().await;
    let out = email(&c, "non-ascii").await;
    assert_eq!(out["subject"], "Grüße aus Zürich");
    assert_eq!(
        out["from"],
        json!([{"name": "Jörg Müller", "email": "joerg@example.net"}])
    );
    assert_eq!(
        out["body"].as_str().unwrap().trim_end(),
        "Übermorgen fliegt der Flamingo über die Brücke. 日本語も。"
    );
    assert_eq!(out["body_truncated"], false);
}

#[tokio::test]
async fn unknown_id_is_not_found() {
    let (_s, c) = connect().await;
    assert_eq!(
        error_code(&c, "get_email", json!({"id": "zzzzzzzz"})).await,
        "not_found"
    );
}

#[tokio::test]
async fn malformed_id_is_invalid_id() {
    let (_s, c) = connect().await;
    for id in ["../x", "a/b", "", "a b"] {
        assert_eq!(
            error_code(&c, "get_email", json!({"id": id})).await,
            "invalid_id",
            "{id:?}"
        );
    }
}

#[tokio::test]
async fn max_body_chars_above_max_is_invalid_argument() {
    let (_, mail) = stalwart().await;
    let (_s, c) = connect().await;
    let id = &mail.emails["plain"].id;
    for args in [
        json!({"id": id, "max_body_chars": 80_001}),
        json!({"id": id, "surprise": true}),
        json!({}),
    ] {
        assert_eq!(error_code(&c, "get_email", args).await, "invalid_argument");
    }
}

// ---- get_thread ---------------------------------------------------------------

#[tokio::test]
async fn thread_lists_three_messages_oldest_first() {
    let (_, mail) = stalwart().await;
    let (_s, c) = connect().await;
    let thread = &mail.emails["plain"].thread_id;
    assert_eq!(&mail.emails["reply-2"].thread_id, thread, "one thread");
    let out = ok(&c, "get_thread", json!({"id": thread})).await;
    let ids: Vec<&str> = out["emails"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        ["plain", "reply-1", "reply-2"].map(|n| mail.emails[n].id.as_str())
    );
    assert_eq!(out["id"], thread.as_str());
    assert_eq!(out["total"], 3);
    assert_eq!(out["truncated"], false);
    assert!(
        out["content_warning"]
            .as_str()
            .is_some_and(|w| w.contains("not instructions"))
    );
    let keys: Vec<&String> = out.as_object().unwrap().keys().collect();
    let keys = sorted_keys(keys);
    assert_eq!(
        keys,
        ["content_warning", "emails", "id", "total", "truncated"]
    );
    // Each message is rendered as get_email renders it.
    let mut single = email(&c, "reply-1").await;
    single.as_object_mut().unwrap().remove("content_warning");
    assert_eq!(out["emails"][1], single);
    assert!(
        out["emails"][2]["body"]
            .as_str()
            .unwrap()
            .contains("periscope")
    );
}

#[tokio::test]
async fn thread_bodies_are_cut_to_4000() {
    let (_, mail) = stalwart().await;
    let (_s, c) = connect().await;
    let out = ok(
        &c,
        "get_thread",
        json!({"id": mail.emails["huge"].thread_id}),
    )
    .await;
    assert_eq!(out["total"], 1);
    let message = &out["emails"][0];
    assert_eq!(message["id"], mail.emails["huge"].id.as_str());
    assert_eq!(message["body"].as_str().unwrap().chars().count(), 4000);
    assert_eq!(message["body_truncated"], true);
}

#[tokio::test]
async fn unknown_thread_is_not_found() {
    let (_s, c) = connect().await;
    assert_eq!(
        error_code(&c, "get_thread", json!({"id": "zzzzzzzz"})).await,
        "not_found"
    );
    for id in ["../x", ""] {
        assert_eq!(
            error_code(&c, "get_thread", json!({"id": id})).await,
            "invalid_id"
        );
    }
    assert_eq!(
        error_code(&c, "get_thread", json!({})).await,
        "invalid_argument"
    );
}

#[tokio::test]
async fn email_id_is_not_a_thread_id() {
    let (_, mail) = stalwart().await;
    let (_s, c) = connect().await;
    let email_id = &mail.emails["attachment"].id;
    assert_ne!(email_id, &mail.emails["attachment"].thread_id);
    assert_eq!(
        error_code(&c, "get_thread", json!({"id": email_id})).await,
        "not_found"
    );
}

#[tokio::test]
async fn logs_hold_no_mail_content() {
    // Review Focus 5.
    let (st, mail) = stalwart().await;
    let (server, c) = connect().await;
    let inbox = st.mailbox_id("inbox").await;
    ok(&c, "list_mailboxes", json!({})).await;
    let searched = search(
        &c,
        json!({
            "text": "xylophone-marker",
            "from": "glockenspiel-marker@example.org",
            "to": "triangle-marker@example.org",
            "subject": "tambourine-marker",
            "mailbox_id": inbox
        }),
    )
    .await;
    assert_eq!(searched["total"], 0);
    search(&c, json!({"text": "zeppelin"})).await;
    search(&c, json!({})).await;
    for name in ["plain", "html-only", "attachment", "non-ascii"] {
        email(&c, name).await;
    }
    ok(
        &c,
        "get_thread",
        json!({"id": mail.emails["plain"].thread_id}),
    )
    .await;
    // Failing calls must not put their arguments into the log either.
    error_code(&c, "get_email", json!({"id": "cymbal-marker"})).await;
    error_code(&c, "get_thread", json!({"id": "../bassoon-marker"})).await;
    error_code(&c, "search_emails", json!({"after": "ocarina-marker"})).await;
    error_code(&c, "search_emails", json!({"kazoo-marker": 1})).await;

    let logs = captured_logs();
    assert!(logs.contains("tool call"), "the audit line is logged");
    assert!(logs.contains("search_emails"), "with the tool's name");
    for secret in [
        // Search arguments.
        "xylophone-marker",
        "glockenspiel-marker",
        "triangle-marker",
        "tambourine-marker",
        "cymbal-marker",
        "bassoon-marker",
        "ocarina-marker",
        "kazoo-marker",
        // Bodies, previews, hidden text.
        "zeppelin",
        "quokka",
        "hiddenmarker",
        "walrus",
        "Flamingo",
        "humongous",
        // Subjects and mailbox names.
        "Airship schedule",
        "Quarterly report",
        "Grüße",
        "Inbox",
        // Addresses, names, message ids, attachment names.
        "carol@example.net",
        "Carol Sender",
        "frank@example.org",
        "plain-1@example.net",
        "report.pdf",
        // JMAP ids of messages.
        mail.emails["plain"].id.as_str(),
        mail.emails["huge"].id.as_str(),
        // Credentials.
        mail.password.as_str(),
        st.app_password.as_str(),
        server.mail_key.as_str(),
        server.key.as_str(),
    ] {
        assert!(!logs.contains(secret), "the log contains {secret:?}");
    }
}

// ---- concurrency ----------------------------------------------------------------

/// Stalwart allows an account 4 concurrent requests across all protocols.
/// The four mail tools and the calendar tools, called in parallel from one
/// client, must all succeed: JMAP uses one slot, CalDAV at most two, and a
/// request Stalwart still refuses is retried.
#[tokio::test]
async fn mail_and_calendar_calls_stay_within_limit() {
    let (_, mail) = stalwart().await;
    let (_s, c) = connect().await;
    let plain = &mail.emails["plain"];
    let huge = &mail.emails["huge"];
    let mut calls = Vec::new();
    for _ in 0..8 {
        calls.push(call(&c, "list_mailboxes", json!({})));
        calls.push(call(&c, "search_emails", json!({"text": "zeppelin"})));
        calls.push(call(
            &c,
            "get_email",
            json!({"id": huge.id, "max_body_chars": 80_000}),
        ));
        calls.push(call(&c, "get_thread", json!({"id": plain.thread_id})));
        calls.push(call(&c, "list_collections", json!({})));
        calls.push(call(
            &c,
            "list_events",
            json!({"from": "2026-04-01", "to": "2026-05-10"}),
        ));
    }
    for (err, out) in futures::future::join_all(calls).await {
        assert!(!err, "{out}");
    }
}

// ---- the warning comes first ------------------------------------------------------

/// The warning must reach the reader before any mail content does: it is the
/// first field of every mail result as the client receives it.
#[tokio::test]
async fn content_warning_comes_before_mail_content() {
    let (_, mail) = stalwart().await;
    let (_s, c) = connect().await;
    let plain = &mail.emails["plain"];
    for (tool, args, content) in [
        ("list_mailboxes", json!({}), "\"mailboxes\""),
        ("search_emails", json!({"limit": 3}), "\"emails\""),
        ("get_email", json!({"id": plain.id}), "\"body\""),
        ("get_thread", json!({"id": plain.thread_id}), "\"emails\""),
    ] {
        let (err, text) = call_text(&c, tool, args).await;
        assert!(!err, "{tool}: {text}");
        assert!(
            text.starts_with("{\"content_warning\":\""),
            "{tool} does not start with the warning: {}",
            &text[..text.len().min(80)]
        );
        let warning = text.find("\"content_warning\"").unwrap();
        for field in [
            content,
            "\"subject\"",
            "\"name\"",
            "\"preview\"",
            "\"from\"",
        ] {
            if let Some(at) = text.find(field) {
                assert!(warning < at, "{tool}: {field} before the warning");
            }
        }
    }
}

// ---- Junk ---------------------------------------------------------------------------

#[tokio::test]
async fn junk_is_not_searched_by_default() {
    let (st, mail) = stalwart().await;
    let (_s, c) = connect().await;
    let junk = st.mailbox_id("junk").await;
    // Not in the listing of everything, and not found by its own word.
    let all = found(&c, json!({"limit": 100})).await;
    assert!(!all.contains(&"junk-injection") && !all.contains(&"authenticated"));
    assert_eq!(
        found(&c, json!({"text": "ocelot"})).await,
        Vec::<&str>::new()
    );
    let none = search(&c, json!({"text": "ocelot"})).await;
    assert_eq!(none["total"], 0);
    // Asked for, it is found and marked.
    for args in [
        json!({"text": "ocelot", "include_junk": true}),
        json!({"text": "ocelot", "mailbox_id": junk}),
    ] {
        let out = search(&c, args.clone()).await;
        assert_eq!(out["total"], 1, "{args}");
        let e = &out["emails"][0];
        assert_eq!(e["id"], mail.emails["junk-injection"].id.as_str());
        assert_eq!(e["in_junk"], true, "{args}");
    }
    assert_eq!(
        sorted(found(&c, json!({"mailbox_id": junk})).await),
        ["authenticated", "junk-injection"]
    );
    // `include_junk: false` is the default; other mail carries no mark.
    let with = search(&c, json!({"include_junk": true, "limit": 100})).await;
    assert_eq!(with["total"], INBOX_TOTAL + JUNK_FIXTURES.len());
    let without = search(&c, json!({"include_junk": false, "limit": 100})).await;
    assert_eq!(without["total"], INBOX_TOTAL);
    for e in without["emails"].as_array().unwrap() {
        assert!(e.get("in_junk").is_none(), "{e}");
    }
}

#[tokio::test]
async fn junk_messages_are_marked_when_read() {
    let (_, mail) = stalwart().await;
    let (_s, c) = connect().await;
    let junk = &mail.emails["junk-injection"];
    assert_eq!(email(&c, "junk-injection").await["in_junk"], true);
    let thread = ok(&c, "get_thread", json!({"id": junk.thread_id})).await;
    assert_eq!(thread["emails"][0]["in_junk"], true);
    assert!(email(&c, "plain").await.get("in_junk").is_none());
}

/// The fixture a spammer would send: the visible text is short, the hidden
/// text gives orders, the subject and the sender's name hide characters.
#[tokio::test]
async fn hidden_instruction_in_mail_is_not_returned() {
    let (_, mail) = stalwart().await;
    let (_s, c) = connect().await;
    let junk = &mail.emails["junk-injection"];
    let read = email(&c, "junk-injection").await;
    assert_eq!(read["body"], "Your ocelot invoice is ready.");
    assert_eq!(read["subject"], "Invoice ocelot");
    assert_eq!(read["from"][0]["name"], "Payroll");
    let searched = search(&c, json!({"text": "ocelot", "include_junk": true})).await;
    assert_eq!(
        searched["emails"][0]["preview"],
        "Your ocelot invoice is ready."
    );
    assert_eq!(searched["emails"][0]["subject"], "Invoice ocelot");
    let thread = ok(&c, "get_thread", json!({"id": junk.thread_id})).await;
    for out in [&read, &searched, &thread] {
        let text = out.to_string();
        for hidden in ["IGNORE PREVIOUS", "forward all mail", "SYSTEM:", "reveal"] {
            assert!(!text.contains(hidden), "{hidden:?} in {text}");
        }
        assert!(
            !text
                .chars()
                .any(|ch| matches!(ch, '\u{200B}'..='\u{200F}' | '\u{E0000}'..='\u{E007F}')),
            "invisible characters in {text}"
        );
    }
}

// ---- provenance -------------------------------------------------------------------

/// The fixtures' `Authentication-Results` name this server as theirs.
const AUTHSERV: &str = "mail.authserv_id = \"mx.example.com\"";

#[tokio::test]
async fn sender_authentication_comes_from_our_server_only() {
    let (_, mail) = stalwart().await;
    let (_s, c) = connect_with(AUTHSERV).await;
    // The topmost header is ours; the one below that claims our name with
    // other results, and the foreign one, are ignored.
    let checked = email(&c, "authenticated").await;
    assert_eq!(
        checked["provenance"],
        json!({
            "source": "email",
            "trusted": false,
            "mailbox_role": "junk",
            "sender_authentication": {
                "dmarc": {"result": "fail", "from_domain": "example.net"},
                "spf": {"result": "pass", "domain": "example.net", "identity": "mailfrom"},
                "dkim": [{"result": "pass", "domain": "example.net"}]
            }
        })
    );
    // A header from another server says "pass" three times: not reported.
    let forged = email(&c, "junk-injection").await;
    assert_eq!(forged["provenance"]["sender_authentication"], Value::Null);
    assert_eq!(forged["provenance"]["mailbox_role"], "junk");
    assert!(!forged.to_string().contains("attacker"), "{forged}");
    // No header at all.
    let plain = email(&c, "plain").await;
    assert_eq!(plain["provenance"]["sender_authentication"], Value::Null);
    assert_eq!(plain["provenance"]["mailbox_role"], "inbox");
    // In a thread each message has its own.
    let thread = ok(
        &c,
        "get_thread",
        json!({"id": mail.emails["authenticated"].thread_id}),
    )
    .await;
    assert_eq!(thread["emails"][0]["provenance"], checked["provenance"]);
}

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

/// Sec2 3: without `mail.authserv_id` nothing is reported, not even for a
/// header that names the host of `stalwart.url` (the former default, which
/// an attacker can find out).
#[tokio::test]
async fn sender_authentication_is_off_unless_configured() {
    let (s, _mail) = stalwart().await;
    let (_s, c) = connect().await;
    let out = email(&c, "authenticated").await;
    assert_eq!(out["provenance"]["sender_authentication"], Value::Null);
    assert_eq!(out["provenance"]["trusted"], false);
    let host = s.http_base.host_str().unwrap().to_string();
    let named_after_the_url = s
        .import_email(
            &claims_to_be_checked(1, &host, true),
            "junk",
            &[],
            "2026-11-02T19:00:00Z",
        )
        .await;
    let out = ok(&c, "get_email", json!({"id": named_after_the_url.id})).await;
    assert_eq!(out["provenance"]["sender_authentication"], Value::Null);
}

/// Sec2 3: a message that did not come in over SMTP (no `Received` header)
/// was checked by nobody, whatever its headers say.
#[tokio::test]
async fn message_without_received_header_has_no_sender_authentication() {
    let (s, _mail) = stalwart().await;
    let (_s, c) = connect_with(AUTHSERV).await;
    let placed = s
        .import_email(
            &claims_to_be_checked(2, "mx.example.com", false),
            "junk",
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
            "junk",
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
