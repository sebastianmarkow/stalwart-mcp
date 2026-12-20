//! The write path against a live Stalwart 1.3.1 (its own container).

mod support;

use serde_json::{Value, json};
use stalwart_mcp::caldav::{CalDav, Precondition};
use stalwart_mcp::config::{Secret, StalwartConfig};
use stalwart_mcp::error::ToolError;
use support::server::{McpClient, TestServer, call, client, spawn};
use support::stalwart::{Creds, TestStalwart, shared};

async fn dav(s: &TestStalwart) -> CalDav {
    let cfg = StalwartConfig {
        url: s.http_base.clone(),
        username: s.user.clone(),
        password: Secret::new(s.app_password.clone()),
    };
    CalDav::connect(&cfg).await.expect("connect")
}

fn ics(uid: &str, summary: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//test//EN\r\nBEGIN:VEVENT\r\nUID:{uid}\r\nDTSTAMP:20261201T000000Z\r\nDTSTART:20270401T090000Z\r\nDTEND:20270401T100000Z\r\nSUMMARY:{summary}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
    )
}

#[tokio::test]
async fn put_new_returns_etag() {
    let s = shared().await;
    let d = dav(s).await;
    let href = format!("{}default/put-new.ics", d.home());
    let etag = d
        .put(&href, &ics("put-new", "a"), Precondition::IfNoneMatch)
        .await
        .unwrap();
    assert!(!etag.is_empty());
    assert_eq!(d.get(&href).await.unwrap().etag, etag);
}

#[tokio::test]
async fn put_existing_with_if_none_match_conflicts() {
    let s = shared().await;
    let d = dav(s).await;
    let href = format!("{}default/put-twice.ics", d.home());
    d.put(&href, &ics("put-twice", "a"), Precondition::IfNoneMatch)
        .await
        .unwrap();
    let again = d
        .put(&href, &ics("put-twice", "b"), Precondition::IfNoneMatch)
        .await;
    assert_eq!(again, Err(ToolError::Conflict));
}

#[tokio::test]
async fn put_with_stale_etag_conflicts() {
    let s = shared().await;
    let d = dav(s).await;
    let href = format!("{}default/put-stale.ics", d.home());
    let etag = d
        .put(&href, &ics("put-stale", "a"), Precondition::IfNoneMatch)
        .await
        .unwrap();
    let newer = d
        .put(
            &href,
            &ics("put-stale", "b"),
            Precondition::IfMatch(etag.clone()),
        )
        .await
        .unwrap();
    assert_ne!(newer, etag);
    let stale = d
        .put(&href, &ics("put-stale", "c"), Precondition::IfMatch(etag))
        .await;
    assert_eq!(stale, Err(ToolError::Conflict));
    assert!(
        d.get(&href).await.unwrap().ical.contains("SUMMARY:b"),
        "stale write did not land"
    );
}

#[tokio::test]
async fn delete_with_stale_etag_conflicts() {
    let s = shared().await;
    let d = dav(s).await;
    let href = format!("{}default/del-stale.ics", d.home());
    d.put(&href, &ics("del-stale", "a"), Precondition::IfNoneMatch)
        .await
        .unwrap();
    assert_eq!(
        d.delete(&href, "\"not-the-etag\"").await,
        Err(ToolError::Conflict)
    );
    assert!(d.get(&href).await.is_ok(), "still there");
}

#[tokio::test]
async fn delete_then_get_is_not_found() {
    let s = shared().await;
    let d = dav(s).await;
    let href = format!("{}default/del-ok.ics", d.home());
    let etag = d
        .put(&href, &ics("del-ok", "a"), Precondition::IfNoneMatch)
        .await
        .unwrap();
    d.delete(&href, &etag).await.unwrap();
    assert_eq!(d.get(&href).await.err(), Some(ToolError::NotFound));
}

// ---- tools ----------------------------------------------------------------

static COLLECTIONS: tokio::sync::OnceCell<()> = tokio::sync::OnceCell::const_new();

/// `default/` (Stalwart's, events and tasks), `chores/` (tasks only) and
/// `work/` (events only).
async fn stalwart() -> &'static TestStalwart {
    let s = shared().await;
    COLLECTIONS
        .get_or_init(|| async {
            for (dir, name, comp) in [("chores", "Chores", "VTODO"), ("work", "Work", "VEVENT")] {
                let body = format!(
                    r#"<?xml version="1.0"?><C:mkcalendar xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav"><D:set><D:prop><D:displayname>{name}</D:displayname><C:supported-calendar-component-set><C:comp name="{comp}"/></C:supported-calendar-component-set></D:prop></D:set></C:mkcalendar>"#
                );
                let path = format!("{}{dir}/", s.calendar_home());
                let (status, _, _) = s.raw(Creds::Account, "MKCALENDAR", &path, Some(&body), &[]).await;
                assert_eq!(status, 201, "MKCALENDAR {dir}");
            }
        })
        .await;
    s
}

async fn connect_with(extra_toml: &str) -> (TestServer, McpClient) {
    let s = stalwart().await;
    let server = spawn(s.http_base.as_str(), &s.user, &s.app_password, extra_toml).await;
    let c = client(&server, &server.key).await;
    (server, c)
}

async fn connect() -> (TestServer, McpClient) {
    connect_with("").await
}

async fn collection_id(c: &McpClient, name: &str) -> String {
    let (_, out) = call(c, "list_collections", json!({})).await;
    out["collections"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["name"] == name)
        .unwrap_or_else(|| panic!("no collection {name}: {out}"))["id"]
        .as_str()
        .unwrap()
        .to_string()
}

async fn ok(c: &McpClient, tool: &str, args: Value) -> Value {
    let (err, out) = call(c, tool, args).await;
    assert!(!err, "{tool}: {out}");
    out
}

#[tokio::test]
async fn create_event_then_list_and_get() {
    let (_s, c) = connect().await;
    let work = collection_id(&c, "Work").await;
    let created = ok(
        &c,
        "create_event",
        json!({
            "collection_id": work, "summary": "Design review", "start": "2027-02-01T14:00",
            "duration_minutes": 45, "location": "Room 2", "alarms": [10]
        }),
    )
    .await;
    assert_eq!(created["summary"], "Design review");
    assert_eq!(created["start"], "2027-02-01T14:00:00+01:00");
    assert_eq!(created["end"], "2027-02-01T14:45:00+01:00");
    assert_eq!(created["collection_name"], "Work");
    assert_eq!(created["existing"], false);
    assert_eq!(
        created["alarms"],
        json!([{"action": "display", "trigger": "-PT10M"}])
    );
    let listed = ok(
        &c,
        "list_events",
        json!({"from": "2027-02-01", "to": "2027-02-02"}),
    )
    .await;
    let e = listed["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["summary"] == "Design review")
        .expect("listed");
    assert_eq!(e["id"], created["id"]);
    assert_eq!(e["etag"], created["etag"]);
}

#[tokio::test]
async fn create_all_day_event() {
    let (_s, c) = connect().await;
    let work = collection_id(&c, "Work").await;
    let out = ok(&c, "create_event", json!({"collection_id": work, "summary": "Offsite", "start": "2027-03-01", "end": "2027-03-03"})).await;
    assert_eq!(out["all_day"], true);
    assert_eq!(out["start"], "2027-03-01");
    assert_eq!(out["end"], "2027-03-03");
}

#[tokio::test]
async fn weekly_event_keeps_local_time_across_dst() {
    let (_s, c) = connect().await;
    let work = collection_id(&c, "Work").await;
    ok(
        &c,
        "create_event",
        json!({
            "collection_id": work, "summary": "Gym", "start": "2026-10-19T09:00",
            "recurrence_rule": "FREQ=WEEKLY;COUNT=3", "time_zone": "Europe/Berlin"
        }),
    )
    .await;
    let out = ok(
        &c,
        "list_events",
        json!({"from": "2026-10-19", "to": "2026-11-03", "text": "Gym"}),
    )
    .await;
    let starts: Vec<_> = out["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["start"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(
        starts,
        [
            "2026-10-19T09:00:00+02:00",
            "2026-10-26T09:00:00+01:00",
            "2026-11-02T09:00:00+01:00"
        ]
    );
}

#[tokio::test]
async fn create_task_in_task_collection() {
    let (_s, c) = connect().await;
    let chores = collection_id(&c, "Chores").await;
    let out = ok(
        &c,
        "create_task",
        json!({"collection_id": chores, "summary": "Buy milk", "due": "2027-01-10", "priority": 1}),
    )
    .await;
    assert_eq!(out["kind"], "task");
    assert_eq!(out["due"], "2027-01-10");
    assert_eq!(out["status"], "needs-action");
    assert_eq!(out["collection_name"], "Chores");
}

#[tokio::test]
async fn create_task_in_event_only_collection_is_invalid_argument() {
    let (_s, c) = connect().await;
    let work = collection_id(&c, "Work").await;
    let (err, out) = call(
        &c,
        "create_task",
        json!({"collection_id": work, "summary": "x"}),
    )
    .await;
    assert!(err);
    assert_eq!(out["error"], "invalid_argument");
}

#[tokio::test]
async fn create_without_collection_lists_candidates() {
    let (_s, c) = connect().await;
    let (err, out) = call(&c, "create_task", json!({"summary": "Where does this go"})).await;
    assert!(err);
    assert_eq!(out["error"], "invalid_argument");
    let msg = out["message"].as_str().unwrap();
    assert!(
        msg.contains("Chores") && msg.contains("collection_id"),
        "{msg}"
    );
}

#[tokio::test]
async fn configured_default_collection_is_used() {
    let (_s, c) = connect_with("default_task_collection = \"Chores\"").await;
    let out = ok(&c, "create_task", json!({"summary": "Water plants"})).await;
    assert_eq!(out["collection_name"], "Chores");
}

#[tokio::test]
async fn create_with_same_idempotency_key_returns_existing() {
    let (_s, c) = connect().await;
    let work = collection_id(&c, "Work").await;
    let args = json!({"collection_id": work, "summary": "Retry me", "start": "2027-04-01T10:00", "idempotency_key": "abc-123"});
    let first = ok(&c, "create_event", args.clone()).await;
    let second = ok(&c, "create_event", args).await;
    assert_eq!(first["id"], second["id"]);
    assert_eq!(second["existing"], true);
}

#[tokio::test]
async fn retried_create_without_key_returns_existing() {
    let (_s, c) = connect().await;
    let work = collection_id(&c, "Work").await;
    let args = json!({"collection_id": work, "summary": "Same twice", "start": "2027-04-02T10:00"});
    let first = ok(&c, "create_event", args.clone()).await;
    let second = ok(&c, "create_event", args).await;
    assert_eq!(first["id"], second["id"]);
    assert_eq!(second["existing"], true);
}

#[tokio::test]
async fn read_key_does_not_list_write_tools() {
    let s = stalwart().await;
    let server = spawn(s.http_base.as_str(), &s.user, &s.app_password, "").await;
    let reader = client(&server, &server.read_key).await;
    let names = support::server::tool_names(&reader).await;
    assert_eq!(
        names,
        ["get_item", "list_collections", "list_events", "list_tasks"]
    );
    let writer = client(&server, &server.key).await;
    assert!(
        support::server::tool_names(&writer)
            .await
            .contains(&"create_event".to_string())
    );
}

#[tokio::test]
async fn read_key_calling_create_is_read_only_key() {
    let s = stalwart().await;
    let server = spawn(s.http_base.as_str(), &s.user, &s.app_password, "").await;
    let reader = client(&server, &server.read_key).await;
    let (err, out) = call(
        &reader,
        "create_event",
        json!({"summary": "x", "start": "2027-01-01"}),
    )
    .await;
    assert!(err);
    assert_eq!(out["error"], "read_only_key");
}

#[tokio::test]
async fn every_tool_has_title_and_hints() {
    let (_s, c) = connect().await;
    for t in c.list_all_tools().await.unwrap() {
        assert!(
            t.title.as_deref().is_some_and(|x| !x.is_empty()),
            "{} has no title",
            t.name
        );
        let a = t
            .annotations
            .unwrap_or_else(|| panic!("{} has no annotations", t.name));
        assert!(
            a.read_only_hint.is_some() && a.open_world_hint.is_some(),
            "{}",
            t.name
        );
        if a.read_only_hint == Some(false) {
            assert!(
                a.destructive_hint.is_some() && a.idempotent_hint.is_some(),
                "{}",
                t.name
            );
        }
    }
}

// ---- Stalwart's write refusals --------------------------------------------

#[tokio::test]
async fn unparseable_data_is_invalid_argument_not_conflict() {
    let s = shared().await;
    let d = dav(s).await;
    let href = format!("{}default/garbage.ics", d.home());
    let r = d
        .put(&href, "this is not iCalendar", Precondition::IfNoneMatch)
        .await;
    assert!(matches!(r, Err(ToolError::InvalidArgument(_))), "{r:?}");
}

#[tokio::test]
async fn task_into_event_only_collection_is_invalid_argument() {
    let s = stalwart().await;
    let d = dav(s).await;
    let href = format!("{}work/todo.ics", d.home());
    let todo = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//t//EN\r\nBEGIN:VTODO\r\nUID:todo-in-work\r\nDTSTAMP:20261201T000000Z\r\nSUMMARY:x\r\nEND:VTODO\r\nEND:VCALENDAR\r\n";
    let r = d.put(&href, todo, Precondition::IfNoneMatch).await;
    assert!(matches!(r, Err(ToolError::InvalidArgument(_))), "{r:?}");
}

#[tokio::test]
async fn changing_uid_is_invalid_argument() {
    let s = shared().await;
    let d = dav(s).await;
    let href = format!("{}default/uid-change.ics", d.home());
    let etag = d
        .put(&href, &ics("uid-a", "a"), Precondition::IfNoneMatch)
        .await
        .unwrap();
    let r = d
        .put(&href, &ics("uid-b", "a"), Precondition::IfMatch(etag))
        .await;
    assert!(matches!(r, Err(ToolError::InvalidArgument(_))), "{r:?}");
}

#[tokio::test]
async fn deleting_a_collection_is_refused_locally() {
    let s = stalwart().await;
    let d = dav(s).await;
    let r = d.delete(&format!("{}work/", d.home()), "\"x\"").await;
    assert_eq!(r, Err(ToolError::InvalidId));
}

#[tokio::test]
async fn upstream_auth_failure_stops_further_requests() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    // A stand-in for Stalwart that refuses every request.
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    let app = axum::Router::new().fallback(move || {
        let counter = counter.clone();
        async move {
            counter.fetch_add(1, Ordering::SeqCst);
            axum::http::StatusCode::UNAUTHORIZED
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let server = spawn(&format!("http://{addr}"), "alice@example.com", "wrong", "").await;
    let c = client(&server, &server.key).await;
    for _ in 0..3 {
        let (err, out) = call(&c, "list_collections", json!({})).await;
        assert!(err);
        assert_eq!(out["error"], "upstream_auth");
    }
    assert_eq!(
        hits.load(Ordering::SeqCst),
        1,
        "only the first call reaches the server"
    );
}

// ---- updates ---------------------------------------------------------------

/// Stores `fixture` (account password) in `work/` under `name`; returns the
/// tool id and the stored text.
async fn stored(s: &TestStalwart, name: &str, fixture: &str) -> (String, String) {
    use base64::Engine;
    let path = format!("{}work/{name}", s.calendar_home());
    let (status, body, _) = s
        .raw(
            Creds::Account,
            "PUT",
            &path,
            Some(fixture),
            &[("Content-Type", "text/calendar")],
        )
        .await;
    assert!(
        status == 201 || status == 204,
        "PUT {name}: {status} {body}"
    );
    let (_, text, _) = s.raw(Creds::Account, "GET", &path, None, &[]).await;
    let id = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(format!("work/{name}"));
    (id, text)
}

async fn etag_of(c: &McpClient, id: &str) -> String {
    ok(c, "get_item", json!({"id": id})).await["etag"]
        .as_str()
        .unwrap()
        .to_string()
}

fn unfolded(text: &str) -> Vec<String> {
    text.replace("\r\n ", "")
        .lines()
        .map(str::to_string)
        .collect()
}

#[tokio::test]
async fn update_event_summary() {
    let s = stalwart().await;
    let (_srv, c) = connect().await;
    let (id, _) = stored(
        s,
        "upd-summary.ics",
        &ics("upd-summary", "Old title").replace("20270401", "20270501"),
    )
    .await;
    let etag = etag_of(&c, &id).await;
    let out = ok(
        &c,
        "update_event",
        json!({"id": id, "etag": etag, "summary": "New title"}),
    )
    .await;
    assert_eq!(out["summary"], "New title");
    assert_ne!(out["etag"].as_str().unwrap(), etag);
}

#[tokio::test]
async fn update_with_stale_etag_conflicts() {
    let s = stalwart().await;
    let (_srv, c) = connect().await;
    let (id, _) = stored(s, "upd-stale.ics", &ics("upd-stale", "v1")).await;
    let etag = etag_of(&c, &id).await;
    // The phone changes it after the agent's read.
    stored(s, "upd-stale.ics", &ics("upd-stale", "v2 from phone")).await;
    let (err, out) = call(
        &c,
        "update_event",
        json!({"id": id, "etag": etag, "summary": "agent"}),
    )
    .await;
    assert!(err);
    assert_eq!(out["error"], "conflict");
    let (_, text, _) = s
        .raw(
            Creds::Account,
            "GET",
            &format!("{}work/upd-stale.ics", s.calendar_home()),
            None,
            &[],
        )
        .await;
    assert!(
        text.contains("SUMMARY:v2 from phone"),
        "phone's version kept"
    );
}

#[tokio::test]
async fn update_preserves_stored_lines_end_to_end() {
    let s = stalwart().await;
    let (_srv, c) = connect().await;
    for (name, fixture) in [
        ("upd-tb.ics", include_str!("fixtures/write/thunderbird.ics")),
        ("upd-uris.ics", include_str!("fixtures/write/uris.ics")),
    ] {
        let (id, before) = stored(s, name, fixture).await;
        let etag = etag_of(&c, &id).await;
        ok(
            &c,
            "update_event",
            json!({"id": id, "etag": etag, "summary": "Renamed"}),
        )
        .await;
        let (_, after, _) = s
            .raw(
                Creds::Account,
                "GET",
                &format!("{}work/{name}", s.calendar_home()),
                None,
                &[],
            )
            .await;
        let kept = unfolded(&after);
        for line in unfolded(&before) {
            let prop = line.split([':', ';']).next().unwrap_or("");
            if ["SUMMARY", "DTSTAMP", "LAST-MODIFIED", "SEQUENCE"].contains(&prop) {
                continue;
            }
            assert!(
                kept.contains(&line),
                "{name}: stored line changed: {line:?}\n--- after:\n{after}"
            );
        }
    }
}

#[tokio::test]
async fn update_invitation_refused() {
    let s = stalwart().await;
    let (_srv, c) = connect().await;
    let (id, _) = stored(
        s,
        "upd-invite.ics",
        include_str!("fixtures/event-invite.ics"),
    )
    .await;
    let etag = etag_of(&c, &id).await;
    let (err, out) = call(
        &c,
        "update_event",
        json!({"id": id, "etag": etag, "summary": "x"}),
    )
    .await;
    assert!(err);
    assert_eq!(out["error"], "refused");
    assert_eq!(out["reason"], "has_attendees");
}

#[tokio::test]
async fn update_series_time_is_guarded() {
    let s = stalwart().await;
    let (_srv, c) = connect().await;
    let (id, _) = stored(
        s,
        "upd-weekly.ics",
        include_str!("fixtures/event-weekly.ics"),
    )
    .await;
    let etag = etag_of(&c, &id).await;
    let (_, out) = call(
        &c,
        "update_event",
        json!({"id": id, "etag": etag, "start": "2026-04-06T10:00", "whole_series": true}),
    )
    .await;
    assert_eq!(out["reason"], "series_has_exceptions");
    let plain =
        ics("upd-plain-series", "Gym").replace("SUMMARY:Gym", "SUMMARY:Gym\r\nRRULE:FREQ=WEEKLY");
    let (id, _) = stored(s, "upd-plain-series.ics", &plain).await;
    let etag = etag_of(&c, &id).await;
    let (_, out) = call(
        &c,
        "update_event",
        json!({"id": id, "etag": etag, "start": "2027-04-01T10:00"}),
    )
    .await;
    assert_eq!(out["reason"], "recurring_series");
    let moved = ok(
        &c,
        "update_event",
        json!({"id": id, "etag": etag, "start": "2027-04-01T10:00", "whole_series": true}),
    )
    .await;
    assert_eq!(
        moved["start"], "2027-04-01T10:00:00Z",
        "read in the event's own zone (UTC)"
    );
}

#[tokio::test]
async fn etag_accepted_without_quotes() {
    let s = stalwart().await;
    let (_srv, c) = connect().await;
    let (id, _) = stored(s, "upd-quotes.ics", &ics("upd-quotes", "x")).await;
    let etag = etag_of(&c, &id).await;
    let bare = etag.trim_matches('"').to_string();
    ok(
        &c,
        "update_event",
        json!({"id": id, "etag": bare, "summary": "y"}),
    )
    .await;
}

#[tokio::test]
async fn null_is_unchanged_and_clear_removes() {
    let s = stalwart().await;
    let (_srv, c) = connect().await;
    let with_location = ics("upd-null", "x").replace("SUMMARY:x", "SUMMARY:x\r\nLOCATION:Room 1");
    let (id, _) = stored(s, "upd-null.ics", &with_location).await;
    let etag = etag_of(&c, &id).await;
    let out = ok(
        &c,
        "update_event",
        json!({"id": id, "etag": etag, "summary": "y", "location": null, "description": null}),
    )
    .await;
    assert_eq!(out["location"], "Room 1", "null leaves a field alone");
    let out = ok(
        &c,
        "update_event",
        json!({"id": id, "etag": out["etag"], "clear": ["location"]}),
    )
    .await;
    assert_eq!(out["location"], Value::Null);
}

#[tokio::test]
async fn complete_task_sets_completed() {
    let (_srv, c) = connect().await;
    let chores = collection_id(&c, "Chores").await;
    let t = ok(
        &c,
        "create_task",
        json!({"collection_id": chores, "summary": "File taxes", "due": "2027-04-30"}),
    )
    .await;
    let done = ok(
        &c,
        "update_task",
        json!({"id": t["id"], "etag": t["etag"], "status": "completed"}),
    )
    .await;
    assert_eq!(done["status"], "completed");
    assert_eq!(done["percent_complete"], 100);
    assert!(done["completed"].as_str().is_some());
}

#[tokio::test]
async fn update_task_with_event_id_is_invalid_argument() {
    let s = stalwart().await;
    let (_srv, c) = connect().await;
    let (id, _) = stored(s, "upd-kind.ics", &ics("upd-kind", "x")).await;
    let etag = etag_of(&c, &id).await;
    let (err, out) = call(
        &c,
        "update_task",
        json!({"id": id, "etag": etag, "summary": "y"}),
    )
    .await;
    assert!(err);
    assert_eq!(out["error"], "invalid_argument");
}

// ---- deletes ---------------------------------------------------------------

#[tokio::test]
async fn delete_event_returns_its_text() {
    let s = stalwart().await;
    let (_srv, c) = connect().await;
    let (id, before) = stored(s, "del-one.ics", &ics("del-one", "Bye")).await;
    let etag = etag_of(&c, &id).await;
    let out = ok(&c, "delete_item", json!({"id": id, "etag": etag})).await;
    assert_eq!(out["deleted"], id);
    assert_eq!(
        out["ical"].as_str().unwrap(),
        before,
        "the deleted text is the only undo"
    );
    let (err, gone) = call(&c, "get_item", json!({"id": id})).await;
    assert!(err);
    assert_eq!(gone["error"], "not_found");
}

#[tokio::test]
async fn delete_with_stale_etag_is_conflict() {
    let s = stalwart().await;
    let (_srv, c) = connect().await;
    let (id, _) = stored(s, "del-stale.ics", &ics("del-stale-tool", "v1")).await;
    let etag = etag_of(&c, &id).await;
    stored(s, "del-stale.ics", &ics("del-stale-tool", "v2")).await;
    let (err, out) = call(&c, "delete_item", json!({"id": id, "etag": etag})).await;
    assert!(err);
    assert_eq!(out["error"], "conflict");
}

#[tokio::test]
async fn delete_invitation_refused() {
    let s = stalwart().await;
    let (_srv, c) = connect().await;
    let invite = include_str!("fixtures/event-invite.ics")
        .replace("event-invite@example.com", "del-invite@example.com");
    let (id, _) = stored(s, "del-invite.ics", &invite).await;
    let etag = etag_of(&c, &id).await;
    let (_, out) = call(&c, "delete_item", json!({"id": id, "etag": etag})).await;
    assert_eq!(out["reason"], "has_attendees");
}

#[tokio::test]
async fn delete_recurring_needs_whole_series() {
    let s = stalwart().await;
    let (_srv, c) = connect().await;
    let series = ics("del-series", "Weekly")
        .replace("SUMMARY:Weekly", "SUMMARY:Weekly\r\nRRULE:FREQ=WEEKLY");
    let (id, _) = stored(s, "del-series.ics", &series).await;
    let etag = etag_of(&c, &id).await;
    let (_, out) = call(&c, "delete_item", json!({"id": id, "etag": etag})).await;
    assert_eq!(out["reason"], "recurring_series");
    ok(
        &c,
        "delete_item",
        json!({"id": id, "etag": etag, "whole_series": true}),
    )
    .await;
}

#[tokio::test]
async fn read_key_calling_delete_is_read_only_key() {
    let s = stalwart().await;
    let server = spawn(s.http_base.as_str(), &s.user, &s.app_password, "").await;
    let reader = client(&server, &server.read_key).await;
    let (err, out) = call(&reader, "delete_item", json!({"id": "x", "etag": "y"})).await;
    assert!(err);
    assert_eq!(out["error"], "read_only_key");
}

#[tokio::test]
async fn delete_collection_id_is_invalid_id() {
    let (_srv, c) = connect().await;
    let work = collection_id(&c, "Work").await;
    let (err, out) = call(&c, "delete_item", json!({"id": work, "etag": "\"1\""})).await;
    assert!(err);
    assert_eq!(out["error"], "invalid_id");
}

#[tokio::test]
async fn protocol_2026_07_28_lists_and_calls() {
    let s = stalwart().await;
    let server = spawn(s.http_base.as_str(), &s.user, &s.app_password, "").await;
    let writer = support::server::client_2026(&server, &server.key).await;
    let version = writer.peer_info().map(|i| i.protocol_version.to_string());
    assert_eq!(version.as_deref(), Some("2026-07-28"));
    assert!(
        support::server::tool_names(&writer)
            .await
            .contains(&"delete_item".to_string())
    );
    ok(&writer, "list_collections", json!({})).await;
    let reader = support::server::client_2026(&server, &server.read_key).await;
    assert_eq!(support::server::tool_names(&reader).await.len(), 4);
}

// ---- final-review fixes ------------------------------------------------------

#[tokio::test]
async fn delete_too_large_to_return_is_refused_before_deleting() {
    let s = stalwart().await;
    let (_srv, c) = connect().await;
    let big = ics("del-big", "Big").replace(
        "SUMMARY:Big",
        &format!("SUMMARY:Big\r\nDESCRIPTION:{}", "x".repeat(150_000)),
    );
    let (id, _) = stored(s, "del-big.ics", &big).await;
    let etag = etag_of(&c, &id).await;
    let (err, out) = call(&c, "delete_item", json!({"id": id, "etag": etag})).await;
    assert!(err, "{out}");
    assert_eq!(out["error"], "refused");
    assert!(
        !call(&c, "get_item", json!({"id": id})).await.0,
        "still there"
    );
}

#[tokio::test]
async fn different_creates_are_not_collapsed() {
    let (_s, c) = connect().await;
    let work = collection_id(&c, "Work").await;
    let base = json!({"collection_id": work, "summary": "Call", "start": "2027-06-01T09:00"});
    let a = ok(&c, "create_event", base.clone()).await;
    let mut other_zone = base.clone();
    other_zone["time_zone"] = json!("America/New_York");
    let b = ok(&c, "create_event", other_zone).await;
    assert_ne!(a["id"], b["id"]);
    assert_eq!(b["existing"], false);
    let mut with_rule = base.clone();
    with_rule["recurrence_rule"] = json!("FREQ=WEEKLY");
    let r = ok(&c, "create_event", with_rule).await;
    assert_ne!(a["id"], r["id"]);
}

#[tokio::test]
async fn idempotency_key_is_scoped_by_kind() {
    let (_s, c) = connect().await;
    // Stalwart's default calendar holds events and tasks.
    let mixed = collection_id(&c, "Stalwart Calendar (alice@example.com)").await;
    let e = ok(&c, "create_event", json!({"collection_id": mixed, "summary": "K", "start": "2027-06-02T09:00", "idempotency_key": "same"})).await;
    let t = ok(
        &c,
        "create_task",
        json!({"collection_id": mixed, "summary": "K", "idempotency_key": "same"}),
    )
    .await;
    assert_ne!(e["id"], t["id"]);
    assert_eq!(t["kind"], "task");
}

/// An event in a named time zone carries that zone's own rules (the
/// RRULE of its daylight-saving changes). They do not make it a series.
#[tokio::test]
async fn delete_zoned_single_event_needs_no_whole_series() {
    let (_srv, c) = connect().await;
    let work = collection_id(&c, "Work").await;
    let e = ok(
        &c,
        "create_event",
        json!({"collection_id": work, "summary": "Zoned once", "start": "2027-06-01T10:00",
            "time_zone": "Europe/Berlin"}),
    )
    .await;
    assert_eq!(e["recurrence_rule"], Value::Null);
    let raw = ok(&c, "get_item", json!({"id": e["id"], "raw": true})).await;
    let text = raw["raw"].as_str().unwrap();
    assert!(
        text.contains("BEGIN:VTIMEZONE") && text.contains("RRULE"),
        "the zone's rules are stored with the event: {text}"
    );
    let out = ok(&c, "delete_item", json!({"id": e["id"], "etag": e["etag"]})).await;
    assert_eq!(out["deleted"], e["id"]);
}

/// The same event as a series is still refused without the flag.
#[tokio::test]
async fn delete_zoned_series_needs_whole_series() {
    let (_srv, c) = connect().await;
    let work = collection_id(&c, "Work").await;
    let e = ok(
        &c,
        "create_event",
        json!({"collection_id": work, "summary": "Zoned weekly", "start": "2027-06-02T10:00",
            "time_zone": "Europe/Berlin", "recurrence_rule": "FREQ=WEEKLY;COUNT=4"}),
    )
    .await;
    let (err, out) = call(&c, "delete_item", json!({"id": e["id"], "etag": e["etag"]})).await;
    assert!(err, "{out}");
    assert_eq!(out["reason"], "recurring_series");
    ok(
        &c,
        "delete_item",
        json!({"id": e["id"], "etag": e["etag"], "whole_series": true}),
    )
    .await;
}

#[tokio::test]
async fn delete_rdate_series_needs_whole_series() {
    let s = stalwart().await;
    let (_srv, c) = connect().await;
    let rdate = ics("del-rdate", "Twice")
        .replace("SUMMARY:Twice", "SUMMARY:Twice\r\nRDATE:20270408T090000Z");
    let (id, _) = stored(s, "del-rdate.ics", &rdate).await;
    let etag = etag_of(&c, &id).await;
    let (_, out) = call(&c, "delete_item", json!({"id": id, "etag": etag})).await;
    assert_eq!(out["reason"], "recurring_series");
}

#[tokio::test]
async fn empty_etag_is_invalid_argument() {
    let s = stalwart().await;
    let (_srv, c) = connect().await;
    let (id, _) = stored(s, "empty-etag.ics", &ics("empty-etag", "x")).await;
    for (tool, args) in [
        (
            "update_event",
            json!({"id": id, "etag": "  ", "summary": "y"}),
        ),
        ("delete_item", json!({"id": id, "etag": ""})),
    ] {
        let (err, out) = call(&c, tool, args).await;
        assert!(err, "{tool}");
        assert_eq!(out["error"], "invalid_argument", "{tool}: {out}");
    }
}

// ---- security review fixes -------------------------------------------------

/// A stand-in for Stalwart: answers every request with `respond` and counts hits.
async fn stub(
    respond: impl Fn() -> axum::response::Response + Clone + Send + Sync + 'static,
) -> (
    std::net::SocketAddr,
    std::sync::Arc<std::sync::atomic::AtomicUsize>,
) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let hits = std::sync::Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    let app = axum::Router::new().fallback(move || {
        let counter = counter.clone();
        let respond = respond.clone();
        async move {
            counter.fetch_add(1, Ordering::SeqCst);
            respond()
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (addr, hits)
}

#[tokio::test]
async fn read_403_also_pauses_calls() {
    use axum::response::IntoResponse;
    use std::sync::atomic::Ordering;
    let (addr, hits) = stub(|| axum::http::StatusCode::FORBIDDEN.into_response()).await;
    let server = spawn(&format!("http://{addr}"), "alice@example.com", "x", "").await;
    let c = client(&server, &server.key).await;
    for _ in 0..3 {
        let (err, _) = call(&c, "list_collections", json!({})).await;
        assert!(err);
    }
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn cross_host_redirect_is_not_followed() {
    use axum::response::IntoResponse;
    use std::sync::atomic::Ordering;
    let (other, other_hits) = stub(|| axum::http::StatusCode::MULTI_STATUS.into_response()).await;
    // Another port is another origin.
    let target = format!("http://127.0.0.1:{}/dav/cal/", other.port());
    let (addr, _) = stub(move || {
        (
            axum::http::StatusCode::TEMPORARY_REDIRECT,
            [(axum::http::header::LOCATION, target.clone())],
        )
            .into_response()
    })
    .await;
    let server = spawn(&format!("http://{addr}"), "alice@example.com", "x", "").await;
    let c = client(&server, &server.key).await;
    let (err, _) = call(&c, "list_collections", json!({})).await;
    assert!(err);
    assert_eq!(
        other_hits.load(Ordering::SeqCst),
        0,
        "redirect to another host not followed"
    );
}

/// Weak on its own (an unreadable body fails either way); `read_capped` has
/// the unit test that proves the limit.
#[tokio::test]
async fn oversized_upstream_response_is_refused() {
    use axum::response::IntoResponse;
    let (addr, _) = stub(|| {
        (
            axum::http::StatusCode::MULTI_STATUS,
            "x".repeat(40 * 1024 * 1024),
        )
            .into_response()
    })
    .await;
    let server = spawn(&format!("http://{addr}"), "alice@example.com", "x", "").await;
    let c = client(&server, &server.key).await;
    let (err, out) = call(&c, "list_collections", json!({})).await;
    assert!(err);
    assert_eq!(out["error"], "upstream_error");
}

#[tokio::test]
async fn absurd_duration_event_does_not_break_list_events() {
    let s = stalwart().await;
    let (_srv, c) = connect().await;
    let bad = ics("absurd", "Absurd")
        .replace("DTEND:20270401T100000Z", "DURATION:P999999999W")
        .replace("SUMMARY:Absurd", "SUMMARY:Absurd\r\nRRULE:FREQ=DAILY");
    stored(s, "absurd.ics", &bad).await;
    let work = collection_id(&c, "Work").await;
    let (err, out) = call(
        &c,
        "list_events",
        json!({"from": "2027-08-01", "to": "2027-08-02", "collection_ids": [work]}),
    )
    .await;
    assert!(!err, "{out}");
}

#[tokio::test]
async fn dot_segment_with_space_is_invalid_id() {
    use base64::Engine;
    let (_srv, c) = connect().await;
    for rel in ["work/. ", "work/.. "] {
        let id = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(rel);
        let (err, out) = call(&c, "get_item", json!({"id": id})).await;
        assert!(err);
        assert_eq!(out["error"], "invalid_id", "{rel:?}");
    }
}

#[tokio::test]
async fn deletes_per_day_are_capped_per_key() {
    let s = stalwart().await;
    let (_srv, c) = connect_with("limits = { deletes_per_day = 1 }").await;
    let (a, _) = stored(s, "cap-a.ics", &ics("cap-a", "A")).await;
    let (b, _) = stored(s, "cap-b.ics", &ics("cap-b", "B")).await;
    let ea = etag_of(&c, &a).await;
    ok(&c, "delete_item", json!({"id": a, "etag": ea})).await;
    let eb = etag_of(&c, &b).await;
    let (err, out) = call(&c, "delete_item", json!({"id": b, "etag": eb})).await;
    assert!(err);
    assert_eq!(out["reason"], "delete_limit_reached");
    assert!(
        !call(&c, "get_item", json!({"id": b})).await.0,
        "second item survives"
    );
}

#[tokio::test]
async fn task_notes_are_written_read_and_cleared() {
    let (_s, c) = connect().await;
    let chores = collection_id(&c, "Chores").await;
    let notes = "Ask for the receipt.\nThen file it, under 'Home'.";
    let t = ok(
        &c,
        "create_task",
        json!({"collection_id": chores, "summary": "Return parcel", "description": notes}),
    )
    .await;
    assert_eq!(
        t["description"], notes,
        "notes stored with line breaks and punctuation"
    );
    let listed = ok(
        &c,
        "list_tasks",
        json!({"collection_ids": [chores], "text": "receipt"}),
    )
    .await;
    assert_eq!(
        listed["tasks"][0]["description"], notes,
        "list_tasks finds and shows notes"
    );
    let edited = ok(
        &c,
        "update_task",
        json!({"id": t["id"], "etag": t["etag"], "description": "Done at the post office."}),
    )
    .await;
    assert_eq!(edited["description"], "Done at the post office.");
    let cleared = ok(
        &c,
        "update_task",
        json!({"id": t["id"], "etag": edited["etag"], "clear": ["description"]}),
    )
    .await;
    assert_eq!(cleared["description"], Value::Null);
}

// ---- the daily write budget -------------------------------------------------

fn task(summary: &str, chores: &str) -> Value {
    json!({"collection_id": chores, "summary": summary})
}

/// Reads are free; writes are counted per key and refused over the budget.
#[tokio::test]
async fn writes_per_day_are_capped_per_key_and_reads_are_not_counted() {
    let (srv, c) = connect_with("limits = { writes_per_day = 2 }").await;
    let chores = collection_id(&c, "Chores").await;
    for _ in 0..5 {
        ok(&c, "list_tasks", json!({"collection_ids": [chores]})).await;
    }
    let first = ok(&c, "create_task", task("Budget one", &chores)).await;
    ok(
        &c,
        "update_task",
        json!({"id": first["id"], "etag": first["etag"], "summary": "Budget one, edited"}),
    )
    .await;
    let (err, out) = call(&c, "create_task", task("Budget three", &chores)).await;
    assert!(err, "{out}");
    assert_eq!(out["error"], "refused", "{out}");
    assert_eq!(out["reason"], "write_limit_reached", "{out}");
    let listed = ok(&c, "list_tasks", json!({"collection_ids": [chores]})).await;
    assert!(
        !listed.to_string().contains("Budget three"),
        "the refused write wrote nothing"
    );
    // Reading still works, and another key has a budget of its own.
    ok(&c, "get_item", json!({"id": first["id"]})).await;
    let other = client(&srv, &srv.tasks_key).await;
    ok(
        &other,
        "create_task",
        task("Budget of another key", &chores),
    )
    .await;
}

/// The budget holds when the calls come at once.
#[tokio::test]
async fn concurrent_writes_stay_within_the_daily_budget() {
    let (_srv, c) = connect_with("limits = { writes_per_day = 3 }").await;
    let chores = collection_id(&c, "Chores").await;
    let calls: Vec<Value> = (0..8)
        .map(|n| task(&format!("Budget under load {n}"), &chores))
        .collect();
    let results =
        futures::future::join_all(calls.into_iter().map(|args| call(&c, "create_task", args)))
            .await;
    let written = results.iter().filter(|(err, _)| !err).count();
    assert_eq!(written, 3, "{results:?}");
    for (_, out) in results.iter().filter(|(err, _)| *err) {
        assert_eq!(out["reason"], "write_limit_reached", "{out}");
    }
}

/// A write that changed nothing (bad input, a stale etag) gives its place
/// back.
#[tokio::test]
async fn a_refused_write_gives_its_place_back() {
    let (_srv, c) = connect_with("limits = { writes_per_day = 2 }").await;
    let chores = collection_id(&c, "Chores").await;
    let made = ok(&c, "create_task", task("Budget given back", &chores)).await;
    for _ in 0..3 {
        let (err, out) = call(&c, "create_task", json!({"collection_id": chores})).await;
        assert!(err);
        assert_eq!(out["error"], "invalid_argument", "{out}");
        let (err, out) = call(
            &c,
            "update_task",
            json!({"id": made["id"], "etag": "\"stale\"", "summary": "No"}),
        )
        .await;
        assert!(err);
        assert_eq!(out["error"], "conflict", "{out}");
    }
    ok(&c, "create_task", task("Budget still there", &chores)).await;
    let (err, out) = call(&c, "create_task", task("Budget used up", &chores)).await;
    assert!(err);
    assert_eq!(out["reason"], "write_limit_reached", "{out}");
}
