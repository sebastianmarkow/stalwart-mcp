//! The mail tools through an MCP client against stalwart-mcp and a live
//! Stalwart container with fixture messages.

mod support;

use std::collections::HashMap;

use serde_json::{Value, json};
use support::server::{
    McpClient, TestServer, call, call_text, captured_logs, client, fails, jmap_stand_in, ok, spawn,
    unset_fields,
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
    (
        "mjml",
        include_bytes!("fixtures/mail/mjml.eml"),
        &["$seen"],
        "warehouse",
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
    let (s, mail) = stalwart().await;
    let server = spawn(s.http_base.as_str(), &s.user, &mail.password, "").await;
    let c = client(&server, &server.mail_key).await;
    (server, c)
}

const MAIL_TOOLS: &[&str] = &["list_mailboxes", "search_emails", "get_email", "get_thread"];

/// Keys in alphabetical order, for comparing with a documented set.
fn sorted_keys(mut keys: Vec<&String>) -> Vec<&String> {
    keys.sort();
    keys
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
    assert!(inbox.get("parent_id").is_none(), "at the top: {inbox}");
    let keys: Vec<&String> = inbox.as_object().unwrap().keys().collect();
    let keys = sorted_keys(keys);
    assert_eq!(
        keys,
        ["id", "name", "role", "total", "unread"],
        "exactly the documented fields"
    );
}

#[tokio::test]
async fn key_without_mail_is_forbidden() {
    // Refused by name, and nothing reaches Stalwart.
    use std::sync::atomic::Ordering;
    let (url, hits) = stand_in(200).await;
    let server = spawn(&url, "alice@example.com", "x", "").await;
    for key in [&server.read_key, &server.key] {
        let c = client(&server, key).await;
        for tool in MAIL_TOOLS {
            let (err, out) = call(&c, tool, json!({})).await;
            assert!(err, "{out}");
            assert_eq!(out["error"], "not_permitted", "{tool}");
            assert_eq!(out["message"], "this key has no access to mail");
        }
    }
    // The mail key is read-only for calendars: the other level is named.
    let c = client(&server, &server.mail_key).await;
    assert_eq!(
        error_code(&c, "delete_item", json!({"id": "x", "etag": "x"})).await,
        "not_permitted"
    );
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "no request reached Stalwart"
    );
}

#[tokio::test]
async fn calendar_tools_work_with_the_combined_app_password() {
    let (_s, c) = connect().await;
    let out = ok(&c, "list_collections", json!({})).await;
    assert!(out["collections"].as_array().is_some_and(|l| !l.is_empty()));
}

#[tokio::test]
async fn password_without_mail_permissions_is_upstream_auth() {
    let (s, _mail) = stalwart().await;
    // The default app password has the calendar permissions only.
    let server = spawn(s.http_base.as_str(), &s.user, &s.app_password, "").await;
    let c = client(&server, &server.mail_key).await;
    let (err, out) = call(&c, "list_mailboxes", json!({})).await;
    assert!(err, "{out}");
    assert_eq!(out["error"], "upstream_error");
    assert!(!out.to_string().contains(&s.app_password));
    // A missing permission is no failed login: the calendar tools go on.
    ok(&c, "list_collections", json!({})).await;
}

// ---- search_emails ----------------------------------------------------------

/// Fixture names, newest first.
const NEWEST_FIRST: [&str; 9] = [
    "huge",
    "mjml",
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
    let (_, mail) = stalwart().await;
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
            "mailboxes",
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
    assert_eq!(e["mailboxes"], json!(["inbox"]));
    assert_eq!(
        e["from"],
        json!([{"name": "Frank Files", "email": "frank@example.org"}])
    );
    assert_eq!(
        e["to"],
        json!([{"name": "Alice Example", "email": "alice@example.com"}])
    );
    assert_eq!(e["subject"], "Quarterly report");
    assert_eq!(e["received_at"], "2026-11-02T15:00:00+01:00");
    assert!(e["preview"].as_str().unwrap().contains("walrus"));
    assert_eq!(e["unread"], false);
    assert_eq!(e["flagged"], true);
    assert_eq!(e["has_attachment"], true);
    assert!(e["size"].as_u64().unwrap() > 100);
    // Its Reply-To is the sender's own address, written another way, so the
    // row leaves it out. Another address is shown.
    let elsewhere = entry(&c, "html-only").await;
    assert_eq!(
        elsewhere["reply_to"],
        json!([{"name": "Help Desk", "email": "help@example.org"}])
    );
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
        found(&c, json!({"mailbox": inbox, "unread": true})).await,
        ["html-only", "plain"]
    );
    assert_eq!(
        found(&c, json!({"mailbox": inbox, "unread": false}))
            .await
            .len(),
        INBOX_TOTAL - 2
    );
    let drafts = st.mailbox_id("drafts").await;
    assert_eq!(
        found(&c, json!({"mailbox": drafts})).await,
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

/// What the description of search_emails says of how words are matched:
/// Stalwart does it, so a version that does it otherwise fails here.
#[tokio::test]
async fn words_are_matched_as_the_description_says() {
    let (_s, c) = connect().await;
    let none: [&str; 0] = [];
    for (args, expected) in [
        // Whole words, whatever their case and order, and all of them.
        (json!({"from": "FRANK"}), &["attachment"][..]),
        (json!({"from": "fran"}), &none),
        (json!({"from": "files frank"}), &["attachment"]),
        (json!({"from": "frank carol"}), &none),
        (json!({"to": "alic", "subject": "quarterly"}), &none),
        (json!({"subject": "report quarterly"}), &["attachment"]),
        // The start of a word, with a `*`.
        (json!({"from": "fran*"}), &["attachment"]),
        (json!({"subject": "quart*"}), &["attachment"]),
        (json!({"text": "walr*"}), &["attachment"]),
        (json!({"from": "*rank"}), &none),
        // In quotes, in this order.
        (json!({"subject": "\"quarterly report\""}), &["attachment"]),
        (json!({"subject": "\"report quarterly\""}), &none),
        // Other forms of a word in text and subject, not in from.
        (json!({"subject": "reports"}), &["attachment"]),
        (json!({"text": "walrus reports"}), &["attachment"]),
        (json!({"from": "file"}), &none),
        // An address by its words: this one is none of frank@example.org.
        (json!({"from": "org@frank.example"}), &["attachment"]),
        // Not covered by text: the names of attachments.
        (json!({"text": "report.pdf"}), &none),
    ] {
        assert_eq!(found(&c, args.clone()).await, expected, "{args}");
    }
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
            "mjml",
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
async fn unknown_mailbox_id_is_not_found() {
    let (_s, c) = connect().await;
    assert_eq!(
        error_code(&c, "search_emails", json!({"mailbox": "zzzzzzzz"})).await,
        "not_found"
    );
}

/// A role names a mailbox as its id does; naming junk searches Junk.
#[tokio::test]
async fn a_mailbox_is_searched_by_its_role() {
    let (st, _) = stalwart().await;
    let (_s, c) = connect().await;
    let inbox = st.mailbox_id("inbox").await;
    assert_eq!(
        search(&c, json!({"mailbox": "inbox", "limit": 1})).await,
        search(&c, json!({"mailbox": inbox, "limit": 1})).await
    );
    assert_eq!(found(&c, json!({"mailbox": "inbox"})).await, NEWEST_FIRST);
    for role in ["sent", "drafts", "trash"] {
        let out = search(&c, json!({"mailbox": role})).await;
        assert_eq!(out["total"], 0, "{role}: {out}");
    }
    let junk = search(&c, json!({"mailbox": "junk", "text": "ocelot"})).await;
    assert_eq!(junk["total"], 1);
    assert_eq!(junk["emails"][0]["in_junk"], true);
    // This account has no archive.
    let out = fails(&c, "search_emails", json!({"mailbox": "archive"})).await;
    assert_eq!(out["error"], "invalid_argument", "{out}");
    assert!(out["message"].as_str().unwrap().contains("role archive"));
    // Its display name does not name a mailbox.
    let boxes = ok(&c, "list_mailboxes", json!({})).await;
    let sent = boxes["mailboxes"].as_array().unwrap().iter();
    let sent = sent.clone().find(|m| m["role"] == "sent").unwrap();
    fails(&c, "search_emails", json!({"mailbox": sent["name"]})).await;
    // The name of the argument up to 0.5.0.
    let out = fails(&c, "search_emails", json!({"mailbox_id": inbox})).await;
    assert_eq!(out["error"], "invalid_argument", "{out}");
}

#[tokio::test]
async fn a_search_without_previews_differs_in_nothing_else() {
    let (_s, c) = connect().await;
    let mut with = search(&c, json!({"preview": true})).await;
    assert_eq!(with, search(&c, json!({})).await, "the default");
    let without = search(&c, json!({"preview": false})).await;
    for row in with["emails"].as_array_mut().unwrap() {
        row.as_object_mut().unwrap().remove("preview").unwrap();
    }
    assert_eq!(without, with);
}

/// A search goes by the mailboxes as they are now, not as they were when the
/// server last read them: a role names the mailbox that has it, and the
/// default search leaves out the Junk there is.
#[tokio::test]
async fn a_search_goes_by_the_mailboxes_as_they_are_now() {
    use std::sync::{Arc, Mutex};
    // Each mailbox holds one message, `in-<its id>`.
    let boxes = Arc::new(Mutex::new(json!([])));
    let set = |list: &[(&str, Option<&str>)]| {
        let list = list
            .iter()
            .map(|(id, role)| json!({"id": id, "role": role, "name": id.to_uppercase()}));
        *boxes.lock().unwrap() = list.collect();
    };
    let stalwart = boxes.clone();
    let url = jmap_stand_in(move |method, args| {
        let boxes = stalwart.lock().unwrap().clone();
        match method {
            "Mailbox/get" => json!({"list": boxes}),
            "Email/query" => {
                let condition = &args["filter"]["conditions"][0];
                let left_out = condition["inMailboxOtherThan"].as_array();
                let ids: Vec<String> = boxes
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|b| &b["id"])
                    .filter(|id| condition.get("inMailbox").is_none_or(|only| only == *id))
                    .filter(|id| left_out.is_none_or(|out| !out.contains(id)))
                    .map(|id| format!("in-{}", id.as_str().unwrap()))
                    .collect();
                json!({"ids": ids, "total": ids.len()})
            }
            "Email/get" => {
                let ids = args["ids"].as_array().unwrap().iter();
                let list: Vec<Value> = ids
                    .map(|id| {
                        let mailbox = id.as_str().unwrap().strip_prefix("in-").unwrap();
                        json!({"id": id, "mailboxIds": {mailbox: true}})
                    })
                    .collect();
                json!({"list": list})
            }
            other => panic!("unexpected method {other}"),
        }
    })
    .await;
    let server = spawn(&url, "alice@example.com", "x", "").await;
    let c = client(&server, &server.mail_key).await;
    let rows = async |args: Value| -> Vec<(String, Value)> {
        let out = search(&c, args).await;
        let rows = out["emails"].as_array().unwrap().iter();
        rows.map(|r| {
            (
                r["id"].as_str().unwrap().to_string(),
                r["mailboxes"][0].clone(),
            )
        })
        .collect()
    };
    let row = |id: &str, mailbox: &str| (id.to_string(), json!(mailbox));

    set(&[("h", Some("archive")), ("n", None), ("j", Some("junk"))]);
    let archive = json!({"mailbox": "archive"});
    assert_eq!(rows(archive.clone()).await, [row("in-h", "archive")]);
    // The role moves to another mailbox.
    set(&[("h", None), ("n", Some("archive")), ("j", Some("junk"))]);
    assert_eq!(rows(archive.clone()).await, [row("in-n", "archive")]);
    assert_eq!(rows(json!({"mailbox": "h"})).await, [row("in-h", "h")]);
    // The one that had it is deleted, and Junk is made anew.
    set(&[("n", Some("archive")), ("k", Some("junk"))]);
    assert_eq!(rows(archive.clone()).await, [row("in-n", "archive")]);
    assert_eq!(
        rows(json!({"mailbox": "junk"})).await,
        [row("in-k", "junk")]
    );
    assert_eq!(rows(json!({})).await, [row("in-n", "archive")]);
    let gone = fails(&c, "search_emails", json!({"mailbox": "h"})).await;
    assert_eq!(gone["error"], "not_found", "{gone}");
    assert!(
        gone["message"].as_str().unwrap().starts_with("mailbox: "),
        "{gone}"
    );
    // No mailbox has the role any more.
    set(&[("n", None)]);
    let none = fails(&c, "search_emails", archive).await;
    assert_eq!(none["error"], "invalid_argument", "{none}");
}

/// Local times as in list_events: with the offset of the server's zone,
/// which is named once, at the top.
#[tokio::test]
async fn received_at_is_local_and_the_zone_is_named_once() {
    let (_, mail) = stalwart().await;
    let (_s, c) = connect().await;
    let reply = &mail.emails["reply-2"];
    let search = search(&c, json!({})).await;
    let email = email(&c, "reply-2").await;
    let thread = ok(&c, "get_thread", json!({"id": reply.thread_id})).await;
    for out in [&search, &email, &thread] {
        assert_eq!(out["time_zone"], "Europe/Berlin", "{out}");
        assert_eq!(out.to_string().matches("time_zone").count(), 1, "{out}");
    }
    let rows = [&search["emails"], &thread["emails"]];
    for row in rows.into_iter().flat_map(|l| l.as_array().unwrap()) {
        let received = row["received_at"].as_str().unwrap();
        assert!(received.ends_with("+01:00"), "{received}");
        if row["id"] == reply.id.as_str() {
            assert_eq!(row["received_at"], email["received_at"]);
        }
    }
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
        "mailbox_role": "inbox",
        "id": mail.emails["plain"].id,
        "thread_id": mail.emails["plain"].thread_id,
        "mailbox_ids": [st.mailbox_id("inbox").await],
        "from": [{"name": "Carol Sender", "email": "carol@example.net"}],
        "to": [{"name": "Alice Example", "email": "alice@example.com"}],
        "subject": "Airship schedule",
        "sent_at": "2026-11-02T09:00:00Z",
        "received_at": "2026-11-02T10:00:00+01:00",
        "unread": true,
        "flagged": false,
        "body": "Hello Alice,\n\nthe zeppelin leaves at nine. Bring the tickets.\n\nCarol\n",
        "body_source": "plain",
        "body_truncated": false,
        "content_warning": warning,
        "time_zone": "Europe/Berlin",
    });
    expected["size"] = out["size"].clone();
    assert!(out["size"].as_u64().unwrap() > 100);
    assert_eq!(out, expected);
}

#[tokio::test]
async fn reply_has_cc() {
    let (_s, c) = connect().await;
    let out = email(&c, "reply-2").await;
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
    assert!(out.get("attachments").is_none(), "{out}");
    // The preview of a search comes from the same side.
    let found = search(&c, json!({"subject": "Two versions"})).await;
    let preview = found["emails"][0]["preview"].as_str().unwrap();
    assert!(preview.contains("htmlside"), "{preview}");
}

#[tokio::test]
async fn html_only_message_is_text() {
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

/// A mail made with MJML, as many newsletters and shop mails are: every
/// column is a `font-size:0px` element, with a size of its own on the text.
#[tokio::test]
async fn text_inside_zero_size_layout_is_read() {
    let (_s, c) = connect().await;
    let out = email(&c, "mjml").await;
    let body = out["body"].as_str().expect("a body");
    for shown in [
        "Your parcel is on its way",
        "Order 4711 leaves our warehouse today.",
        "Track the parcel",
        "Teapot, blue",
        "Questions? Just reply to this mail.",
    ] {
        assert!(body.contains(shown), "{shown}: {body}");
    }
    // Its preview line is hidden with `display:none`.
    assert!(!body.contains("Order 4711 is on its way"), "{body}");
    let found = search(&c, json!({"text": "warehouse"})).await;
    let preview = found["emails"][0]["preview"].as_str().expect("a preview");
    assert!(preview.contains("Your parcel"), "{preview}");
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
    let (_, mail) = stalwart().await;
    let (_s, c) = connect().await;
    let id = &mail.emails["huge"].id;
    let out = ok(&c, "get_email", json!({"id": id})).await;
    let body = out["body"].as_str().unwrap();
    assert_eq!(body.chars().count(), 30_000);
    assert!(body.starts_with("The humong"), "{}", &body[..40]);
    assert_eq!(out["body_truncated"], true);
    assert_eq!(out["body_source"], "plain");
    // How much is returned is the server's to say.
    let out = fails(&c, "get_email", json!({"id": id, "max_body_chars": 80_000})).await;
    assert_eq!(out["error"], "invalid_argument");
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

/// The error says which argument did not fit and where one that does comes
/// from.
#[tokio::test]
async fn an_id_that_is_none_is_named_with_where_to_get_one() {
    let (_, mail) = stalwart().await;
    let (_s, c) = connect().await;
    let email = mail.emails["attachment"].id.as_str();
    for (tool, args, code, argument, says) in [
        // A message's id for a thread's, and one that never was.
        (
            "get_thread",
            json!({"id": email}),
            "not_found",
            "id",
            "thread_id",
        ),
        (
            "get_thread",
            json!({"id": "zzzzzzzz"}),
            "not_found",
            "id",
            "thread_id",
        ),
        (
            "get_email",
            json!({"id": "zzzzzzzz"}),
            "not_found",
            "id",
            "search_emails",
        ),
        (
            "get_email",
            json!({"id": "a b"}),
            "invalid_argument",
            "id",
            "search_emails",
        ),
        // The name of a mailbox, which may have the form of an id.
        (
            "search_emails",
            json!({"mailbox": "Receipts"}),
            "not_found",
            "mailbox",
            "list_mailboxes",
        ),
        (
            "search_emails",
            json!({"mailbox": "Sent Items"}),
            "invalid_argument",
            "mailbox",
            "list_mailboxes",
        ),
    ] {
        let out = fails(&c, tool, args).await;
        assert_eq!(out["error"], code, "{tool}: {out}");
        let message = out["message"].as_str().unwrap();
        assert!(
            message.starts_with(&format!("{argument}: ")),
            "{tool}: {message}"
        );
        assert!(message.contains(says), "{tool}: {message}");
    }
}

#[tokio::test]
async fn malformed_id_is_invalid_id() {
    let (_s, c) = connect().await;
    for id in ["../x", "a/b", "", "a b"] {
        assert_eq!(
            error_code(&c, "get_email", json!({"id": id})).await,
            "invalid_argument",
            "{id:?}"
        );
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
        [
            "content_warning",
            "emails",
            "id",
            "time_zone",
            "total",
            "truncated"
        ]
    );
    // Each message is rendered as get_email renders it, but for the
    // history a later message quotes at its end: the thread holds that
    // already, so it is left out and the message says so. The warning and
    // the zone stand above the messages.
    let single = async |name| {
        let mut single = email(&c, name).await;
        let fields = single.as_object_mut().unwrap();
        for once in ["content_warning", "time_zone"] {
            fields.remove(once).unwrap();
        }
        single
    };
    assert_eq!(out["emails"][0], single("plain").await);
    let mut single = single("reply-1").await;
    assert_eq!(
        single["body"],
        "Thanks, I will bring marmalade as well.\n\n> the zeppelin leaves at nine.\n"
    );
    single["body"] = json!("Thanks, I will bring marmalade as well.\n");
    single["quoted_trimmed"] = json!(true);
    let trimmed = &out["emails"][1];
    assert_eq!(trimmed["quoted_trimmed"], true);
    let fields = |v: &Value| {
        sorted_keys(v.as_object().unwrap().keys().collect())
            .into_iter()
            .map(|k| (k.clone(), v[k].clone()))
            .collect::<Vec<_>>()
    };
    assert_eq!(fields(trimmed), fields(&single));
    assert!(out["emails"][2].get("quoted_trimmed").is_none());
    assert!(
        out["emails"][2]["body"]
            .as_str()
            .unwrap()
            .contains("periscope")
    );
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
            "invalid_argument"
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
            "mailbox": inbox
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
        calls.push(call(&c, "get_email", json!({"id": huge.id})));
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
    // Named, the Junk mailbox is searched, and what is found is marked.
    let out = search(&c, json!({"text": "ocelot", "mailbox": junk})).await;
    assert_eq!(out["total"], 1);
    let e = &out["emails"][0];
    assert_eq!(e["id"], mail.emails["junk-injection"].id.as_str());
    assert_eq!(e["in_junk"], true);
    assert_eq!(
        sorted(found(&c, json!({"mailbox": junk})).await),
        ["authenticated", "junk-injection"]
    );
    // Other mail carries no mark, and there is no switch for Junk.
    let without = search(&c, json!({"limit": 100})).await;
    assert_eq!(without["total"], INBOX_TOTAL);
    for e in without["emails"].as_array().unwrap() {
        assert!(e.get("in_junk").is_none(), "{e}");
    }
    let out = fails(&c, "search_emails", json!({"include_junk": true})).await;
    assert_eq!(out["error"], "invalid_argument");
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
    let (st, _) = stalwart().await;
    let in_junk = json!({"text": "ocelot", "mailbox": st.mailbox_id("junk").await});
    let searched = search(&c, in_junk).await;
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

// ---- mailbox_role -----------------------------------------------------------------

/// What a message's headers say about who sent it is not passed on: a
/// message with `Authentication-Results` headers says where it is filed,
/// as any other does, and no more.
#[tokio::test]
async fn a_message_says_where_it_is_filed() {
    let (_, mail) = stalwart().await;
    let (_s, c) = connect().await;
    let checked = email(&c, "authenticated").await;
    assert_eq!(checked["mailbox_role"], "junk");
    assert!(checked.get("provenance").is_none());
    let forged = email(&c, "junk-injection").await;
    assert_eq!(forged["mailbox_role"], "junk");
    assert!(!forged.to_string().contains("attacker"), "{forged}");
    let plain = email(&c, "plain").await;
    assert_eq!(plain["mailbox_role"], "inbox");
    // In a thread each message has its own.
    let thread = ok(
        &c,
        "get_thread",
        json!({"id": mail.emails["authenticated"].thread_id}),
    )
    .await;
    assert_eq!(thread["emails"][0]["mailbox_role"], "junk");
}

/// Absent means unset, in mail too: no result has a null, an empty string,
/// an empty list or an empty object, and what is set is still there.
#[tokio::test]
async fn mail_results_leave_out_what_is_unset() {
    let (_s, c) = connect().await;
    let boxes = ok(&c, "list_mailboxes", json!({})).await;
    let found = search(&c, json!({})).await;
    let plain = email(&c, "plain").await;
    let reply = email(&c, "reply-2").await;
    let thread = ok(&c, "get_thread", json!({"id": reply["thread_id"]})).await;
    for out in [&boxes, &found, &plain, &reply, &thread] {
        assert_eq!(unset_fields(out), [""; 0], "{out}");
    }
    // A message without Cc has no cc; one with Cc has it.
    assert!(plain.get("cc").is_none() && plain.get("bcc").is_none());
    assert!(plain.get("attachments").is_none(), "{plain}");
    assert!(reply["cc"].as_array().is_some_and(|cc| !cc.is_empty()));
    // The flags and counts stay, set or not.
    assert_eq!(plain["flagged"], false);
    assert_eq!(plain["body_truncated"], false);
    assert_eq!(found["offset"], 0);
    assert_eq!(found["truncated"], false);
    // A search that finds nothing still has its list.
    let none = search(&c, json!({"text": "nothing-says-this-word"})).await;
    assert_eq!(none["emails"], json!([]));
    assert_eq!(none["total"], 0);
}
