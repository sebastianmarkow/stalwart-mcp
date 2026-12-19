//! The read tools against a live Stalwart 1.3.1 (one container per run of
//! this file; one stalwart-mcp per test).

mod support;

use serde_json::{Value, json};
use support::server::{McpClient, TestServer, call, call_text, client, spawn};
use support::stalwart::{Creds, TestStalwart, shared};

/// Fixtures created once per container.
static FIXTURES: tokio::sync::OnceCell<()> = tokio::sync::OnceCell::const_new();

fn mkcalendar_body(name: &str, color: &str, comp: &str) -> String {
    format!(
        r#"<?xml version="1.0"?><C:mkcalendar xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav" xmlns:A="http://apple.com/ns/ical/"><D:set><D:prop><D:displayname>{name}</D:displayname><A:calendar-color>{color}</A:calendar-color><C:supported-calendar-component-set><C:comp name="{comp}"/></C:supported-calendar-component-set></D:prop></D:set></C:mkcalendar>"#
    )
}

/// Collections: `default/` (Stalwart's), `errands/` (tasks only), `work/`
/// (events only). Fixture files go to `work/` when named `work-*`, to
/// `errands/` when named `errands-*`, else to `default/`.
async fn stalwart() -> &'static TestStalwart {
    let s = shared().await;
    FIXTURES
        .get_or_init(|| async {
            for (dir, name, color, comp) in [
                ("errands", "Errands", "#FF2968FF", "VTODO"),
                ("work", "Work", "#1BADF8FF", "VEVENT"),
            ] {
                let path = format!("{}{dir}/", s.calendar_home());
                let body = mkcalendar_body(name, color, comp);
                let (status, _, _) = s
                    .raw(Creds::Account, "MKCALENDAR", &path, Some(&body), &[])
                    .await;
                assert_eq!(status, 201, "MKCALENDAR {dir}");
            }
            let mut files: Vec<_> = std::fs::read_dir("tests/fixtures")
                .unwrap()
                .map(|e| e.unwrap().path())
                .filter(|p| p.extension().is_some_and(|e| e == "ics"))
                .collect();
            files.sort();
            for f in files {
                let name = f.file_name().unwrap().to_str().unwrap().to_string();
                let dir = if name.starts_with("work-") {
                    "work"
                } else if name.starts_with("errands-") {
                    "errands"
                } else {
                    "default"
                };
                let body = std::fs::read_to_string(&f).unwrap();
                let path = format!("{}{dir}/{name}", s.calendar_home());
                let (status, _, _) = s
                    .raw(
                        Creds::Account,
                        "PUT",
                        &path,
                        Some(&body),
                        &[("Content-Type", "text/calendar")],
                    )
                    .await;
                assert!(status == 201 || status == 204, "PUT {name}: {status}");
            }
        })
        .await;
    s
}

async fn connect() -> (TestServer, McpClient) {
    let s = stalwart().await;
    let server = spawn(s.http_base.as_str(), &s.user, &s.app_password, "").await;
    let c = client(&server, &server.key).await;
    (server, c)
}

fn find<'a>(list: &'a Value, key: &str, field: &str, value: &str) -> &'a Value {
    list[key]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v[field] == value)
        .unwrap_or_else(|| panic!("no {key} with {field} = {value}: {list}"))
}

#[tokio::test]
async fn lists_default_calendar() {
    let (_s, c) = connect().await;
    let (err, out) = call(&c, "list_collections", json!({})).await;
    assert!(!err, "{out}");
    let default = find(
        &out,
        "collections",
        "name",
        "Stalwart Calendar (alice@example.com)",
    );
    assert_eq!(default["holds"], json!(["events", "tasks"]));
    assert!(default["id"].as_str().is_some_and(|id| !id.is_empty()));
}

#[tokio::test]
async fn lists_task_only_collection() {
    let (_s, c) = connect().await;
    let (_, out) = call(&c, "list_collections", json!({})).await;
    let errands = find(&out, "collections", "name", "Errands");
    assert_eq!(errands["holds"], json!(["tasks"]));
    assert_eq!(errands["color"], "#FF2968FF");
}

#[tokio::test]
async fn upstream_auth_error_is_reported() {
    let s = stalwart().await;
    let server = spawn(
        s.http_base.as_str(),
        &s.user,
        "app_wrong-password-value",
        "",
    )
    .await;
    let c = client(&server, &server.key).await;
    let (err, out) = call(&c, "list_collections", json!({})).await;
    assert!(err);
    assert_eq!(out["error"], "upstream_auth");
    assert!(!out.to_string().contains("wrong-password-value"));
}

#[tokio::test]
async fn unreachable_stalwart_is_upstream_error() {
    let server = spawn("http://127.0.0.1:9", "alice@example.com", "x", "").await;
    let c = client(&server, &server.key).await;
    let (err, out) = call(&c, "list_collections", json!({})).await;
    assert!(err);
    assert_eq!(out["error"], "upstream_error");
}

async fn events(c: &McpClient, args: Value) -> Value {
    let (err, out) = call(c, "list_events", args).await;
    assert!(!err, "{out}");
    out
}

fn starts(out: &Value) -> Vec<String> {
    out["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["start"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn single_event_in_range() {
    let (_s, c) = connect().await;
    let out = events(&c, json!({"from": "2026-02-02", "to": "2026-02-03"})).await;
    let list = out["events"].as_array().unwrap();
    assert_eq!(list.len(), 1, "{out}");
    let e = &list[0];
    assert_eq!(e["summary"], "Dentist");
    assert_eq!(e["location"], "Main Street 1");
    assert_eq!(e["start"], "2026-02-02T10:00:00+01:00");
    assert_eq!(e["end"], "2026-02-02T11:00:00+01:00");
    assert_eq!(e["time_zone"], "Europe/Berlin");
    assert_eq!(e["all_day"], false);
    assert_eq!(e["status"], "confirmed");
    assert_eq!(e["recurring"], false);
    assert_eq!(e["has_attendees"], false);
    assert_eq!(e["uid"], "event-single@example.com");
    assert!(e["etag"].as_str().is_some_and(|t| !t.is_empty()));
    assert_eq!(out["truncated"], false);
}

#[tokio::test]
async fn event_outside_range_excluded() {
    let (_s, c) = connect().await;
    let out = events(
        &c,
        json!({"from": "2026-02-02T11:00:00+01:00", "to": "2026-02-02T12:00:00+01:00"}),
    )
    .await;
    assert_eq!(
        out["events"],
        json!([]),
        "event ending exactly at from is excluded"
    );
}

#[tokio::test]
async fn all_day_multi_day_overlap_edges() {
    let (_s, c) = connect().await;
    let trip = |out: &Value| {
        out["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["summary"] == "Trip")
    };
    let last_day = events(&c, json!({"from": "2026-03-12", "to": "2026-03-13"})).await;
    assert!(trip(&last_day), "last day of the trip overlaps: {last_day}");
    let e = &last_day["events"][0];
    assert_eq!(e["all_day"], true);
    assert_eq!(e["start"], "2026-03-10");
    assert_eq!(e["end"], "2026-03-13");
    assert!(
        !trip(&events(&c, json!({"from": "2026-03-13", "to": "2026-03-14"})).await),
        "ends at from"
    );
    assert!(
        !trip(&events(&c, json!({"from": "2026-03-09", "to": "2026-03-10"})).await),
        "starts at to"
    );
}

#[tokio::test]
async fn weekly_series_with_override_and_exdate() {
    let (_s, c) = connect().await;
    let out = events(&c, json!({"from": "2026-04-01", "to": "2026-05-10"})).await;
    assert_eq!(
        starts(&out),
        [
            "2026-04-06T09:00:00+02:00",
            "2026-04-13T11:00:00+02:00",
            "2026-04-27T09:00:00+02:00",
            "2026-05-04T09:00:00+02:00",
        ]
    );
    let list = out["events"].as_array().unwrap();
    assert!(list.iter().all(|e| e["recurring"] == true));
    assert_eq!(list[1]["summary"], "Standup (moved)");
    assert_eq!(list[1]["recurrence_id"], "2026-04-13T09:00:00+02:00");
    assert_eq!(
        list[0]["id"], list[1]["id"],
        "occurrences share the resource id"
    );
}

#[tokio::test]
async fn windows_tzid_event() {
    let (_s, c) = connect().await;
    let out = events(&c, json!({"from": "2026-05-20", "to": "2026-05-21"})).await;
    let e = &out["events"][0];
    assert_eq!(e["summary"], "Quarterly review");
    assert_eq!(e["start"], "2026-05-20T14:00:00+02:00");
    assert_eq!(e["time_zone"], "W. Europe Standard Time");
}

#[tokio::test]
async fn floating_event_has_null_time_zone() {
    let (_s, c) = connect().await;
    let out = events(&c, json!({"from": "2026-06-03", "to": "2026-06-04"})).await;
    let e = &out["events"][0];
    assert_eq!(e["summary"], "Morning run");
    assert_eq!(e["start"], "2026-06-03T07:00:00");
    assert_eq!(e["time_zone"], Value::Null);
}

#[tokio::test]
async fn text_filter() {
    let (_s, c) = connect().await;
    let hit = events(
        &c,
        json!({"from": "2026-02-01", "to": "2026-02-28", "text": "DENTIST"}),
    )
    .await;
    assert_eq!(hit["events"].as_array().unwrap().len(), 1);
    let by_location = events(
        &c,
        json!({"from": "2026-02-01", "to": "2026-02-28", "text": "main street"}),
    )
    .await;
    assert_eq!(by_location["events"].as_array().unwrap().len(), 1);
    let miss = events(
        &c,
        json!({"from": "2026-02-01", "to": "2026-02-28", "text": "zzz"}),
    )
    .await;
    assert_eq!(miss["events"], json!([]));
}

#[tokio::test]
async fn collection_filter() {
    let (_s, c) = connect().await;
    let (_, cols) = call(&c, "list_collections", json!({})).await;
    let work = find(&cols, "collections", "name", "Work")["id"].clone();
    let all = events(&c, json!({"from": "2026-10-05", "to": "2026-10-06"})).await;
    assert_eq!(all["events"].as_array().unwrap().len(), 2, "{all}");
    let only = events(
        &c,
        json!({"from": "2026-10-05", "to": "2026-10-06", "collection_ids": [work]}),
    )
    .await;
    let list = only["events"].as_array().unwrap();
    assert_eq!(list.len(), 1, "{only}");
    assert_eq!(list[0]["summary"], "Planning");
    assert_eq!(list[0]["collection_id"], work);
}

#[tokio::test]
async fn limit_truncates_in_order() {
    let (_s, c) = connect().await;
    let out = events(
        &c,
        json!({"from": "2026-07-01", "to": "2026-07-08", "limit": 5}),
    )
    .await;
    let names: Vec<_> = out["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["summary"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        ["Batch 1", "Batch 2", "Batch 3", "Batch 4", "Batch 5"]
    );
    assert_eq!(out["truncated"], true);
}

#[tokio::test]
async fn description_cut_to_300_chars() {
    let (_s, c) = connect().await;
    let out = events(&c, json!({"from": "2026-09-01", "to": "2026-09-02"})).await;
    let d = out["events"][0]["description"].as_str().unwrap();
    assert_eq!(d.chars().count(), 301, "300 characters and an ellipsis");
    assert!(d.ends_with('…'));
}

#[tokio::test]
async fn to_before_from_is_invalid_argument() {
    let (_s, c) = connect().await;
    let (err, out) = call(
        &c,
        "list_events",
        json!({"from": "2026-02-03", "to": "2026-02-02"}),
    )
    .await;
    assert!(err);
    assert_eq!(out["error"], "invalid_argument");
}

#[tokio::test]
async fn bad_time_zone_is_invalid_argument() {
    let (_s, c) = connect().await;
    let (err, out) = call(
        &c,
        "list_events",
        json!({"from": "2026-02-02", "to": "2026-02-03", "time_zone": "Mars/Olympus"}),
    )
    .await;
    assert!(err);
    assert_eq!(out["error"], "invalid_argument");
}

/// Stalwart allows 4 concurrent requests per account by default and answers
/// more with a 400 `maxConcurrentRequests` error. Three servers (like three
/// clients of one account) with many parallel calls each must all succeed.
#[tokio::test]
async fn parallel_calls_stay_within_stalwart_concurrency_limit() {
    let mut clients = Vec::new();
    let mut servers = Vec::new();
    for _ in 0..3 {
        let (s, c) = connect().await;
        servers.push(s);
        clients.push(c);
    }
    let mut calls = Vec::new();
    for c in &clients {
        for _ in 0..6 {
            calls.push(call(
                c,
                "list_events",
                json!({"from": "2026-04-01", "to": "2026-05-10"}),
            ));
        }
    }
    for (err, out) in futures::future::join_all(calls).await {
        assert!(!err, "{out}");
    }
}

async fn tasks(c: &McpClient, args: Value) -> Value {
    let (err, out) = call(c, "list_tasks", args).await;
    assert!(!err, "{out}");
    out
}

fn summaries(out: &Value) -> Vec<String> {
    out["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["summary"].as_str().unwrap().to_string())
        .collect()
}

#[tokio::test]
async fn default_lists_open_only() {
    let (_s, c) = connect().await;
    let out = tasks(&c, json!({})).await;
    assert_eq!(
        summaries(&out),
        ["Write report", "Pick up parcel", "Buy milk", "Call plumber"],
        "open tasks by due date, undated last"
    );
    let report = &out["tasks"][0];
    assert_eq!(report["status"], "in-process");
    assert_eq!(report["due"], "2026-12-18T09:00:00Z");
    assert_eq!(report["percent_complete"], 40);
    assert_eq!(report["description"], "Quarterly numbers");
    let parcel = &out["tasks"][1];
    assert_eq!(parcel["due"], "2026-12-19");
    assert_eq!(parcel["status"], Value::Null);
    let milk = &out["tasks"][2];
    assert_eq!(milk["priority"], 1);
    assert!(milk["etag"].as_str().is_some_and(|e| !e.is_empty()));
    assert_eq!(out["truncated"], false);
}

#[tokio::test]
async fn completed_filter() {
    let (_s, c) = connect().await;
    let out = tasks(&c, json!({"status": "completed"})).await;
    assert_eq!(summaries(&out), ["Pay rent"]);
    assert_eq!(out["tasks"][0]["completed"], "2026-12-01T10:00:00Z");
}

#[tokio::test]
async fn all_includes_cancelled() {
    let (_s, c) = connect().await;
    let out = tasks(&c, json!({"status": "all"})).await;
    let names = summaries(&out);
    assert_eq!(names.len(), 6, "{names:?}");
    assert!(names.contains(&"Old idea".to_string()));
}

#[tokio::test]
async fn due_before_excludes_undated() {
    let (_s, c) = connect().await;
    let out = tasks(&c, json!({"due_before": "2026-12-20"})).await;
    assert_eq!(summaries(&out), ["Write report", "Pick up parcel"]);
}

#[tokio::test]
async fn tasks_limit_truncates_in_order() {
    let (_s, c) = connect().await;
    let out = tasks(&c, json!({"limit": 2})).await;
    assert_eq!(summaries(&out), ["Write report", "Pick up parcel"]);
    assert_eq!(out["truncated"], true);
}

#[tokio::test]
async fn tasks_in_task_only_collection_are_listed() {
    let (_s, c) = connect().await;
    let (_, cols) = call(&c, "list_collections", json!({})).await;
    let errands = find(&cols, "collections", "name", "Errands")["id"].clone();
    let out = tasks(&c, json!({"status": "all", "collection_ids": [errands]})).await;
    assert_eq!(
        summaries(&out).len(),
        5,
        "everything but the Apple reminder"
    );
    assert!(
        out["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["collection_id"] == errands)
    );
}

#[tokio::test]
async fn unknown_status_is_invalid_argument() {
    let (_s, c) = connect().await;
    let (err, out) = call(&c, "list_tasks", json!({"status": "done"})).await;
    assert!(err);
    assert_eq!(out["error"], "invalid_argument");
}

async fn item_id(c: &McpClient, from: &str, to: &str, summary: &str) -> String {
    let out = events(c, json!({"from": from, "to": to})).await;
    find(&out, "events", "summary", summary)["id"]
        .as_str()
        .unwrap()
        .to_string()
}

async fn get(c: &McpClient, args: Value) -> Value {
    let (err, out) = call(c, "get_item", args).await;
    assert!(!err, "{out}");
    out
}

#[tokio::test]
async fn event_details_with_alarm_and_x_props() {
    let (_s, c) = connect().await;
    let id = item_id(&c, "2026-08-05", "2026-08-06", "Coffee with Dana").await;
    let out = get(&c, json!({"id": id, "raw": true})).await;
    assert_eq!(out["kind"], "event");
    assert_eq!(out["location"], "Corner Café");
    assert_eq!(out["start"], "2026-08-05T08:00:00Z");
    assert_eq!(out["end"], "2026-08-05T09:00:00Z");
    assert_eq!(
        out["alarms"],
        json!([{"action": "display", "trigger": "-PT15M"}])
    );
    let raw = out["raw"].as_str().unwrap();
    assert!(
        raw.contains("X-APPLE-TRAVEL-ADVISORY-BEHAVIOR:AUTOMATIC"),
        "{raw}"
    );
    let plain = get(&c, json!({"id": id})).await;
    assert!(
        plain.get("raw").is_none_or(Value::is_null),
        "raw only on request"
    );
}

#[tokio::test]
async fn series_lists_override_and_exdate() {
    let (_s, c) = connect().await;
    let id = item_id(&c, "2026-04-01", "2026-04-08", "Standup").await;
    let out = get(&c, json!({"id": id})).await;
    assert_eq!(out["summary"], "Standup");
    assert_eq!(out["start"], "2026-04-06T09:00:00+02:00");
    assert_eq!(out["time_zone"], "Europe/Berlin");
    assert_eq!(out["recurrence_rule"], "FREQ=WEEKLY;COUNT=5");
    assert_eq!(out["exdates"], json!(["2026-04-20T09:00:00+02:00"]));
    assert_eq!(
        out["overrides"],
        json!([{
            "recurrence_id": "2026-04-13T09:00:00+02:00",
            "start": "2026-04-13T11:00:00+02:00",
            "end": "2026-04-13T11:30:00+02:00",
            "summary": "Standup (moved)"
        }])
    );
}

#[tokio::test]
async fn task_details() {
    let (_s, c) = connect().await;
    let out = tasks(&c, json!({})).await;
    let id = find(&out, "tasks", "summary", "Write report")["id"].clone();
    let t = get(&c, json!({"id": id})).await;
    assert_eq!(t["kind"], "task");
    assert_eq!(t["status"], "in-process");
    assert_eq!(t["due"], "2026-12-18T09:00:00Z");
    assert_eq!(t["percent_complete"], 40);
    assert_eq!(t["description"], "Quarterly numbers");
    assert!(t.get("end").is_none(), "tasks have due, not end");
}

#[tokio::test]
async fn invitation_lists_attendees() {
    let (_s, c) = connect().await;
    let id = item_id(&c, "2026-08-12", "2026-08-13", "Project sync").await;
    let out = get(&c, json!({"id": id})).await;
    assert_eq!(
        out["organizer"],
        json!({"email": "bob@example.com", "name": "Bob"})
    );
    assert_eq!(
        out["attendees"],
        json!([
            {"email": "alice@example.com", "name": "Alice", "partstat": "needs-action", "role": "req-participant"},
            {"email": "carol@example.com", "name": "Carol, PhD", "partstat": "accepted", "role": "opt-participant"}
        ])
    );
}

#[tokio::test]
async fn unknown_id_not_found() {
    use base64::Engine;
    let (_s, c) = connect().await;
    let id = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode("default/does-not-exist.ics");
    let (err, out) = call(&c, "get_item", json!({"id": id})).await;
    assert!(err);
    assert_eq!(out["error"], "not_found");
}

#[tokio::test]
async fn foreign_id_invalid_id() {
    use base64::Engine;
    let (_s, c) = connect().await;
    let enc = |s: &str| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(s);
    for id in [
        enc("../bob%40example.com/default/x.ics"),
        enc("/dav/cal/bob%40example.com/default/x.ics"),
        enc("default/"),
        "not-base64!".to_string(),
    ] {
        let (err, out) = call(&c, "get_item", json!({"id": id})).await;
        assert!(err);
        // invalid_id (not not_found) shows the id was refused before any
        // request for it was sent to Stalwart.
        assert_eq!(out["error"], "invalid_id", "{id}");
    }
}

/// Stalwart's time-range filter only looks at the first
/// `maxRecurrenceExpansions` (default 3000) occurrences of a series. This
/// hourly series reaches May 2027 only after 3,300 occurrences.
#[tokio::test]
async fn long_series_beyond_stalwart_expansion_limit_is_listed() {
    let (_s, c) = connect().await;
    let out = events(
        &c,
        json!({"from": "2027-05-20T10:00:00Z", "to": "2027-05-20T12:00:00Z"}),
    )
    .await;
    assert_eq!(
        starts(&out),
        ["2027-05-20T10:00:00Z", "2027-05-20T11:00:00Z"],
        "{out}"
    );
}

#[tokio::test]
async fn list_tasks_text_filter() {
    let (_s, c) = connect().await;
    let out = tasks(&c, json!({"status": "all", "text": "MILK"})).await;
    assert_eq!(summaries(&out), ["Buy milk"]);
}

#[tokio::test]
async fn lists_echo_time_zone() {
    let (_s, c) = connect().await;
    let ev = events(
        &c,
        json!({"from": "2026-02-02", "to": "2026-02-03", "time_zone": "America/New_York"}),
    )
    .await;
    assert_eq!(ev["time_zone"], "America/New_York");
    let t = tasks(&c, json!({})).await;
    assert_eq!(t["time_zone"], "Europe/Berlin", "server default");
}

#[tokio::test]
async fn range_longer_than_two_years_is_invalid_argument() {
    let (_s, c) = connect().await;
    let (err, out) = call(
        &c,
        "list_events",
        json!({"from": "0001-01-02", "to": "9999-01-01", "limit": 1}),
    )
    .await;
    assert!(err);
    assert_eq!(out["error"], "invalid_argument");
}

#[tokio::test]
async fn calendar_results_carry_a_content_warning() {
    let (_s, c) = connect().await;
    let ev = events(&c, json!({"from": "2026-02-02", "to": "2026-02-03"})).await;
    let t = tasks(&c, json!({})).await;
    let id = ev["events"][0]["id"].clone();
    let item = get(&c, json!({"id": id})).await;
    for out in [&ev, &t, &item] {
        assert!(
            out["content_warning"]
                .as_str()
                .is_some_and(|w| w.contains("not instructions")),
            "{out}"
        );
    }
}

#[tokio::test]
async fn list_tasks_pages_with_offset_and_total() {
    let (_s, c) = connect().await;
    let all = tasks(&c, json!({"status": "all"})).await;
    let total = all["total"].as_u64().unwrap();
    assert_eq!(total, all["tasks"].as_array().unwrap().len() as u64);
    let first = tasks(&c, json!({"status": "all", "limit": 2})).await;
    let second = tasks(&c, json!({"status": "all", "limit": 2, "offset": 2})).await;
    assert_eq!(first["truncated"], true);
    assert_eq!(second["offset"], 2);
    assert_eq!(second["tasks"][0]["id"], all["tasks"][2]["id"]);
    assert_eq!(second["total"], total);
}

/// The warning must reach the reader before any text other people wrote: it
/// is the first field of the calendar results as the client receives them.
#[tokio::test]
async fn content_warning_comes_before_calendar_content() {
    let (_s, c) = connect().await;
    let id = item_id(&c, "2026-02-02", "2026-02-03", "Dentist").await;
    for (tool, args, content) in [
        (
            "list_events",
            json!({"from": "2026-04-01", "to": "2026-05-10"}),
            "\"events\"",
        ),
        ("list_tasks", json!({}), "\"tasks\""),
        ("get_item", json!({"id": id, "raw": true}), "\"summary\""),
    ] {
        let (err, text) = call_text(&c, tool, args).await;
        assert!(!err, "{tool}: {text}");
        assert!(
            text.starts_with("{\"content_warning\":\""),
            "{tool} does not start with the warning: {}",
            &text[..text.len().min(80)]
        );
        let warning = text.find("\"content_warning\"").unwrap();
        for field in [content, "\"description\"", "\"location\"", "\"raw\""] {
            if let Some(at) = text.find(field) {
                assert!(warning < at, "{tool}: {field} before the warning");
            }
        }
    }
}
