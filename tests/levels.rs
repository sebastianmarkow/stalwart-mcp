//! A key's calendar and tasks levels: which tools it sees and may call, and
//! which stored items it may read, change and delete.

mod support;

use serde_json::{Value, json};
use support::server::{McpClient, TestServer, call, client, spawn, tool_names};

const EVENT_TOOLS: [&str; 3] = ["create_event", "list_events", "update_event"];
const TASK_TOOLS: [&str; 3] = ["create_task", "list_tasks", "update_task"];
const SHARED_TOOLS: [&str; 3] = ["delete_item", "get_item", "list_collections"];
const READ_TOOLS: [&str; 4] = ["get_item", "list_collections", "list_events", "list_tasks"];
const MAIL_READ_TOOLS: [&str; 4] = ["get_email", "get_thread", "list_mailboxes", "search_emails"];

fn sorted(groups: &[&[&str]]) -> Vec<String> {
    let mut all: Vec<String> = groups
        .iter()
        .flat_map(|g| g.iter().map(|t| t.to_string()))
        .collect();
    all.sort();
    all
}

/// A server whose Stalwart cannot be reached: what a key sees and what is
/// refused by its levels is decided before anything is asked of Stalwart.
async fn offline() -> TestServer {
    spawn("http://127.0.0.1:9", "alice@example.com", "unused", "").await
}

/// Arguments each calendar and task tool accepts, so a refusal is about
/// the key and not about the call.
fn valid_args(tool: &str) -> Value {
    match tool {
        "list_events" => json!({"from": "2027-01-01", "to": "2027-01-02"}),
        "create_event" => json!({"summary": "x", "start": "2027-01-01T10:00"}),
        "update_event" | "update_task" => json!({"id": "x", "etag": "x", "summary": "y"}),
        "create_task" => json!({"summary": "x"}),
        "get_item" => json!({"id": "x"}),
        "delete_item" => json!({"id": "x", "etag": "x"}),
        _ => json!({}),
    }
}

async fn error_of(c: &McpClient, tool: &str) -> String {
    let (err, out) = call(c, tool, valid_args(tool)).await;
    assert!(err, "{tool}: {out}");
    out["error"].as_str().unwrap_or_default().to_string()
}

#[tokio::test]
async fn tasks_key_lists_no_event_tools() {
    let s = offline().await;
    let c = client(&s, &s.tasks_key).await;
    assert_eq!(tool_names(&c).await, sorted(&[&TASK_TOOLS, &SHARED_TOOLS]));
    for tool in EVENT_TOOLS {
        assert_eq!(error_of(&c, tool).await, "not_permitted", "{tool}");
    }
}

#[tokio::test]
async fn calendar_key_lists_no_task_tools() {
    let s = offline().await;
    let c = client(&s, &s.calendar_key).await;
    assert_eq!(tool_names(&c).await, sorted(&[&EVENT_TOOLS, &SHARED_TOOLS]));
    for tool in TASK_TOOLS {
        assert_eq!(error_of(&c, tool).await, "not_permitted", "{tool}");
    }
}

#[tokio::test]
async fn mail_only_key_lists_no_calendar_tools() {
    let s = offline().await;
    let c = client(&s, &s.mail_only_key).await;
    assert_eq!(tool_names(&c).await, sorted(&[&MAIL_READ_TOOLS]));
    for tool in EVENT_TOOLS {
        assert_eq!(error_of(&c, tool).await, "not_permitted", "{tool}");
    }
    for tool in TASK_TOOLS {
        assert_eq!(error_of(&c, tool).await, "not_permitted", "{tool}");
    }
    // The tools of both sides: a key with neither has no calendar.
    for tool in SHARED_TOOLS {
        assert_eq!(error_of(&c, tool).await, "not_permitted", "{tool}");
    }
    let (_, out) = call(&c, "list_events", valid_args("list_events")).await;
    assert_eq!(out["message"], "this key has no access to the calendar");
    let (_, out) = call(&c, "list_tasks", json!({})).await;
    assert_eq!(out["message"], "this key has no access to tasks");
}

const CONTACTS_READ_TOOLS: [&str; 2] = ["get_contact", "search_contacts"];
const CONTACTS_WRITE_TOOLS: [&str; 3] = ["create_contact", "delete_contact", "update_contact"];

/// Contacts are a side of their own: a key for them sees nothing else, and
/// no other key sees them, whatever else it may do.
#[tokio::test]
async fn contacts_are_seen_by_keys_with_a_contacts_level_only() {
    let s = offline().await;
    let writer = client(&s, &s.contacts_key).await;
    assert_eq!(
        tool_names(&writer).await,
        sorted(&[&CONTACTS_READ_TOOLS, &CONTACTS_WRITE_TOOLS])
    );
    for tool in ["list_events", "list_tasks", "get_item", "search_emails"] {
        assert_eq!(error_of(&writer, tool).await, "not_permitted", "{tool}");
    }
    let reader = client(&s, &s.contacts_read_key).await;
    assert_eq!(tool_names(&reader).await, sorted(&[&CONTACTS_READ_TOOLS]));
    for tool in CONTACTS_WRITE_TOOLS {
        let (_, out) = call(&reader, tool, json!({"id": "b", "etag": "x"})).await;
        assert_eq!(out["error"], "not_permitted", "{tool}: {out}");
        assert!(out["message"].as_str().unwrap().contains("no write level"));
    }
    for key in [&s.key, &s.mail_send_key, &s.mail_only_key] {
        let c = client(&s, key).await;
        let names = tool_names(&c).await;
        assert!(!names.iter().any(|n| n.contains("contact")), "{names:?}");
        for tool in CONTACTS_READ_TOOLS.iter().chain(&CONTACTS_WRITE_TOOLS) {
            let (_, out) = call(&c, tool, json!({"id": "b", "etag": "x"})).await;
            assert_eq!(out["error"], "not_permitted", "{tool}: {out}");
            assert_eq!(out["message"], "this key has no access to contacts");
        }
    }
}

/// Keys with the same level on both sides.
#[tokio::test]
async fn keys_with_both_sides() {
    let s = offline().await;
    let full = client(&s, &s.key).await;
    assert_eq!(
        tool_names(&full).await,
        sorted(&[&EVENT_TOOLS, &TASK_TOOLS, &SHARED_TOOLS])
    );
    let reader = client(&s, &s.read_key).await;
    assert_eq!(tool_names(&reader).await, sorted(&[&READ_TOOLS]));
    for tool in [
        "create_event",
        "create_task",
        "update_event",
        "update_task",
        "delete_item",
    ] {
        assert_eq!(error_of(&reader, tool).await, "not_permitted", "{tool}");
    }
    let mail = client(&s, &s.mail_key).await;
    assert_eq!(
        tool_names(&mail).await,
        sorted(&[&READ_TOOLS, &MAIL_READ_TOOLS])
    );
    assert_eq!(error_of(&mail, "delete_item").await, "not_permitted");
}

/// A side that can only be read: its write tools are hidden and refused
/// as `read_only_key`, the other side's are there.
#[tokio::test]
async fn planner_key_writes_events_and_reads_tasks() {
    let s = offline().await;
    let c = client(&s, &s.planner_key).await;
    assert_eq!(
        tool_names(&c).await,
        sorted(&[&EVENT_TOOLS, &SHARED_TOOLS, &["list_tasks"]])
    );
    for tool in ["create_task", "update_task"] {
        assert_eq!(error_of(&c, tool).await, "not_permitted", "{tool}");
    }
}

// ---- stored items, against a live Stalwart ---------------------------------

use support::stalwart::{Creds, TestStalwart, shared};

static COLLECTIONS: tokio::sync::OnceCell<()> = tokio::sync::OnceCell::const_new();

const DEFAULT: &str = "Stalwart Calendar (alice@example.com)";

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
                let (status, _, _) = s
                    .raw(Creds::Account, "MKCALENDAR", &path, Some(&body), &[])
                    .await;
                assert_eq!(status, 201, "MKCALENDAR {dir}");
            }
        })
        .await;
    s
}

/// A server on the live Stalwart, and a client for each key the tests use.
struct Keys {
    _server: TestServer,
    full: McpClient,
    calendar: McpClient,
    tasks: McpClient,
    planner: McpClient,
    reader: McpClient,
}

async fn keys_with(extra_toml: &str) -> Keys {
    let s = stalwart().await;
    let server = spawn(s.http_base.as_str(), &s.user, &s.app_password, extra_toml).await;
    Keys {
        full: client(&server, &server.key).await,
        calendar: client(&server, &server.calendar_key).await,
        tasks: client(&server, &server.tasks_key).await,
        planner: client(&server, &server.planner_key).await,
        reader: client(&server, &server.read_key).await,
        _server: server,
    }
}

async fn keys() -> Keys {
    keys_with("").await
}

async fn ok(c: &McpClient, tool: &str, args: Value) -> Value {
    let (err, out) = call(c, tool, args).await;
    assert!(!err, "{tool}: {out}");
    out
}

/// The error a call ends in, as the client receives it.
async fn refused(c: &McpClient, tool: &str, args: Value) -> Value {
    let (err, out) = call(c, tool, args).await;
    assert!(err, "{tool} went through: {out}");
    out
}

async fn collections(c: &McpClient) -> Vec<(String, Value)> {
    let out = ok(c, "list_collections", json!({})).await;
    let mut all: Vec<(String, Value)> = out["collections"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| (x["name"].as_str().unwrap().to_string(), x["holds"].clone()))
        .collect();
    all.sort_by(|a, b| a.0.cmp(&b.0));
    all
}

async fn collection_id(c: &McpClient, name: &str) -> String {
    let out = ok(c, "list_collections", json!({})).await;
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

/// An event in the mixed default calendar, made with the full key:
/// (id, etag). Its text is what no tasks key may see.
async fn event(k: &Keys, summary: &str) -> (String, String) {
    let default = collection_id(&k.full, DEFAULT).await;
    let e = ok(
        &k.full,
        "create_event",
        json!({"collection_id": default, "summary": summary, "start": "2027-03-01T10:00",
            "description": format!("notes of {summary}"), "location": format!("room of {summary}")}),
    )
    .await;
    (
        e["id"].as_str().unwrap().to_string(),
        e["etag"].as_str().unwrap().to_string(),
    )
}

/// A task in the mixed default calendar, made with the full key.
async fn task(k: &Keys, summary: &str) -> (String, String) {
    let default = collection_id(&k.full, DEFAULT).await;
    let t = ok(
        &k.full,
        "create_task",
        json!({"collection_id": default, "summary": summary,
            "description": format!("notes of {summary}")}),
    )
    .await;
    (
        t["id"].as_str().unwrap().to_string(),
        t["etag"].as_str().unwrap().to_string(),
    )
}

/// The item as the full key reads it now.
async fn current(k: &Keys, id: &str) -> Value {
    ok(&k.full, "get_item", json!({"id": id, "raw": true})).await
}

/// Nothing of the item is in what the refused caller got.
fn assert_silent(out: &Value, summary: &str) {
    let text = out.to_string();
    for part in [summary, "notes of", "room of", "BEGIN:", "etag"] {
        assert!(!text.contains(part), "{part:?} in {text}");
    }
    let fields: Vec<&String> = out.as_object().unwrap().keys().collect();
    assert_eq!(fields, ["error", "message"], "{out}");
}

/// What `c` gets for a call that names an item its levels do not reach:
/// `not_found`, and word for word what an id that does not exist gets.
async fn not_there(c: &McpClient, tool: &str, args: Value) -> Value {
    let out = refused(c, tool, args.clone()).await;
    assert_eq!(out["error"], "not_found", "{tool}: {out}");
    let mut missing = args;
    missing["id"] = json!("default/no-such-item");
    assert_eq!(out, refused(c, tool, missing).await, "{tool}");
    // It says which argument it is about, and nothing of what is there.
    let message = out["message"].as_str().unwrap();
    assert!(message.starts_with("id: no such event or task;"), "{out}");
    out
}

#[tokio::test]
async fn tasks_key_cannot_read_an_event() {
    let k = keys().await;
    let (id, _) = event(&k, "Salary talk").await;
    for args in [
        json!({"id": id}),
        json!({"id": id, "raw": true}),
        json!({"id": id, "raw": false}),
    ] {
        let out = not_there(&k.tasks, "get_item", args).await;
        assert_silent(&out, "Salary talk");
    }
}

#[tokio::test]
async fn tasks_key_cannot_delete_an_event() {
    let k = keys().await;
    let (id, etag) = event(&k, "Board meeting").await;
    // With the right etag, with a wrong one, and for the whole series: the
    // answer is the same, so it tells nothing about the event.
    for args in [
        json!({"id": id, "etag": etag}),
        json!({"id": id, "etag": "\"guess\""}),
        json!({"id": id, "etag": etag, "whole_series": true}),
    ] {
        let out = not_there(&k.tasks, "delete_item", args).await;
        assert_silent(&out, "Board meeting");
    }
    let now = current(&k, &id).await;
    assert_eq!(now["summary"], "Board meeting");
    assert_eq!(now["etag"], etag, "untouched");
}

#[tokio::test]
async fn calendar_key_cannot_read_or_delete_a_task() {
    let k = keys().await;
    let (id, etag) = task(&k, "Call the lawyer").await;
    for args in [json!({"id": id}), json!({"id": id, "raw": true})] {
        let out = not_there(&k.calendar, "get_item", args).await;
        assert_silent(&out, "Call the lawyer");
    }
    for args in [
        json!({"id": id, "etag": etag}),
        json!({"id": id, "etag": "\"guess\""}),
    ] {
        let out = not_there(&k.calendar, "delete_item", args).await;
        assert_silent(&out, "Call the lawyer");
    }
    let now = current(&k, &id).await;
    assert_eq!(now["summary"], "Call the lawyer");
    assert_eq!(now["etag"], etag, "untouched");
}

#[tokio::test]
async fn update_task_on_an_event_is_refused() {
    let k = keys().await;
    let (id, etag) = event(&k, "Offsite").await;
    // The full key is told which tool the id is for. The key without a
    // calendar level learns nothing: for it the event is not there.
    for etag in [etag.as_str(), "\"guess\""] {
        let args = json!({"id": id, "etag": etag, "summary": "Hijacked", "status": "completed"});
        let out = refused(&k.full, "update_task", args.clone()).await;
        assert_eq!(out["error"], "invalid_argument", "{out}");
        assert_silent(&out, "Offsite");
        let out = not_there(&k.tasks, "update_task", args).await;
        assert_silent(&out, "Offsite");
    }
    let now = current(&k, &id).await;
    assert_eq!(now["summary"], "Offsite");
    assert_eq!(now["etag"], etag, "untouched");
}

#[tokio::test]
async fn update_event_on_a_task_is_refused() {
    let k = keys().await;
    let (id, etag) = task(&k, "Renew passport").await;
    for etag in [etag.as_str(), "\"guess\""] {
        let args = json!({"id": id, "etag": etag, "summary": "Hijacked"});
        let out = refused(&k.full, "update_event", args.clone()).await;
        assert_eq!(out["error"], "invalid_argument", "{out}");
        assert_silent(&out, "Renew passport");
        let out = not_there(&k.calendar, "update_event", args).await;
        assert_silent(&out, "Renew passport");
    }
    let now = current(&k, &id).await;
    assert_eq!(now["summary"], "Renew passport");
    assert_eq!(now["etag"], etag, "untouched");
}

#[tokio::test]
async fn read_side_cannot_delete() {
    let k = keys().await;
    let (id, etag) = task(&k, "Water the plants").await;
    // The planner reads tasks ...
    let seen = ok(&k.planner, "get_item", json!({"id": id, "raw": true})).await;
    assert_eq!(seen["summary"], "Water the plants");
    // ... and deletes events, but no task.
    for etag in [etag.as_str(), "\"guess\""] {
        let out = refused(&k.planner, "delete_item", json!({"id": id, "etag": etag})).await;
        assert_eq!(out["error"], "not_permitted", "{out}");
        assert_silent(&out, "Water the plants");
    }
    assert_eq!(current(&k, &id).await["etag"], etag, "untouched");
    let (event_id, event_etag) = event(&k, "Planner's own").await;
    ok(
        &k.planner,
        "delete_item",
        json!({"id": event_id, "etag": event_etag}),
    )
    .await;
}

#[tokio::test]
async fn collections_are_filtered() {
    let k = keys().await;
    let both = json!(["events", "tasks"]);
    let all = vec![
        ("Chores".to_string(), json!(["tasks"])),
        (DEFAULT.to_string(), both.clone()),
        ("Work".to_string(), json!(["events"])),
    ];
    assert_eq!(
        collections(&k.tasks).await,
        [
            ("Chores".to_string(), json!(["tasks"])),
            (DEFAULT.to_string(), json!(["tasks"])),
        ]
    );
    assert_eq!(
        collections(&k.calendar).await,
        [
            (DEFAULT.to_string(), json!(["events"])),
            ("Work".to_string(), json!(["events"])),
        ]
    );
    // A key that reads both sides sees what it saw before the levels.
    for c in [&k.full, &k.reader, &k.planner] {
        assert_eq!(collections(c).await, all);
    }
}

#[tokio::test]
async fn refused_delete_gives_the_count_back() {
    let k = keys_with("limits = { deletes_per_day = 1 }").await;
    let (event_id, event_etag) = event(&k, "Not yours").await;
    let (task_id, task_etag) = task(&k, "Yours").await;
    for _ in 0..3 {
        not_there(
            &k.tasks,
            "delete_item",
            json!({"id": event_id, "etag": event_etag}),
        )
        .await;
    }
    // The one deletion of the day is still there.
    ok(
        &k.tasks,
        "delete_item",
        json!({"id": task_id, "etag": task_etag}),
    )
    .await;
    let out = refused(
        &k.tasks,
        "delete_item",
        json!({"id": event_id, "etag": event_etag}),
    )
    .await;
    assert_eq!(out["reason"], "limit_reached", "{out}");
    assert_eq!(current(&k, &event_id).await["summary"], "Not yours");
}

/// The checks leave a key its own side: a tasks key works with tasks in
/// the calendar it shares with events, a calendar key with events.
#[tokio::test]
async fn each_key_works_on_its_own_side() {
    let k = keys().await;
    let default = collection_id(&k.tasks, DEFAULT).await;
    let t = ok(
        &k.tasks,
        "create_task",
        json!({"collection_id": default, "summary": "Own task"}),
    )
    .await;
    let id = t["id"].as_str().unwrap();
    let read = ok(&k.tasks, "get_item", json!({"id": id, "raw": true})).await;
    assert!(read["raw"].as_str().unwrap().contains("BEGIN:VTODO"));
    let changed = ok(
        &k.tasks,
        "update_task",
        json!({"id": id, "etag": read["etag"], "status": "completed"}),
    )
    .await;
    assert_eq!(changed["status"], "completed");
    let listed = ok(&k.tasks, "list_tasks", json!({"status": "all"})).await;
    assert!(listed.to_string().contains("Own task"), "{listed}");
    ok(
        &k.tasks,
        "delete_item",
        json!({"id": id, "etag": changed["etag"]}),
    )
    .await;

    let default = collection_id(&k.calendar, DEFAULT).await;
    let e = ok(
        &k.calendar,
        "create_event",
        json!({"collection_id": default, "summary": "Own event", "start": "2027-03-02T10:00"}),
    )
    .await;
    let id = e["id"].as_str().unwrap();
    let read = ok(&k.calendar, "get_item", json!({"id": id, "raw": true})).await;
    assert!(read["raw"].as_str().unwrap().contains("BEGIN:VEVENT"));
    let changed = ok(
        &k.calendar,
        "update_event",
        json!({"id": id, "etag": read["etag"], "summary": "Own event, moved"}),
    )
    .await;
    assert_eq!(changed["summary"], "Own event, moved");
    ok(
        &k.calendar,
        "delete_item",
        json!({"id": id, "etag": changed["etag"]}),
    )
    .await;
}

/// A collection a key does not see in list_collections does not exist
/// for it: naming it gives what a collection that is not there gives.
#[tokio::test]
async fn a_hidden_collection_is_not_found() {
    let k = keys().await;
    let work = collection_id(&k.full, "Work").await;
    let chores = collection_id(&k.full, "Chores").await;
    let nowhere = "nope".to_string();
    let range = json!({"from": "2027-03-01", "to": "2027-03-02"});
    let with = |mut args: Value, id: &str| {
        args["collection_ids"] = json!([id]);
        args
    };
    // The tasks key and the events-only calendar.
    for id in [&work, &nowhere] {
        let out = refused(&k.tasks, "list_tasks", with(json!({}), id)).await;
        assert_eq!(
            out,
            refused(&k.tasks, "list_tasks", with(json!({}), &nowhere)).await
        );
        assert_eq!(out["error"], "not_found", "{out}");
        let out = refused(
            &k.tasks,
            "create_task",
            json!({"collection_id": id, "summary": "x"}),
        )
        .await;
        assert_eq!(out["error"], "not_found", "{out}");
        assert!(!out.to_string().contains("Work"), "{out}");
        assert_eq!(
            out,
            refused(
                &k.tasks,
                "create_task",
                json!({"collection_id": nowhere, "summary": "x"}),
            )
            .await
        );
    }
    // The calendar key and the tasks-only list.
    for id in [&chores, &nowhere] {
        let out = refused(&k.calendar, "list_events", with(range.clone(), id)).await;
        assert_eq!(out["error"], "not_found", "{out}");
        let out = refused(
            &k.calendar,
            "create_event",
            json!({"collection_id": id, "summary": "x", "start": "2027-03-01T10:00"}),
        )
        .await;
        assert_eq!(out["error"], "not_found", "{out}");
        assert!(!out.to_string().contains("Chores"), "{out}");
    }
    // Among several ids, one hidden collection is enough.
    let default = collection_id(&k.tasks, DEFAULT).await;
    let out = refused(
        &k.tasks,
        "list_tasks",
        json!({"collection_ids": [default, work]}),
    )
    .await;
    assert_eq!(out["error"], "not_found", "{out}");
    // Keys that see the collection are answered as before the levels: an
    // empty list, and a create that names the collection.
    for c in [&k.full, &k.reader, &k.planner] {
        let out = ok(c, "list_tasks", with(json!({}), &work)).await;
        assert_eq!(out["tasks"], json!([]), "{out}");
        let out = ok(c, "list_events", with(range.clone(), &chores)).await;
        assert_eq!(out["events"], json!([]), "{out}");
    }
    let out = refused(
        &k.full,
        "create_task",
        json!({"collection_id": work, "summary": "x"}),
    )
    .await;
    assert_eq!(out["error"], "invalid_argument", "{out}");
    assert!(
        out["message"].as_str().unwrap().contains("\"Work\""),
        "{out}"
    );
}

/// A created item gets a random id: a second, identical create makes a
/// second item, and nothing of the request is in the id. The id is short:
/// the collection and twelve letters and digits.
#[tokio::test]
async fn a_created_item_gets_a_random_id() {
    let k = keys().await;
    let default = collection_id(&k.full, DEFAULT).await;
    let request =
        json!({"collection_id": default, "summary": "Dentist", "start": "2027-05-05T09:00"});
    let first = ok(&k.full, "create_event", request.clone()).await;
    let second = ok(&k.full, "create_event", request).await;
    assert_ne!(first["id"], second["id"]);
    for created in [&first, &second] {
        assert!(created.get("existing").is_none(), "{created}");
        let id = created["id"].as_str().unwrap();
        let name = id
            .strip_prefix("default/")
            .unwrap_or_else(|| panic!("{id}"));
        assert_eq!(name.len(), 12, "{name}");
        assert!(name.bytes().all(|b| b.is_ascii_alphanumeric()), "{name}");
    }
}

/// Stalwart stores objects that are neither an event nor a task (a
/// journal entry). Only a key with both sides may read or delete one.
#[tokio::test]
async fn an_item_of_neither_side_needs_both() {
    let s = stalwart().await;
    let k = keys().await;
    let journal = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//test//EN\r\nBEGIN:VJOURNAL\r\n\
        UID:journal-1\r\nDTSTAMP:20261201T000000Z\r\nSUMMARY:Dear diary\r\nEND:VJOURNAL\r\n\
        END:VCALENDAR\r\n";
    let path = format!("{}default/journal-1.ics", s.calendar_home());
    let (status, body, etag) = s
        .raw(
            Creds::Account,
            "PUT",
            &path,
            Some(journal),
            &[("Content-Type", "text/calendar")],
        )
        .await;
    assert_eq!(status, 201, "{body}");
    let id = "default/journal-1";
    let etag = etag.unwrap_or_default();
    for c in [&k.tasks, &k.calendar] {
        let out = not_there(c, "get_item", json!({"id": id, "raw": true})).await;
        assert_silent(&out, "Dear diary");
        let out = not_there(c, "delete_item", json!({"id": id, "etag": etag})).await;
        assert_silent(&out, "Dear diary");
    }
    // The planner has both sides, but tasks only to read.
    let out = refused(&k.planner, "delete_item", json!({"id": id, "etag": etag})).await;
    assert_eq!(out["error"], "not_permitted", "{out}");
    let (status, _, _) = s.raw(Creds::Account, "GET", &path, None, &[]).await;
    assert_eq!(status, 200, "still there");
    // As before the levels: not an item to read, but the full key deletes it.
    let out = refused(&k.full, "get_item", json!({"id": id})).await;
    assert_eq!(out["error"], "not_found", "{out}");
    let out = ok(&k.full, "delete_item", json!({"id": id, "etag": etag})).await;
    assert_eq!(out, json!({"deleted": id}), "nothing of what it held");
}

/// One calendar object holds events or tasks, never both: Stalwart
/// refuses the mix, so an item belongs to one side.
#[tokio::test]
async fn stalwart_refuses_an_object_with_an_event_and_a_task() {
    let s = stalwart().await;
    let mixed = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//test//EN\r\nBEGIN:VEVENT\r\n\
        UID:mixed-1\r\nDTSTAMP:20261201T000000Z\r\nDTSTART:20270401T090000Z\r\n\
        DTEND:20270401T100000Z\r\nSUMMARY:Event half\r\nEND:VEVENT\r\nBEGIN:VTODO\r\n\
        UID:mixed-1\r\nDTSTAMP:20261201T000000Z\r\nSUMMARY:Task half\r\nEND:VTODO\r\n\
        END:VCALENDAR\r\n";
    let path = format!("{}default/mixed-1.ics", s.calendar_home());
    let (status, body, _) = s
        .raw(
            Creds::Account,
            "PUT",
            &path,
            Some(mixed),
            &[("Content-Type", "text/calendar")],
        )
        .await;
    assert_eq!(status, 412, "{body}");
    assert!(body.contains("valid-calendar-object-resource"), "{body}");
}

/// The list tools return their own side only, also from the calendar that
/// holds both and with a text filter that matches the other side.
#[tokio::test]
async fn list_tools_return_no_item_of_the_other_side() {
    let k = keys().await;
    let default = collection_id(&k.full, DEFAULT).await;
    ok(
        &k.full,
        "create_event",
        json!({"collection_id": default, "summary": "Zanzibar flight",
            "description": "seat for Zanzibar", "start": "2027-07-01T10:00"}),
    )
    .await;
    ok(
        &k.full,
        "create_task",
        json!({"collection_id": default, "summary": "Quokka feeding",
            "description": "carrots for the Quokka", "due": "2027-07-01"}),
    )
    .await;
    let range = json!({"from": "2027-07-01", "to": "2027-07-02", "collection_ids": [default]});
    let with_text = |mut args: Value, text: &str| {
        args["text"] = json!(text);
        args
    };
    // The full key finds each with its own tool (the filters do match).
    let all_tasks = json!({"status": "all", "collection_ids": [default]});
    let found = ok(
        &k.full,
        "list_tasks",
        with_text(all_tasks.clone(), "Quokka"),
    )
    .await;
    assert_eq!(found["tasks"].as_array().unwrap().len(), 1, "{found}");
    let found = ok(&k.full, "list_events", with_text(range.clone(), "Zanzibar")).await;
    assert_eq!(found["events"].as_array().unwrap().len(), 1, "{found}");
    // Each tool, asked for the other side's words: nothing, for any key.
    for c in [&k.tasks, &k.full, &k.planner] {
        for text in ["Zanzibar", "seat for"] {
            let out = ok(c, "list_tasks", with_text(all_tasks.clone(), text)).await;
            assert_eq!(out["tasks"], json!([]), "{text}: {out}");
            assert_eq!(out["total"], 0, "{text}: {out}");
        }
    }
    for c in [&k.calendar, &k.full, &k.planner] {
        for text in ["Quokka", "carrots"] {
            let out = ok(c, "list_events", with_text(range.clone(), text)).await;
            assert_eq!(out["events"], json!([]), "{text}: {out}");
        }
    }
    // Without a filter, the one-sided keys see nothing of the other side.
    let out = ok(&k.tasks, "list_tasks", all_tasks).await;
    assert!(out.to_string().contains("Quokka feeding"), "{out}");
    assert!(!out.to_string().contains("Zanzibar"), "{out}");
    let out = ok(&k.calendar, "list_events", range).await;
    assert!(out.to_string().contains("Zanzibar flight"), "{out}");
    assert!(!out.to_string().contains("Quokka"), "{out}");
}

/// What is stored under an id decides, each time: an id a key held while
/// it was a task is closed to it once an event is stored there.
#[tokio::test]
async fn an_item_that_changes_kind_changes_sides() {
    let s = stalwart().await;
    let k = keys().await;
    let wrap = |inner: &str| {
        format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//test//EN\r\n{inner}END:VCALENDAR\r\n")
    };
    let as_task = wrap(
        "BEGIN:VTODO\r\nUID:flip-1\r\nDTSTAMP:20261201T000000Z\r\nSUMMARY:Flip as task\r\n\
         END:VTODO\r\n",
    );
    let as_event = wrap(
        "BEGIN:VEVENT\r\nUID:flip-1\r\nDTSTAMP:20261201T000000Z\r\nDTSTART:20270801T090000Z\r\n\
         DTEND:20270801T100000Z\r\nSUMMARY:Flip as event\r\nEND:VEVENT\r\n",
    );
    let path = format!("{}default/flip-1.ics", s.calendar_home());
    let put = |body: String| {
        let path = path.clone();
        async move {
            let (status, text, _) = s
                .raw(
                    Creds::Account,
                    "PUT",
                    &path,
                    Some(&body),
                    &[("Content-Type", "text/calendar")],
                )
                .await;
            assert!(status == 201 || status == 204, "PUT: {status} {text}");
        }
    };
    let id = "default/flip-1";
    put(as_task).await;
    // A task: the tasks key reads it and holds its etag.
    let held = ok(&k.tasks, "get_item", json!({"id": id})).await;
    assert_eq!(held["kind"], "task");
    not_there(&k.calendar, "get_item", json!({"id": id})).await;

    // The same name and UID, now an event.
    put(as_event).await;
    let now = current(&k, id).await;
    assert_eq!(now["kind"], "event");
    for etag in [&held["etag"], &now["etag"]] {
        for (tool, args) in [
            ("get_item", json!({"id": id, "raw": true})),
            ("delete_item", json!({"id": id, "etag": etag})),
            (
                "update_task",
                json!({"id": id, "etag": etag, "status": "completed"}),
            ),
        ] {
            let out = not_there(&k.tasks, tool, args).await;
            assert_silent(&out, "Flip as event");
        }
    }
    let after = current(&k, id).await;
    assert_eq!(after["etag"], now["etag"], "untouched");
    assert_eq!(after["summary"], "Flip as event");
    // And it is the calendar key's now.
    let seen = ok(&k.calendar, "get_item", json!({"id": id})).await;
    assert_eq!(seen["summary"], "Flip as event");

    // Back to a task: closed to the calendar key, with the etag it held.
    put(wrap(
        "BEGIN:VTODO\r\nUID:flip-1\r\nDTSTAMP:20261201T000000Z\r\nSUMMARY:Flip back\r\n\
         END:VTODO\r\n",
    ))
    .await;
    for (tool, args) in [
        ("get_item", json!({"id": id})),
        ("delete_item", json!({"id": id, "etag": seen["etag"]})),
        (
            "update_event",
            json!({"id": id, "etag": seen["etag"], "summary": "Hijacked"}),
        ),
    ] {
        let out = not_there(&k.calendar, tool, args).await;
        assert_silent(&out, "Flip back");
    }
    assert_eq!(current(&k, id).await["summary"], "Flip back");
}
