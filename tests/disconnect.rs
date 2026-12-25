//! A client that closes its connection while its call runs. In 2026-07-28
//! that cancels the call: nothing more is asked of Stalwart, unless the
//! call has begun a change, which is always finished. In the versions
//! before, a disconnect says nothing about the call, and it goes on.
//!
//! The stand-in for Stalwart holds one request of a call until the test
//! lets it go, so a test says at which point the client leaves.

mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::http::{HeaderMap, Method, StatusCode, Uri};
use serde_json::{Value, json};
use support::server::{TestServer, captured_logs, meta_2026, rpc, spawn};
use tokio::sync::Notify;

const NEW: &str = "2026-07-28";
const OLD: &str = "2025-11-25";

/// Discovery and the one calendar, in one answer to every PROPFIND.
const MULTISTATUS: &str = r#"<?xml version="1.0" encoding="utf-8"?><D:multistatus xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav"><D:response><D:href>/p/</D:href><D:propstat><D:prop><D:current-user-principal><D:href>/p/</D:href></D:current-user-principal><C:calendar-home-set><D:href>/home/</D:href></C:calendar-home-set></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response><D:response><D:href>/home/work/</D:href><D:propstat><D:prop><D:resourcetype><D:collection/><C:calendar/></D:resourcetype><D:displayname>Work</D:displayname><C:supported-calendar-component-set><C:comp name="VEVENT"/></C:supported-calendar-component-set></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response></D:multistatus>"#;

#[derive(Default)]
struct StandIn {
    /// What was asked, in order: the first JMAP method of a request, or
    /// the HTTP method.
    asked: Mutex<Vec<String>>,
    /// The next request to hold.
    hold: Mutex<Option<&'static str>>,
    held: Notify,
    release: Notify,
    /// Whether every request is answered with 401.
    rejects_login: Mutex<bool>,
    /// The one calendar object, once it is stored.
    item: Mutex<Option<String>>,
}

impl StandIn {
    fn asked(&self) -> Vec<String> {
        self.asked.lock().unwrap().clone()
    }

    fn count(&self, what: &str) -> usize {
        self.asked().iter().filter(|a| *a == what).count()
    }
}

/// One message, a draft or in the inbox by its id. A submission does not
/// move the draft, so the server has to do it.
fn jmap(name: &str, args: &Value) -> Value {
    match name {
        "Mailbox/get" => json!({"list": [
            {"id": "mi", "name": "Inbox", "role": "inbox"},
            {"id": "md", "name": "Drafts", "role": "drafts"},
            {"id": "ms", "name": "Sent", "role": "sent"},
            {"id": "mt", "name": "Trash", "role": "trash"}
        ]}),
        "Identity/get" => json!({"list": [
            {"id": "ident", "name": "", "email": "alice@example.com"}
        ]}),
        "Email/get" => {
            let id = args["ids"][0].as_str().unwrap();
            let draft = id.starts_with("draft");
            json!({"state": "st1", "notFound": [], "list": [{
                "id": id,
                "threadId": "t",
                "mailboxIds": if draft { json!({"md": true}) } else { json!({"mi": true}) },
                "keywords": if draft { json!({"$draft": true}) } else { json!({}) },
                "from": [{"name": "Alice", "email": "alice@example.com"}],
                "to": [{"name": null, "email": "bob@example.com"}],
                "bodyStructure": {"partId": "1", "type": "text/plain", "subParts": null},
                "textBody": [{"partId": "1", "type": "text/plain"}],
                "bodyValues": {"1": {"value": "Noon?\n", "isTruncated": false}},
                "attachments": [],
                "headers": [
                    {"name": "From", "value": " \"Alice\" <alice@example.com>"},
                    {"name": "To", "value": " <bob@example.com>"},
                    {"name": "Message-ID", "value": " <draft1@example.com>"},
                    {"name": "Date", "value": " Mon, 02 Nov 2026 09:00:00 +0000"}
                ]
            }]})
        }
        "EmailSubmission/set" => json!({"created": {"s": {"id": "sub1"}}}),
        "Email/set" if args["create"].is_object() => json!({"created": {"d": {"id": "draft2"}}}),
        "Email/set" => {
            let ids = args["update"].as_object().unwrap().keys();
            let updated: serde_json::Map<String, Value> =
                ids.map(|id| (id.clone(), Value::Null)).collect();
            json!({"updated": updated})
        }
        other => panic!("unexpected method {other}"),
    }
}

async fn answer(
    state: Arc<StandIn>,
    method: Method,
    uri: Uri,
    body: String,
) -> (StatusCode, HeaderMap, String) {
    let calls = serde_json::from_str::<Value>(&body)
        .ok()
        .and_then(|request| request["methodCalls"].as_array().cloned())
        .unwrap_or_default();
    let what = match calls.first() {
        Some(first) => first[0].as_str().unwrap().to_string(),
        None => method.to_string(),
    };
    state.asked.lock().unwrap().push(what.clone());
    let hold = state.hold.lock().unwrap().take_if(|hold| *hold == what);
    if hold.is_some() {
        state.held.notify_one();
        state.release.notified().await;
    }
    let mut headers = HeaderMap::new();
    if *state.rejects_login.lock().unwrap() {
        return (StatusCode::UNAUTHORIZED, headers, String::new());
    }
    if !calls.is_empty() {
        let responses: Vec<Value> = calls
            .iter()
            .map(|c| json!([c[0], jmap(c[0].as_str().unwrap(), &c[1]), c[2]]))
            .collect();
        let body = json!({"methodResponses": responses}).to_string();
        return (StatusCode::OK, headers, body);
    }
    headers.insert("etag", "\"1\"".parse().unwrap());
    match (method.as_str(), uri.path()) {
        ("GET", "/jmap/session") => {
            let session = json!({
                "capabilities": {},
                "primaryAccounts": {"urn:ietf:params:jmap:mail": "acct"},
                "apiUrl": "/jmap/"
            });
            (StatusCode::OK, headers, session.to_string())
        }
        ("PROPFIND", _) => (StatusCode::MULTI_STATUS, headers, MULTISTATUS.to_string()),
        ("PUT", _) => {
            *state.item.lock().unwrap() = Some(body);
            (StatusCode::CREATED, headers, String::new())
        }
        ("GET", _) => match state.item.lock().unwrap().clone() {
            Some(item) => (StatusCode::OK, headers, item),
            None => (StatusCode::NOT_FOUND, headers, String::new()),
        },
        other => panic!("unexpected request {other:?}"),
    }
}

/// The stand-in, and a stalwart-mcp in front of it whose keys have one
/// write, one deletion and one send a day.
async fn start() -> (Arc<StandIn>, TestServer) {
    let state = Arc::new(StandIn::default());
    let app = axum::Router::new().fallback({
        let state = state.clone();
        move |method: Method, uri: Uri, body: String| answer(state.clone(), method, uri, body)
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let limits = "limits.writes_per_day = 1\nlimits.deletes_per_day = 1\n\
                  mail.send_allowed_recipients = [\"*@example.com\"]\n\
                  mail.send_limit_per_day = 1";
    let server = spawn(&url, "alice@example.com", "x", limits).await;
    (state, server)
}

/// One call of a tool with a key, in a specification version.
struct Call<'a> {
    server: &'a TestServer,
    version: &'static str,
    /// The key and the name the log has for it.
    key: (&'a str, &'static str),
    tool: &'static str,
    args: Value,
}

impl Call<'_> {
    async fn run(&self) -> Value {
        let mut params = json!({"name": self.tool, "arguments": self.args});
        if self.version == NEW {
            params["_meta"] = meta_2026(json!({}));
        }
        let body = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": params});
        let (status, out) = rpc(self.server, Some(self.key.0), Some(self.version), body).await;
        assert_eq!(status, 200, "{out}");
        out["result"].clone()
    }

    /// The outcomes logged for this key and tool so far. No two tests of
    /// this file use the same two.
    fn outcomes(&self) -> Vec<String> {
        let (client, tool) = (
            format!("client=\"{}\"", self.key.1),
            format!("tool=\"{}\"", self.tool),
        );
        captured_logs()
            .lines()
            .filter(|l| l.contains("tool call ") && l.contains(&client) && l.contains(&tool))
            .filter_map(|l| l.split("outcome=\"").nth(1)?.split('"').next())
            .map(String::from)
            .collect()
    }

    /// Runs the call and closes its connection while Stalwart is at the
    /// request `during`, which is answered after that. Returns the outcome
    /// the call is logged with once it has ended.
    async fn left(&self, state: &StandIn, during: &'static str) -> String {
        let before = self.outcomes().len();
        *state.hold.lock().unwrap() = Some(during);
        tokio::select! {
            out = self.run() => panic!("answered before {during}: {out}"),
            _ = state.held.notified() => {}
        }
        // Time for the server to see that the connection is closed.
        tokio::time::sleep(Duration::from_millis(300)).await;
        state.release.notify_one();
        for _ in 0..500 {
            if let Some(outcome) = self.outcomes().get(before) {
                return outcome.clone();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("the call never ended");
    }
}

#[tokio::test]
async fn a_read_asks_nothing_more_once_its_client_has_gone() {
    let (state, server) = start().await;
    let call = Call {
        server: &server,
        version: NEW,
        key: (&server.mail_key, "test-mail-reader"),
        tool: "list_mailboxes",
        args: json!({}),
    };
    assert_eq!(call.left(&state, "GET").await, "cancelled");
    assert_eq!(state.asked(), ["GET"], "the session, and nothing after it");
}

/// The versions before 2026-07-28: "Disconnection SHOULD NOT be
/// interpreted as the client cancelling its request."
#[tokio::test]
async fn before_2026_07_28_a_call_goes_on_without_its_client() {
    let (state, server) = start().await;
    let call = Call {
        server: &server,
        version: OLD,
        key: (&server.mail_only_key, "test-mail-only"),
        tool: "list_mailboxes",
        args: json!({}),
    };
    assert_eq!(call.left(&state, "GET").await, "ok");
    assert_eq!(state.asked(), ["GET", "Mailbox/get"]);
}

#[tokio::test]
async fn an_event_is_not_stored_for_a_client_that_has_gone() {
    let (state, server) = start().await;
    let call = Call {
        server: &server,
        version: NEW,
        key: (&server.key, "test-client"),
        tool: "create_event",
        args: json!({"collection_id": "work", "summary": "Once", "start": "2027-05-03T10:00"}),
    };
    assert_eq!(call.left(&state, "PROPFIND").await, "cancelled");
    assert_eq!(state.count("PUT"), 0);
    // The one write of today is still there. This time the client leaves
    // while the event is stored: the call reads it back all the same.
    assert_eq!(call.left(&state, "PUT").await, "ok");
    assert_eq!(state.asked().last().unwrap(), "GET");
    // That one counted.
    let out = call.run().await;
    assert!(out.to_string().contains("limit_reached"), "{out}");
    assert_eq!(state.count("PUT"), 1);
}

/// The draft is there, so the call is no cancelled one: it is read back,
/// and it counts.
#[tokio::test]
async fn a_draft_that_was_stored_is_read_back_without_the_client() {
    let (state, server) = start().await;
    let call = Call {
        server: &server,
        version: NEW,
        key: (&server.mail_write_key, "test-mail-writer"),
        tool: "create_draft",
        args: json!({"to": [{"email": "bob@example.com"}], "subject": "Lunch", "body": "Noon?"}),
    };
    assert_eq!(call.left(&state, "Email/set").await, "ok");
    assert_eq!(state.asked().last().unwrap(), "Email/get");
    let out = call.run().await;
    assert!(out.to_string().contains("limit_reached"), "{out}");
    assert_eq!(state.count("Email/set"), 1);
}

/// A move to the trash counts as a write and, just before the change, as
/// a deletion: both are given back.
#[tokio::test]
async fn a_move_to_the_trash_that_was_cancelled_is_not_counted() {
    let (state, server) = start().await;
    let call = Call {
        server: &server,
        version: NEW,
        key: (&server.mail_write_key, "test-mail-writer"),
        tool: "organize_email",
        args: json!({"id": "m1", "move_to_trash": true}),
    };
    assert_eq!(call.left(&state, "Email/get").await, "cancelled");
    assert_eq!(state.count("Email/set"), 0);
    let out = call.run().await;
    assert_eq!(out["isError"], false, "{out}");
    assert_eq!(state.count("Email/set"), 1);
}

#[tokio::test]
async fn a_send_is_cancelled_before_the_submission_or_not_at_all() {
    let (state, server) = start().await;
    let call = Call {
        server: &server,
        version: NEW,
        key: (&server.mail_send_key, "test-mail-sender"),
        tool: "send_draft",
        args: json!({"id": "draft1"}),
    };
    // The last request before the submission.
    assert_eq!(call.left(&state, "Identity/get").await, "cancelled");
    assert_eq!(state.count("EmailSubmission/set"), 0);
    // Nothing went out, so the one send of today is still there. Once the
    // submission is on its way the draft is moved to Sent as well: left in
    // Drafts it could be sent again.
    assert_eq!(call.left(&state, "EmailSubmission/set").await, "ok");
    assert_eq!(state.count("EmailSubmission/set"), 1);
    assert_eq!(state.asked().last().unwrap(), "Email/set");
}

/// A request that is on its way is not dropped with its client: a rejected
/// app password has to be noticed, or clients that leave early would make
/// failed logins that no pause follows, and Stalwart bans for those.
#[tokio::test]
async fn a_rejected_password_is_noticed_without_the_client() {
    let (state, server) = start().await;
    let call = Call {
        server: &server,
        version: NEW,
        key: (&server.mail_key, "test-mail-reader"),
        tool: "search_emails",
        args: json!({}),
    };
    *state.rejects_login.lock().unwrap() = true;
    assert_eq!(call.left(&state, "GET").await, "upstream_error");
    let out = call.run().await;
    assert_eq!(out["isError"], true, "{out}");
    assert_eq!(state.asked(), ["GET"], "one failed login, then the pause");
}
