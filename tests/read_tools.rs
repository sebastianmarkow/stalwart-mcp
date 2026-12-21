//! The read tools against a live Stalwart (one container per run of
//! this file; one stalwart-mcp per test).

mod support;

use serde_json::{Value, json};
use support::server::{McpClient, TestServer, call, call_text, client, spawn, unset_fields};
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
    let fields: Vec<&String> = errands.as_object().unwrap().keys().collect();
    assert_eq!(fields, ["id", "name", "holds"]);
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
    assert_eq!(out["error"], "upstream_error");
    // The message says which upstream error it is.
    assert!(
        out["message"]
            .as_str()
            .is_some_and(|m| m.contains("rejected the server's app password")),
        "{out}"
    );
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
    // A row says when and what. An event that occurs once in the list has
    // the rest in its row too, and there is no map of items for it.
    let e = &list[0];
    assert_eq!(e["summary"], "Dentist");
    assert_eq!(e["start"], "2026-02-02T10:00:00+01:00");
    assert_eq!(e["end"], "2026-02-02T11:00:00+01:00");
    // The zone is the server's, which the result names once.
    assert!(e.get("time_zone").is_none(), "{e}");
    assert_eq!(out["time_zone"], "Europe/Berlin");
    assert_eq!(e["location"], "Main Street 1");
    assert_eq!(e["status"], "confirmed");
    assert_eq!(e["has_attendees"], false);
    assert!(e["etag"].as_str().is_some_and(|t| !t.is_empty()));
    let fields: Vec<&String> = e.as_object().unwrap().keys().collect();
    assert_eq!(
        fields,
        [
            "id",
            "start",
            "end",
            "summary",
            "collection_id",
            "etag",
            "location",
            "status",
            "has_attendees"
        ]
    );
    assert!(out.get("items").is_none(), "{out}");
    assert_eq!(out["total"], 1);
    assert_eq!(out["truncated"], false);
    // The range is read in the server's zone; a list names it, and
    // takes none.
    let fields: Vec<&String> = out.as_object().unwrap().keys().collect();
    assert_eq!(
        fields,
        [
            "content_warning",
            "time_zone",
            "events",
            "total",
            "truncated"
        ]
    );
    let (err, out) = call(
        &c,
        "list_events",
        json!({"from": "2026-02-02", "to": "2026-02-03", "time_zone": "America/New_York"}),
    )
    .await;
    assert!(err, "{out}");
    assert_eq!(out["error"], "invalid_argument");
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
    assert_eq!(list[1]["summary"], "Standup (moved)");
    assert_eq!(
        list[0]["id"], list[1]["id"],
        "occurrences share the resource id"
    );
    // The series is described once, however often it occurs.
    let id = list[0]["id"].as_str().unwrap();
    let standups: Vec<&Value> = list.iter().filter(|e| e["id"] == id).collect();
    assert_eq!(standups.len(), 4);
    for row in &standups {
        let fields: Vec<&String> = row.as_object().unwrap().keys().collect();
        assert_eq!(fields, ["id", "start", "end", "summary"]);
    }
    let item = &out["items"][id];
    assert_eq!(item["recurrence_rule"], "FREQ=WEEKLY;COUNT=5");
    assert_eq!(item["recurring"], true);
    let text = out.to_string();
    assert_eq!(text.matches("FREQ=WEEKLY;COUNT=5").count(), 1, "{text}");
    assert_eq!(
        text.matches(item["etag"].as_str().unwrap().trim_matches('"'))
            .count(),
        1,
        "{text}"
    );
    // Only what occurs more than once is in the map; a row finds its
    // etag in its item or in itself, never in both.
    assert_eq!(out["items"].as_object().unwrap().len(), 1, "{out}");
    let wider = events(&c, json!({"from": "2026-02-01", "to": "2026-05-10"})).await;
    let rows = wider["events"].as_array().unwrap();
    assert!(rows.len() > 4, "{wider}");
    for row in rows {
        let own = row.get("etag").is_some();
        let shared = wider["items"].get(row["id"].as_str().unwrap()).is_some();
        assert!(own != shared, "{row}");
        assert_eq!(shared, row["id"] == id, "{row}");
    }
    assert_eq!(out["total"], list.len());
}

/// `total` counts the occurrences in the range, whatever the limit leaves
/// of them; the rows that are left are the earliest, in time order.
#[tokio::test]
async fn a_limit_cuts_the_rows_and_total_still_counts_them() {
    let (_s, c) = connect().await;
    let range = json!({"from": "2026-04-01", "to": "2026-05-10", "text": "standup"});
    let all = events(&c, range.clone()).await;
    assert_eq!(all["total"], 4);
    assert_eq!(all["truncated"], false);
    let mut limited = range;
    limited["limit"] = json!(2);
    let cut = events(&c, limited).await;
    assert_eq!(cut["total"], 4, "{cut}");
    assert_eq!(cut["truncated"], true);
    assert_eq!(
        starts(&cut),
        ["2026-04-06T09:00:00+02:00", "2026-04-13T11:00:00+02:00"]
    );
    assert_eq!(cut["items"].as_object().unwrap().len(), 1);
}

#[tokio::test]
async fn windows_tzid_event() {
    let (_s, c) = connect().await;
    let out = events(&c, json!({"from": "2026-05-20", "to": "2026-05-21"})).await;
    let e = &out["events"][0];
    assert_eq!(e["summary"], "Quarterly review");
    assert_eq!(e["start"], "2026-05-20T14:00:00+02:00");
    // Another name than the server's zone: the row says it.
    assert_eq!(e["time_zone"], "W. Europe Standard Time");
    assert_eq!(out["time_zone"], "Europe/Berlin");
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
    let fields: Vec<&String> = out.as_object().unwrap().keys().collect();
    assert_eq!(
        fields,
        [
            "content_warning",
            "time_zone",
            "tasks",
            "total",
            "offset",
            "truncated"
        ]
    );
    assert_eq!(
        summaries(&out),
        ["Write report", "Pick up parcel", "Buy milk", "Call plumber"],
        "open tasks by due date, undated last"
    );
    let report = &out["tasks"][0];
    assert_eq!(report["status"], "in-process");
    assert_eq!(report["due"], "2026-12-18T09:00:00Z");
    for gone in ["uid", "percent_complete"] {
        assert!(report.get(gone).is_none(), "{gone}: {report}");
    }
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
    for gone in ["uid", "percent_complete", "duration"] {
        assert!(t.get(gone).is_none(), "{gone}: {t}");
    }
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
    let (_s, c) = connect().await;
    let (err, out) = call(&c, "get_item", json!({"id": "default/does-not-exist"})).await;
    assert!(err);
    assert_eq!(out["error"], "not_found");
}

#[tokio::test]
async fn foreign_id_invalid_id() {
    let (_s, c) = connect().await;
    for id in [
        "../bob%40example.com/default/x",
        "../bob%40example.com/default/x.ics",
        "/dav/cal/bob%40example.com/default/x.ics",
        "default/../../bob%40example.com/default/x",
        "default/%2e%2e",
        "default/x?y",
        // A collection is no item, and a second spelling of an id is no id.
        "default",
        "default/",
        "default/~event-single.ics",
        "not an id!",
    ] {
        let (err, out) = call(&c, "get_item", json!({"id": id})).await;
        assert!(err);
        // invalid_id (not not_found) shows the id was refused before any
        // request for it was sent to Stalwart.
        assert_eq!(out["error"], "invalid_argument", "{id}");
    }
}

/// Ids are the path below the calendar home in plain text: a collection
/// by its name, an item by collection and name without `.ics`.
#[tokio::test]
async fn ids_are_plain_text() {
    let (_s, c) = connect().await;
    let (_, out) = call(&c, "list_collections", json!({})).await;
    let mut ids: Vec<&str> = out["collections"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap())
        .collect();
    ids.sort();
    assert_eq!(ids, ["default", "errands", "work"]);
    let out = events(
        &c,
        json!({"from": "2026-02-02", "to": "2026-02-03", "collection_ids": ["default"]}),
    )
    .await;
    let row = out["events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["summary"] == "Dentist")
        .unwrap_or_else(|| panic!("{out}"));
    assert_eq!(row["id"], "default/event-single");
    assert_eq!(row["collection_id"], "default");
    let (err, item) = call(&c, "get_item", json!({"id": "default/event-single"})).await;
    assert!(!err, "{item}");
    assert_eq!(item["id"], "default/event-single");
    assert_eq!(item["collection_id"], "default");
    let (_, out) = call(&c, "list_tasks", json!({"collection_ids": ["errands"]})).await;
    let ids: Vec<&str> = out["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&"errands/errands-open-due"), "{ids:?}");
}

/// A name that does not end in `.ics`, or that starts with the escape
/// character, has an id all the same, and the id leads back to it.
#[tokio::test]
async fn a_name_of_another_form_has_an_escaped_id() {
    let s = stalwart().await;
    let (_s, c) = connect().await;
    for (name, id, uid, day) in [
        ("no-ending", "default/~no-ending", "odd-1", "20290102"),
        ("~tilde.ics", "default/~~tilde.ics", "odd-2", "20290103"),
        ("upper.ICS", "default/~upper.ICS", "odd-3", "20290104"),
    ] {
        let body = format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//test//EN\r\nBEGIN:VEVENT\r\nUID:{uid}\r\n\
             DTSTAMP:20261201T000000Z\r\nDTSTART:{day}T090000Z\r\nDTEND:{day}T100000Z\r\n\
             SUMMARY:Odd name {uid}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
        );
        let path = format!("{}default/{name}", s.calendar_home());
        let (status, text, _) = s
            .raw(
                Creds::Account,
                "PUT",
                &path,
                Some(&body),
                &[("Content-Type", "text/calendar")],
            )
            .await;
        assert_eq!(status, 201, "PUT {name}: {text}");
        let out = events(&c, json!({"from": "2029-01-01", "to": "2029-01-10"})).await;
        let row = out["events"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["summary"] == format!("Odd name {uid}"))
            .unwrap_or_else(|| panic!("{name}: {out}"));
        assert_eq!(row["id"], id, "{name}");
        let (err, item) = call(&c, "get_item", json!({"id": id})).await;
        assert!(!err, "{name}: {item}");
        assert_eq!(item["summary"], format!("Odd name {uid}"));
        assert_eq!(item["id"], id);
    }
}

/// A stored name has one id. A spelling of it with `%XX` for a character
/// that stands for itself (or in lower case) reaches nothing: not a read,
/// not a change, and it is not echoed back.
#[tokio::test]
async fn a_percent_encoded_spelling_of_an_id_is_refused() {
    let s = stalwart().await;
    let (_s, c) = connect().await;
    let event = |uid: &str| {
        format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//test//EN\r\nBEGIN:VEVENT\r\nUID:{uid}\r\n\
             DTSTAMP:20261201T000000Z\r\nDTSTART:20290202T090000Z\r\nDTEND:20290202T100000Z\r\n\
             SUMMARY:Alias {uid}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
        )
    };
    // As Stalwart writes them back: `@`, `:`, `+` and `~` stand for
    // themselves; a percent sign, a space, a question mark and anything
    // outside ASCII are encoded, in upper case.
    for (n, (put_as, id)) in [
        ("probeabc.ics", "default/probeabc"),
        ("q@a.ics", "default/q@a"),
        ("q%40b.ics", "default/q@b"),
        ("q:b+c~t.ics", "default/q:b+c~t"),
        ("q%25e.ics", "default/q%25e"),
        ("q%C3%A4f.ics", "default/q%C3%A4f"),
        ("q%20g%3F.ics", "default/q%20g%3F"),
    ]
    .into_iter()
    .enumerate()
    {
        let path = format!("{}default/{put_as}", s.calendar_home());
        let headers = [("Content-Type", "text/calendar")];
        let body = event(&format!("alias-{n}"));
        let (status, text, _) = s
            .raw(Creds::Account, "PUT", &path, Some(&body), &headers)
            .await;
        assert_eq!(status, 201, "PUT {put_as}: {text}");
        let (err, item) = call(&c, "get_item", json!({"id": id})).await;
        assert!(!err, "{id}: {item}");
        assert_eq!(item["id"], id);
        assert_eq!(item["summary"], format!("Alias alias-{n}"));
    }
    let listed = events(&c, json!({"from": "2029-02-02", "to": "2029-02-03"})).await;
    let mut ids: Vec<&str> = listed["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["id"].as_str().unwrap())
        .collect();
    ids.sort();
    assert_eq!(
        ids,
        [
            "default/probeabc",
            "default/q%20g%3F",
            "default/q%25e",
            "default/q%C3%A4f",
            "default/q:b+c~t",
            "default/q@a",
            "default/q@b"
        ]
    );
    for alias in [
        "default/%70robeabc",
        "default/probe%61bc",
        "%64efault/probeabc",
        "default/q%40a",
        "default/q%3Ab+c~t",
        "default/q%3ab+c~t",
        "default/q:b%2Bc~t",
        "default/q:b+c%7Et",
        "default/q%c3%a4f",
    ] {
        let (err, out) = call(&c, "get_item", json!({"id": alias})).await;
        assert!(err, "{alias}: {out}");
        assert_eq!(out["error"], "invalid_argument", "{alias}: {out}");
        assert!(!out.to_string().contains(alias), "{out}");
    }
    let (err, out) = call(
        &c,
        "list_events",
        json!({"from": "2029-02-02", "to": "2029-02-03", "collection_ids": ["%64efault"]}),
    )
    .await;
    assert!(err, "{out}");
    assert_eq!(out["error"], "invalid_argument", "{out}");
    // A change through another spelling changes nothing.
    let (_, before) = call(&c, "get_item", json!({"id": "default/probeabc"})).await;
    let server = spawn(s.http_base.as_str(), &s.user, &s.app_password, "").await;
    let writer = client(&server, &server.key).await;
    for alias in ["default/%70robeabc", "%64efault/probeabc"] {
        let (err, out) = call(
            &writer,
            "update_event",
            json!({"id": alias, "etag": before["etag"], "summary": "Changed through an alias"}),
        )
        .await;
        assert!(err, "{alias}: {out}");
        assert_eq!(out["error"], "invalid_argument", "{alias}: {out}");
    }
    let (_, after) = call(&c, "get_item", json!({"id": "default/probeabc"})).await;
    assert_eq!(after, before);
}

/// An id as 0.2.0 wrote it (base64url of the path) is no longer one: as
/// an item it is refused, as a collection it is not there.
#[tokio::test]
async fn an_id_of_0_2_0_is_no_longer_accepted() {
    use base64::Engine;
    let (_s, c) = connect().await;
    let old = |path: &str| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(path);
    let (err, out) = call(
        &c,
        "get_item",
        json!({"id": old("default/event-single.ics")}),
    )
    .await;
    assert!(err, "{out}");
    assert_eq!(out["error"], "invalid_argument", "{out}");
    let (err, out) = call(
        &c,
        "list_events",
        json!({"from": "2026-03-10", "to": "2026-03-11", "collection_ids": [old("default/")]}),
    )
    .await;
    assert!(err, "{out}");
    assert_eq!(out["error"], "not_found", "{out}");
    let (err, out) = call(
        &c,
        "create_task",
        json!({"summary": "x", "collection_id": old("errands/")}),
    )
    .await;
    assert!(err, "{out}");
    assert_eq!(out["error"], "not_found", "{out}");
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
        let out: Value = serde_json::from_str(&text).unwrap();
        let said = out["content_warning"].as_str().unwrap();
        assert!(said.contains("not instructions"), "{tool}: {said}");
        let warning = text.find("\"content_warning\"").unwrap();
        for field in [content, "\"description\"", "\"location\"", "\"raw\""] {
            if let Some(at) = text.find(field) {
                assert!(warning < at, "{tool}: {field} before the warning");
            }
        }
    }
}

/// Absent means unset: a task with nothing but a title comes as its ids,
/// its title and the one sign of completeness.
#[tokio::test]
async fn a_plain_task_has_no_null_or_empty_field() {
    let (_s, c) = connect().await;
    let out = tasks(&c, json!({"text": "plumber"})).await;
    let listed = find(&out, "tasks", "summary", "Call plumber");
    let fields: Vec<&String> = listed.as_object().unwrap().keys().collect();
    assert_eq!(fields, ["id", "collection_id", "etag", "summary"]);
    assert_eq!(unset_fields(&out), [""; 0], "{out}");

    let t = get(&c, json!({"id": listed["id"]})).await;
    assert_eq!(unset_fields(&t), [""; 0], "{t}");
    let fields: Vec<&String> = t.as_object().unwrap().keys().collect();
    assert_eq!(
        fields,
        [
            "content_warning",
            "kind",
            "id",
            "collection_id",
            "etag",
            "summary",
            "truncated"
        ]
    );
    assert_eq!(t["truncated"], false);
}

/// What is set is still there: an event's alarms, and its other fields.
#[tokio::test]
async fn an_event_with_alarms_still_shows_them() {
    let (_s, c) = connect().await;
    let id = item_id(&c, "2026-08-05", "2026-08-06", "Coffee with Dana").await;
    let out = get(&c, json!({"id": id})).await;
    assert_eq!(unset_fields(&out), [""; 0], "{out}");
    assert_eq!(
        out["alarms"],
        json!([{"action": "display", "trigger": "-PT15M"}])
    );
    assert_eq!(out["location"], "Corner Café");
    assert_eq!(out["truncated"], false);
    for unset in [
        "description",
        "recurrence_rule",
        "exdates",
        "overrides",
        "organizer",
        "attendees",
        "all_day",
        "raw",
    ] {
        assert!(out.get(unset).is_none(), "{unset}: {out}");
    }
    // An invitation still names who is invited.
    let id = item_id(&c, "2026-08-12", "2026-08-13", "Project sync").await;
    let invited = get(&c, json!({"id": id})).await;
    assert_eq!(unset_fields(&invited), [""; 0], "{invited}");
    assert!(
        invited["attendees"]
            .as_array()
            .is_some_and(|a| !a.is_empty())
    );
    assert!(invited["organizer"]["email"].is_string(), "{invited}");
}

/// A list says that it is complete even when it is empty, and an all-day
/// event says that it is one.
#[tokio::test]
async fn lists_keep_their_list_and_the_signs_of_completeness() {
    let (_s, c) = connect().await;
    let none = tasks(&c, json!({"text": "no task says this"})).await;
    assert_eq!(none["tasks"], json!([]));
    assert_eq!(none["total"], 0);
    assert_eq!(none["truncated"], false);
    assert_eq!(unset_fields(&none), [""; 0], "{none}");
    let none = events(&c, json!({"from": "2031-01-01", "to": "2031-01-02"})).await;
    assert_eq!(none["events"], json!([]));
    assert_eq!(none["truncated"], false);
    let some = events(&c, json!({"from": "2026-01-01", "to": "2027-01-01"})).await;
    assert_eq!(unset_fields(&some), [""; 0], "{some}");
    let all_day: Vec<&Value> = some["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["all_day"] == true)
        .collect();
    assert!(!all_day.is_empty(), "{some}");
    assert!(!some.to_string().contains("\"all_day\":false"), "{some}");
}

/// `due_after` takes the instant itself in, `due_before` leaves it out;
/// either leaves out the tasks without a due date.
#[tokio::test]
async fn due_after_is_inclusive_and_due_before_exclusive() {
    let (_s, c) = connect().await;
    // A day: from its midnight (in the server's zone) up to the next.
    let day = tasks(
        &c,
        json!({"due_after": "2026-12-19", "due_before": "2026-12-20"}),
    )
    .await;
    assert_eq!(summaries(&day), ["Pick up parcel"], "due on that date");
    assert_eq!(day["total"], 1);
    // "Write report" is due at 09:00:00Z exactly.
    let from_it = tasks(&c, json!({"due_after": "2026-12-18T09:00:00Z"})).await;
    assert_eq!(
        summaries(&from_it),
        ["Write report", "Pick up parcel", "Buy milk"],
        "the instant itself is in, and undated tasks are out"
    );
    let after_it = tasks(&c, json!({"due_after": "2026-12-18T09:00:01Z"})).await;
    assert_eq!(summaries(&after_it), ["Pick up parcel", "Buy milk"]);
    let before_it = tasks(&c, json!({"due_before": "2026-12-18T09:00:00Z"})).await;
    assert_eq!(summaries(&before_it), [""; 0], "the instant itself is out");
    let up_to_it = tasks(&c, json!({"due_before": "2026-12-18T09:00:01Z"})).await;
    assert_eq!(summaries(&up_to_it), ["Write report"]);
    // A range that holds nothing is a mistake, and says so.
    for (after, before) in [("2026-12-20", "2026-12-19"), ("2026-12-19", "2026-12-19")] {
        let (err, out) = call(
            &c,
            "list_tasks",
            json!({"due_after": after, "due_before": before}),
        )
        .await;
        assert!(err, "{out}");
        assert_eq!(out["error"], "invalid_argument", "{out}");
    }
}

/// A task due on a date, not at a time, says so.
#[tokio::test]
async fn a_task_due_on_a_date_is_all_day() {
    let (_s, c) = connect().await;
    let out = tasks(&c, json!({})).await;
    let parcel = find(&out, "tasks", "summary", "Pick up parcel");
    assert_eq!(parcel["due"], "2026-12-19");
    assert_eq!(parcel["all_day"], true);
    let report = find(&out, "tasks", "summary", "Write report");
    assert!(report.get("all_day").is_none(), "due at a time: {report}");
    let plumber = find(&out, "tasks", "summary", "Call plumber");
    assert!(
        plumber.get("all_day").is_none(),
        "no date at all: {plumber}"
    );
    let read = get(&c, json!({"id": parcel["id"]})).await;
    assert_eq!(read["all_day"], true);
    let read = get(&c, json!({"id": report["id"]})).await;
    assert!(read.get("all_day").is_none(), "{read}");
}

/// A task due on a date is due all that day: asked in the afternoon for
/// what is due from now on, today's task is still in. `due_before` reads
/// the date as the start of its day, as it always did.
#[tokio::test]
async fn a_task_due_on_a_date_is_due_until_the_day_ends() {
    let (_s, c) = connect().await;
    // "Pick up parcel" is due on 2026-12-19, a date.
    let afternoon = tasks(&c, json!({"due_after": "2026-12-19T15:00:00"})).await;
    assert_eq!(summaries(&afternoon), ["Pick up parcel", "Buy milk"]);
    let last_second = tasks(&c, json!({"due_after": "2026-12-19T23:59:59"})).await;
    assert_eq!(summaries(&last_second), ["Pick up parcel", "Buy milk"]);
    let next_day = tasks(&c, json!({"due_after": "2026-12-20"})).await;
    assert_eq!(summaries(&next_day), ["Buy milk"], "the day is over");
    // The rest of that day, as a range.
    let rest = tasks(
        &c,
        json!({"due_after": "2026-12-19T15:00:00", "due_before": "2026-12-20"}),
    )
    .await;
    assert_eq!(summaries(&rest), ["Pick up parcel"]);
    // due_before: before the day begins is before the task is due.
    let before = tasks(&c, json!({"due_before": "2026-12-19"})).await;
    assert_eq!(summaries(&before), ["Write report"]);
    let during = tasks(&c, json!({"due_before": "2026-12-19T00:00:01"})).await;
    assert_eq!(summaries(&during), ["Write report", "Pick up parcel"]);
    // A task due at a time is compared at that time, as before.
    let timed = tasks(&c, json!({"due_after": "2026-12-18T10:00:01"})).await;
    assert_eq!(summaries(&timed), ["Pick up parcel", "Buy milk"]);
}
