//! What needs a stand-in for Stalwart: an answer that is lost on the way,
//! which the real one does not do on demand, and a count of the requests
//! that reach it.
//!
//! A create whose answer is lost: Stalwart stores the new item and answers
//! 503, the transport sends the request again and gets 412, because the
//! name is now taken, by the item itself. The create must end with that
//! one item, not with a second copy under another name.
//!
//! An id of absurd length: refused, and nothing is asked of Stalwart.
//!
//! An account without a collection for tasks: a new task has nowhere to go.

mod support;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::http::{HeaderMap, Method, StatusCode, Uri};
use serde_json::json;
use support::server::{client, fails, ok, spawn};

/// Discovery and the one calendar, in one answer to every PROPFIND.
const MULTISTATUS: &str = r#"<?xml version="1.0" encoding="utf-8"?><D:multistatus xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav"><D:response><D:href>/p/</D:href><D:propstat><D:prop><D:current-user-principal><D:href>/p/</D:href></D:current-user-principal><C:calendar-home-set><D:href>/home/</D:href></C:calendar-home-set></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response><D:response><D:href>/home/work/</D:href><D:propstat><D:prop><D:resourcetype><D:collection/><C:calendar/></D:resourcetype><D:displayname>Work</D:displayname><C:supported-calendar-component-set><C:comp name="VEVENT"/></C:supported-calendar-component-set></D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response></D:multistatus>"#;

#[derive(Default)]
struct State {
    /// What is stored, by path.
    items: Mutex<BTreeMap<String, String>>,
    puts: AtomicUsize,
    requests: AtomicUsize,
    /// The next PUT that stores something is answered with 503.
    lose_an_answer: AtomicBool,
    /// What a PUT stores is gone again before anyone reads it.
    items_vanish: AtomicBool,
    /// Every request is answered with 404.
    nothing_there: AtomicBool,
}

async fn answer(
    state: Arc<State>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: String,
) -> (StatusCode, HeaderMap, String) {
    let path = uri.path().to_string();
    state.requests.fetch_add(1, Ordering::SeqCst);
    let mut out = HeaderMap::new();
    if state.nothing_there.load(Ordering::SeqCst) {
        return (StatusCode::NOT_FOUND, out, String::new());
    }
    let mut items = state.items.lock().unwrap();
    match method.as_str() {
        "PROPFIND" => (StatusCode::MULTI_STATUS, out, MULTISTATUS.to_string()),
        "PUT" => {
            state.puts.fetch_add(1, Ordering::SeqCst);
            if headers.contains_key("if-none-match") && items.contains_key(&path) {
                return (StatusCode::PRECONDITION_FAILED, out, String::new());
            }
            if !state.items_vanish.load(Ordering::SeqCst) {
                items.insert(path, body);
            }
            if state.lose_an_answer.swap(false, Ordering::SeqCst) {
                out.insert("retry-after", "0".parse().unwrap());
                return (StatusCode::SERVICE_UNAVAILABLE, out, String::new());
            }
            out.insert("etag", "\"1\"".parse().unwrap());
            (StatusCode::CREATED, out, String::new())
        }
        "GET" => match items.get(&path) {
            Some(text) => {
                out.insert("etag", "\"1\"".parse().unwrap());
                (StatusCode::OK, out, text.clone())
            }
            None => (StatusCode::NOT_FOUND, out, String::new()),
        },
        _ => (StatusCode::METHOD_NOT_ALLOWED, out, String::new()),
    }
}

async fn stand_in() -> (Arc<State>, String) {
    let state = Arc::new(State::default());
    let app = axum::Router::new().fallback({
        let state = state.clone();
        move |method: Method, uri: Uri, headers: HeaderMap, body: String| {
            answer(state.clone(), method, uri, headers, body)
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (state, format!("http://{addr}/"))
}

#[tokio::test]
async fn a_create_whose_answer_was_lost_leaves_one_item() {
    let (state, url) = stand_in().await;
    let server = spawn(&url, "alice@example.com", "unused", "").await;
    let c = client(&server, &server.key).await;
    let args = json!({"collection_id": "work", "summary": "Once", "start": "2027-05-03T10:00"});

    // The answer to the first PUT is lost; the item is there.
    state.lose_an_answer.store(true, Ordering::SeqCst);
    let created = ok(&c, "create_event", args.clone()).await;
    assert_eq!(state.puts.load(Ordering::SeqCst), 2, "sent, and sent again");
    {
        let items = state.items.lock().unwrap();
        let paths: Vec<&String> = items.keys().collect();
        assert_eq!(paths.len(), 1, "one item, not a copy: {paths:?}");
        let name = paths[0]
            .strip_prefix("/home/work/")
            .and_then(|n| n.strip_suffix(".ics"))
            .unwrap();
        assert_eq!(created["id"], format!("work/{name}"));
        assert_eq!(created["summary"], "Once");
    }

    // A name taken by another item is still not this create's own: with
    // every name taken by something else, nothing is stored or claimed.
    let (state, url) = stand_in().await;
    let other = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//test//EN\r\nBEGIN:VEVENT\r\n\
        UID:somebody-elses\r\nDTSTAMP:20261201T000000Z\r\nDTSTART:20270401T090000Z\r\n\
        DTEND:20270401T100000Z\r\nSUMMARY:Was here first\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    state
        .items
        .lock()
        .unwrap()
        .insert("/home/work/Taken0000001.ics".into(), other.into());
    let server = support::server::spawn_with(
        &url,
        "alice@example.com",
        "unused",
        "",
        Default::default(),
        |ctx| ctx.with_names(|| "Taken0000001".to_string()),
    )
    .await;
    let c = client(&server, &server.key).await;
    let out = fails(&c, "create_event", args).await;
    assert_eq!(out["error"], "upstream_error", "{out}");
    let items = state.items.lock().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items["/home/work/Taken0000001.ics"], other);
}

/// A new event that is gone before it is read back was created all the
/// same: the error does not say that the collection is not there.
#[tokio::test]
async fn a_created_event_that_vanished_is_no_unknown_collection() {
    let (state, url) = stand_in().await;
    let server = spawn(&url, "alice@example.com", "unused", "").await;
    let c = client(&server, &server.key).await;
    state.items_vanish.store(true, Ordering::SeqCst);
    let args = json!({"collection_id": "work", "summary": "Once", "start": "2027-05-03T10:00"});
    let out = fails(&c, "create_event", args).await;
    assert_eq!(state.puts.load(Ordering::SeqCst), 1);
    assert_eq!(out["error"], "upstream_error", "{out}");
}

/// An error does not blame an argument the call did not give.
#[tokio::test]
async fn an_argument_left_out_is_not_blamed() {
    let (state, url) = stand_in().await;
    let server = spawn(&url, "alice@example.com", "unused", "").await;
    let c = client(&server, &server.key).await;
    ok(&c, "list_collections", json!({})).await;
    state.nothing_there.store(true, Ordering::SeqCst);
    let range = json!({"from": "2027-05-01", "to": "2027-05-02"});
    let event = json!({"summary": "Once", "start": "2027-05-03T10:00"});
    for (tool, mut args, argument, id) in [
        ("list_events", range, "collection_ids", json!(["work"])),
        ("list_tasks", json!({}), "collection_ids", json!(["work"])),
        ("create_event", event, "collection_id", json!("work")),
    ] {
        for (given, blamed) in [(json!(null), false), (id, true)] {
            args[argument] = given;
            let out = fails(&c, tool, args.clone()).await;
            assert_eq!(out["error"], "not_found", "{tool}: {out}");
            let message = out["message"].as_str().unwrap();
            assert_eq!(message.contains(argument), blamed, "{tool}: {message}");
        }
    }
}

/// An id longer than any name is refused as it is, before anything is
/// asked of Stalwart for it.
#[tokio::test]
async fn an_id_of_absurd_length_is_refused_without_a_request() {
    let (state, url) = stand_in().await;
    let server = spawn(&url, "alice@example.com", "unused", "").await;
    let c = client(&server, &server.key).await;
    // Connected, and the collections read once.
    ok(&c, "list_collections", json!({})).await;
    let long = format!("work/{}", "a".repeat(200_000));
    let long_collection = "w".repeat(200_000);
    let just_over = format!("work/{}", "a".repeat(1020));
    for id in [&long, &long_collection, &just_over] {
        let before = state.requests.load(Ordering::SeqCst);
        for (tool, args) in [
            ("get_item", json!({"id": id})),
            ("delete_item", json!({"id": id, "etag": "\"1\""})),
            (
                "update_event",
                json!({"id": id, "etag": "\"1\"", "summary": "x"}),
            ),
        ] {
            let out = fails(&c, tool, args).await;
            assert_eq!(out["error"], "invalid_argument", "{tool}");
            assert!(out.to_string().len() < 300, "the id is not echoed");
        }
        assert_eq!(
            state.requests.load(Ordering::SeqCst),
            before,
            "{} bytes reached Stalwart",
            id.len()
        );
    }
    // A long name that is still a name is asked for.
    let longest = format!("work/{}", "a".repeat(1019));
    let before = state.requests.load(Ordering::SeqCst);
    let out = fails(&c, "get_item", json!({"id": longest})).await;
    assert_eq!(out["error"], "not_found", "{out}");
    assert_eq!(state.requests.load(Ordering::SeqCst), before + 1);
}

#[tokio::test]
async fn a_task_without_any_task_collection_is_told_so() {
    let (_state, url) = stand_in().await;
    let server = spawn(&url, "alice@example.com", "unused", "").await;
    let c = client(&server, &server.key).await;
    let out = fails(&c, "create_task", json!({"summary": "Water the plants"})).await;
    assert_eq!(out["error"], "invalid_argument");
    let msg = out["message"].as_str().unwrap();
    assert!(msg.contains("no collection holds tasks"), "{msg}");
    assert!(!msg.contains("pass collection_id"), "{msg}");
}
