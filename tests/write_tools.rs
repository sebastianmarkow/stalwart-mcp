//! The write path against a live Stalwart (its own container).

mod support;

use serde_json::{Value, json};
use stalwart_mcp::caldav::{CalDav, Precondition, slots};
use stalwart_mcp::config::{Secret, StalwartConfig};
use stalwart_mcp::error::ToolError;
use support::server::{McpClient, TestServer, call, client, fails, ok, spawn};
use support::stalwart::{Creds, TestStalwart, shared};

async fn dav(s: &TestStalwart) -> CalDav {
    let cfg = StalwartConfig {
        url: s.http_base.clone(),
        username: s.user.clone(),
        password: Secret::new(s.app_password.clone()),
    };
    CalDav::connect_with(&cfg, std::sync::Arc::default(), slots())
        .await
        .expect("connect")
}

fn ics(uid: &str, summary: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//test//EN\r\nBEGIN:VEVENT\r\nUID:{uid}\r\nDTSTAMP:20261201T000000Z\r\nDTSTART:20270401T090000Z\r\nDTEND:20270401T100000Z\r\nSUMMARY:{summary}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
    )
}

/// A create never overwrites: a put with `If-None-Match` on a name that is
/// taken is a conflict, whether the new text has the stored UID or another,
/// and what is stored stays.
#[tokio::test]
async fn put_on_a_taken_name_conflicts_and_overwrites_nothing() {
    let s = shared().await;
    let d = dav(s).await;
    let href = format!("{}default/put-taken.ics", d.home());
    d.put(&href, &ics("put-taken", "first"), Precondition::IfNoneMatch)
        .await
        .unwrap();
    for (uid, summary) in [("put-taken", "second"), ("put-taken-2", "third")] {
        let again = d
            .put(&href, &ics(uid, summary), Precondition::IfNoneMatch)
            .await;
        assert_eq!(again, Err(ToolError::Conflict), "{uid}");
        let stored = d.get(&href).await.unwrap().text;
        assert!(stored.contains("SUMMARY:first"), "{uid}: {stored}");
    }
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
        d.get(&href).await.unwrap().text.contains("SUMMARY:b"),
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

/// The client's own path check, below the id layer: a path the URL parser
/// would rewrite (dot segments, also percent-encoded) is never sent.
#[tokio::test]
async fn client_refuses_paths_the_url_parser_would_rewrite() {
    let s = shared().await;
    let d = dav(s).await;
    for rel in [
        "default/../default/x.ics",
        "default/%2e%2e/default/x.ics",
        "default/./x.ics",
    ] {
        let r = d.get(&format!("{}{rel}", d.home())).await;
        assert_eq!(r.err(), Some(ToolError::InvalidId), "{rel}");
    }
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

#[tokio::test]
async fn create_event_then_list_and_get() {
    let (_s, c) = connect().await;
    let work = collection_id(&c, "Work").await;
    let created = ok(
        &c,
        "create_event",
        json!({
            "collection_id": work, "summary": "Design review", "start": "2027-02-01T14:00",
            "end": "2027-02-01T14:45", "location": "Room 2", "alarms": [10]
        }),
    )
    .await;
    assert_eq!(created["summary"], "Design review");
    assert_eq!(created["start"], "2027-02-01T14:00:00+01:00");
    assert_eq!(created["end"], "2027-02-01T14:45:00+01:00");
    assert_eq!(created["time_zone"], "Europe/Berlin");
    // A write result is short: the ids and the core fields as stored.
    let fields: Vec<&String> = created.as_object().unwrap().keys().collect();
    assert_eq!(
        fields,
        [
            "content_warning",
            "id",
            "etag",
            "summary",
            "start",
            "end",
            "time_zone",
            "set"
        ]
    );
    // The rest is stored all the same: `set` names it, without its
    // values, and get_item has it.
    assert_eq!(
        created["set"],
        json!(["summary", "start", "end", "time_zone", "location", "alarms"])
    );
    let read = ok(&c, "get_item", json!({"id": created["id"]})).await;
    assert_eq!(read["collection_id"], work);
    assert_eq!(read["location"], "Room 2");
    assert_eq!(read["etag"], created["etag"]);
    assert_eq!(
        read["alarms"],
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
    assert_eq!(e["alarm_count"], 1);
    assert_eq!(e["location"], "Room 2");
}

/// `set` names the fields a new item has, in the tool's parameter
/// names: those the call gave and those it left to their defaults. A
/// field the call gave that is not stored is not named.
#[tokio::test]
async fn a_create_names_the_fields_it_set() {
    let (_s, c) = connect().await;
    let work = collection_id(&c, "Work").await;
    let chores = collection_id(&c, "Chores").await;
    let event = |more: Value| {
        let mut args = json!({"collection_id": work, "summary": "Set fields"});
        for (name, value) in more.as_object().unwrap() {
            args[name] = value.clone();
        }
        args
    };
    // Start alone: the end and the zone are the defaults, and stored.
    let out = ok(
        &c,
        "create_event",
        event(json!({"start": "2027-07-01T09:00"})),
    )
    .await;
    assert_eq!(out["set"], json!(["summary", "start", "end", "time_zone"]));
    // Everything.
    let out = ok(
        &c,
        "create_event",
        event(json!({
            "start": "2027-07-02T09:00", "end": "2027-07-02T10:00", "time_zone": "Europe/Lisbon",
            "location": "Room 4", "description": "Bring the plan",
            "recurrence_rule": "FREQ=WEEKLY;COUNT=2", "alarms": [5, 60]
        })),
    )
    .await;
    assert_eq!(
        out["set"],
        json!([
            "summary",
            "start",
            "end",
            "time_zone",
            "location",
            "description",
            "recurrence_rule",
            "alarms"
        ])
    );
    // No value the result did not have before.
    let text = out.to_string();
    for value in ["Room 4", "Bring the plan", "FREQ=WEEKLY", "PT5M"] {
        assert!(!text.contains(value), "{value} in {text}");
    }
    // An all-day event is stored without a zone, whatever the call said;
    // an empty text and no alarms are not stored.
    let out = ok(
        &c,
        "create_event",
        event(json!({
            "start": "2027-07-03", "time_zone": "Europe/Lisbon", "location": "", "alarms": []
        })),
    )
    .await;
    assert_eq!(out["set"], json!(["summary", "start", "end"]));
    // Tasks: the status a new task gets is no parameter of create_task.
    let out = ok(
        &c,
        "create_task",
        json!({"collection_id": chores, "summary": "Bare"}),
    )
    .await;
    assert_eq!(out["set"], json!(["summary"]));
    let out = ok(
        &c,
        "create_task",
        json!({
            "collection_id": chores, "summary": "Full", "due": "2027-07-05",
            "start": "2027-07-04", "priority": 3, "description": "With care"
        }),
    )
    .await;
    assert_eq!(
        out["set"],
        json!(["summary", "due", "start", "priority", "description"])
    );
    assert!(!out.to_string().contains("With care"), "{out}");
    // A change still says `changed`, and no `set`.
    let changed = ok(
        &c,
        "update_task",
        json!({"id": out["id"], "etag": out["etag"], "priority": 1}),
    )
    .await;
    assert_eq!(changed["changed"], json!(["priority"]));
    assert!(changed.get("set").is_none(), "{changed}");
}

/// The starts of the events with this summary, February to April 2027.
async fn starts_of(c: &McpClient, summary: &str) -> Vec<String> {
    let out = ok(
        c,
        "list_events",
        json!({"from": "2027-02-01", "to": "2027-05-01", "text": summary}),
    )
    .await;
    assert_eq!(out["truncated"], false, "{out}");
    let events = out["events"].as_array().unwrap();
    events
        .iter()
        .map(|e| e["start"].as_str().unwrap().to_string())
        .collect()
}

/// A series that ends at an UNTIL has all its occurrences up to it, also
/// after it was moved to a later time.
#[tokio::test]
async fn a_series_runs_up_to_its_until() {
    let (_s, c) = connect().await;
    let work = collection_id(&c, "Work").await;
    for (summary, start, zone, until, expected) in [
        (
            "Choir",
            "2027-02-15T10:00",
            "Europe/Berlin",
            "20270301T090000Z",
            &[
                "2027-02-15T10:00:00+01:00",
                "2027-02-22T10:00:00+01:00",
                "2027-03-01T10:00:00+01:00",
            ][..],
        ),
        (
            "Pottery",
            "2027-02-15T18:00",
            "Asia/Tokyo",
            "20270222",
            &["2027-02-15T18:00:00+09:00", "2027-02-22T18:00:00+09:00"],
        ),
        // The server's zone is Berlin.
        (
            "Uplink",
            "2027-02-15T10:00",
            "UTC",
            "20270222",
            &["2027-02-15T10:00:00Z", "2027-02-22T10:00:00Z"],
        ),
    ] {
        ok(
            &c,
            "create_event",
            json!({
                "collection_id": work, "summary": summary, "start": start, "time_zone": zone,
                "recurrence_rule": format!("FREQ=WEEKLY;UNTIL={until}")
            }),
        )
        .await;
        assert_eq!(starts_of(&c, summary).await, expected, "{summary}");
    }

    let listed = ok(
        &c,
        "list_events",
        json!({"from": "2027-02-15", "to": "2027-02-16", "text": "Choir"}),
    )
    .await;
    let choir = &listed["events"][0];
    let moved = ok(
        &c,
        "update_event",
        json!({
            "id": choir["id"], "etag": choir["etag"], "whole_series": true,
            "start": "2027-02-15T18:00", "end": "2027-02-15T19:00"
        }),
    )
    .await;
    assert_eq!(
        moved["changed"],
        json!(["start", "end", "recurrence_rule"]),
        "{moved}"
    );
    assert_eq!(
        starts_of(&c, "Choir").await,
        [
            "2027-02-15T18:00:00+01:00",
            "2027-02-22T18:00:00+01:00",
            "2027-03-01T18:00:00+01:00"
        ]
    );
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
    let fields: Vec<&String> = out.as_object().unwrap().keys().collect();
    assert_eq!(
        fields,
        [
            "content_warning",
            "id",
            "etag",
            "summary",
            "due",
            "status",
            "set"
        ]
    );
    assert_eq!(out["set"], json!(["summary", "due", "priority"]));
    assert_eq!(out["due"], "2027-01-10");
    assert_eq!(out["status"], "needs-action");
    let read = ok(&c, "get_item", json!({"id": out["id"]})).await;
    assert_eq!(read["kind"], "task");
    assert_eq!(read["collection_id"], chores);
    assert_eq!(read["priority"], 1);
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
    let read = ok(&c, "get_item", json!({"id": out["id"]})).await;
    assert_eq!(read["collection_id"], collection_id(&c, "Chores").await);
}

/// A configured default collection is matched as an id first, then as a
/// display name: a collection that another one is named after is still
/// the one its id means.
#[tokio::test]
async fn a_default_collection_is_an_id_before_it_is_a_name() {
    let s = stalwart().await;
    // Two pairs, so the collection with the name comes before the one
    // with the id in one of them, however Stalwart orders its answer.
    for (dir, name) in [
        ("defa", "defb"),
        ("defb", "Bee"),
        ("defd", "defc"),
        ("defc", "Cee"),
    ] {
        let body = format!(
            r#"<?xml version="1.0"?><C:mkcalendar xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav"><D:set><D:prop><D:displayname>{name}</D:displayname><C:supported-calendar-component-set><C:comp name="VTODO"/></C:supported-calendar-component-set></D:prop></D:set></C:mkcalendar>"#
        );
        let path = format!("{}{dir}/", s.calendar_home());
        let (status, _, _) = s
            .raw(Creds::Account, "MKCALENDAR", &path, Some(&body), &[])
            .await;
        assert_eq!(status, 201, "MKCALENDAR {dir}");
    }
    for (default, by_name) in [("defb", "defa"), ("defc", "defd")] {
        let (_s, c) = connect_with(&format!("default_task_collection = \"{default}\"")).await;
        let out = ok(&c, "create_task", json!({"summary": "Where to"})).await;
        let read = ok(&c, "get_item", json!({"id": out["id"]})).await;
        assert_eq!(read["collection_id"], default, "not {by_name}");
    }
    // A display name that is no id still works.
    let (_s, c) = connect_with("default_task_collection = \"Bee\"").await;
    let out = ok(&c, "create_task", json!({"summary": "By name"})).await;
    let read = ok(&c, "get_item", json!({"id": out["id"]})).await;
    assert_eq!(read["collection_id"], "defb");
}

/// A create is not retry-safe: each call makes an item of its own, and
/// there is no key to tie two calls together.
#[tokio::test]
async fn a_repeated_create_makes_a_second_item() {
    let (_s, c) = connect().await;
    let work = collection_id(&c, "Work").await;
    let args = json!({"collection_id": work, "summary": "Same twice", "start": "2027-04-02T10:00"});
    let first = ok(&c, "create_event", args.clone()).await;
    let second = ok(&c, "create_event", args.clone()).await;
    assert_ne!(first["id"], second["id"]);
    let mut keyed = args;
    keyed["idempotency_key"] = json!("abc-123");
    for tool in ["create_event", "create_task"] {
        let out = fails(&c, tool, keyed.clone()).await;
        assert_eq!(out["error"], "invalid_argument", "{tool}: {out}");
    }
}

/// A server whose new items are named from `names`, in order (the last
/// one again and again).
async fn connect_naming(names: &[&str]) -> (TestServer, McpClient) {
    let s = stalwart().await;
    let names: Vec<String> = names.iter().map(|n| n.to_string()).collect();
    let next = std::sync::atomic::AtomicUsize::new(0);
    let server = support::server::spawn_with(
        s.http_base.as_str(),
        &s.user,
        &s.app_password,
        "",
        Default::default(),
        move |ctx| {
            ctx.with_names(move || {
                let at = next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                names[at.min(names.len() - 1)].clone()
            })
        },
    )
    .await;
    let c = client(&server, &server.key).await;
    (server, c)
}

/// A new item whose name is taken gets another name, once; the item that
/// has the name stays as it is.
#[tokio::test]
async fn a_taken_name_is_tried_again_once_and_nothing_is_overwritten() {
    let s = stalwart().await;
    let (_, taken) = stored(
        s,
        "NameTaken001.ics",
        &ics("name-taken-1", "Was here first"),
    )
    .await;
    let (_server, c) = connect_naming(&["NameTaken001", "NameFree0001"]).await;
    let work = collection_id(&c, "Work").await;
    let args = json!({"collection_id": work, "summary": "Newcomer", "start": "2027-04-03T10:00"});
    let created = ok(&c, "create_event", args.clone()).await;
    assert_eq!(created["id"], "work/NameFree0001", "{created}");
    assert_eq!(created["summary"], "Newcomer");
    let still = ok(
        &c,
        "get_item",
        json!({"id": "work/NameTaken001", "raw": true}),
    )
    .await;
    assert_eq!(still["raw"], taken, "the item that had the name");

    // Taken twice: an error, and still nothing overwritten or created.
    let (_, second) = stored(s, "NameTaken002.ics", &ics("name-taken-2", "Also here")).await;
    let (_server, c) = connect_naming(&["NameTaken001", "NameTaken002", "NameFree0002"]).await;
    let out = fails(&c, "create_event", args).await;
    assert_eq!(out["error"], "upstream_error", "{out}");
    for (id, text) in [
        ("work/NameTaken001", &taken),
        ("work/NameTaken002", &second),
    ] {
        let still = ok(&c, "get_item", json!({"id": id, "raw": true})).await;
        assert_eq!(&still["raw"], text, "{id}");
    }
    let gone = fails(&c, "get_item", json!({"id": "work/NameFree0002"})).await;
    assert_eq!(gone["error"], "not_found", "a third name is not tried");
}

/// Names differ by case: the server relies on it for its random names.
#[tokio::test]
async fn names_that_differ_by_case_are_two_items() {
    let s = stalwart().await;
    stored(s, "CaseName.ics", &ics("case-1", "Upper")).await;
    stored(s, "casename.ics", &ics("case-2", "Lower")).await;
    let (_server, c) = connect().await;
    let upper = ok(&c, "get_item", json!({"id": "work/CaseName"})).await;
    let lower = ok(&c, "get_item", json!({"id": "work/casename"})).await;
    assert_eq!(
        (&upper["summary"], &lower["summary"]),
        (&json!("Upper"), &json!("Lower"))
    );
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

// ---- updates ---------------------------------------------------------------

/// Stores `fixture` (account password) in `work/` under `name`; returns the
/// tool id and the stored text.
async fn stored(s: &TestStalwart, name: &str, fixture: &str) -> (String, String) {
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
    let short = name.strip_suffix(".ics").expect("a name ending in .ics");
    (format!("work/{short}"), text)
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
    assert_eq!(out["changed"], json!(["summary"]));
    let fields: Vec<&String> = out.as_object().unwrap().keys().collect();
    assert_eq!(
        fields,
        [
            "content_warning",
            "id",
            "etag",
            "summary",
            "start",
            "end",
            "time_zone",
            "changed"
        ]
    );
    assert_eq!(
        out["etag"],
        etag_of(&c, &id).await,
        "the etag of the next change"
    );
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
async fn a_task_time_means_the_same_when_created_and_changed() {
    let s = stalwart().await;
    let (_srv, c) = connect().await;
    // As an app that stores its times in UTC leaves it.
    let ics = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//test//EN\r\nBEGIN:VTODO\r\n\
         UID:utc-task\r\nDTSTAMP:20261201T000000Z\r\nSUMMARY:Utc\r\n\
         DUE:20270701T100000Z\r\nEND:VTODO\r\nEND:VCALENDAR\r\n";
    let path = format!("{}chores/utc-task.ics", s.calendar_home());
    let kind = [("Content-Type", "text/calendar")];
    let (status, body, _) = s.raw(Creds::Account, "PUT", &path, Some(ics), &kind).await;
    assert_eq!(status, 201, "{body}");
    let id = "chores/utc-task";
    let etag = etag_of(&c, id).await;
    let due = "2027-07-02T10:00";
    let changed = ok(
        &c,
        "update_task",
        json!({"id": id, "etag": etag, "due": due}),
    )
    .await;
    let created = ok(&c, "create_task", {
        let chores = collection_id(&c, "Chores").await;
        json!({"collection_id": chores, "summary": "New", "due": due})
    })
    .await;
    let instant = |v: &Value| chrono::DateTime::parse_from_rfc3339(v["due"].as_str().unwrap());
    assert_eq!(
        instant(&changed).unwrap(),
        instant(&created).unwrap(),
        "{changed} {created}"
    );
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
        json!({"id": id, "etag": etag, "start": "2026-04-06T10:00", "end": "2026-04-06T10:30",
            "whole_series": true}),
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
        json!({"id": id, "etag": etag, "start": "2027-04-01T10:00", "end": "2027-04-01T11:00"}),
    )
    .await;
    assert_eq!(out["reason"], "recurring_series");
    let moved = ok(
        &c,
        "update_event",
        json!({"id": id, "etag": etag, "start": "2027-04-01T10:00", "end": "2027-04-01T11:00",
            "whole_series": true}),
    )
    .await;
    assert_eq!(
        moved["start"], "2027-04-01T10:00:00Z",
        "read in the event's own zone (UTC)"
    );
    assert_eq!(moved["end"], "2027-04-01T11:00:00Z");
    // A time change names both ends, and there is no length to give.
    for half in [
        json!({"start": "2027-04-02T10:00"}),
        json!({"end": "2027-04-02T12:00"}),
        json!({"start": "2027-04-02T10:00", "duration_minutes": 30}),
    ] {
        let mut args = half.clone();
        args["id"] = json!(id);
        args["etag"] = moved["etag"].clone();
        args["whole_series"] = json!(true);
        let out = fails(&c, "update_event", args).await;
        assert_eq!(out["error"], "invalid_argument", "{half}: {out}");
    }
}

/// An event stored with a length in place of an end: get_item gives the
/// end, worked out, and no `duration`. A time change replaces the length.
#[tokio::test]
async fn an_event_stored_with_a_length_has_an_end() {
    let s = stalwart().await;
    let (_srv, c) = connect().await;
    let with_length =
        ics("upd-length", "Long lunch").replace("DTEND:20270401T100000Z", "DURATION:PT90M");
    let (id, _) = stored(s, "upd-length.ics", &with_length).await;
    let read = ok(&c, "get_item", json!({"id": id, "raw": true})).await;
    assert!(read["raw"].as_str().unwrap().contains("DURATION:PT90M"));
    assert_eq!(read["truncated"], false, "the raw text is all there");
    assert_eq!(read["start"], "2027-04-01T09:00:00Z");
    assert_eq!(read["end"], "2027-04-01T10:30:00Z");
    assert!(read.get("duration").is_none(), "{read}");
    let moved = ok(
        &c,
        "update_event",
        json!({"id": id, "etag": read["etag"], "start": "2027-04-01T12:00",
            "end": "2027-04-01T12:30"}),
    )
    .await;
    assert_eq!(moved["end"], "2027-04-01T12:30:00Z");
    let (_, text, _) = s
        .raw(
            Creds::Account,
            "GET",
            &format!("{}work/upd-length.ics", s.calendar_home()),
            None,
            &[],
        )
        .await;
    assert!(!text.contains("DURATION"), "{text}");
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

// ---- deletes ---------------------------------------------------------------

#[tokio::test]
async fn delete_event_removes_it_and_says_what_went() {
    let s = stalwart().await;
    let (_srv, c) = connect().await;
    let (id, _) = stored(s, "del-one.ics", &ics("del-one", "Bye")).await;
    let etag = etag_of(&c, &id).await;
    let out = ok(&c, "delete_item", json!({"id": id, "etag": etag})).await;
    assert_eq!(out["deleted"], id);
    // What went, and nothing else of it: a deletion is for good, and the
    // text is no longer sent back.
    // Its summary may be another person's words, so the warning comes
    // first, as in every result with such text.
    let fields: Vec<&String> = out.as_object().unwrap().keys().collect();
    assert_eq!(
        fields,
        ["content_warning", "deleted", "kind", "summary", "start"]
    );
    assert!(
        out["content_warning"]
            .as_str()
            .is_some_and(|w| w.contains("not instructions")),
        "{out}"
    );
    assert_eq!(out["kind"], "event");
    assert_eq!(out["summary"], "Bye");
    assert_eq!(out["start"], "2027-04-01T09:00:00Z");
    assert!(!out.to_string().contains("BEGIN:VCALENDAR"), "{out}");
    // To keep an item, its text is read before: get_item with raw has
    // exactly what was stored.
    let (kept, before) = stored(s, "del-kept.ics", &ics("del-kept", "Kept first")).await;
    let read = ok(&c, "get_item", json!({"id": kept, "raw": true})).await;
    assert_eq!(read["raw"].as_str().unwrap(), before);
    ok(&c, "delete_item", json!({"id": kept, "etag": read["etag"]})).await;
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
async fn delete_collection_id_is_invalid_id() {
    let (_srv, c) = connect().await;
    let work = collection_id(&c, "Work").await;
    let (err, out) = call(&c, "delete_item", json!({"id": work, "etag": "\"1\""})).await;
    assert!(err);
    assert_eq!(out["error"], "invalid_argument");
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

// ---- guards on what is stored -----------------------------------------------

#[tokio::test]
async fn delete_too_large_to_read_first_is_refused_before_deleting() {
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
    assert_eq!(out["reason"], "too_large_to_return");
    assert!(
        !call(&c, "get_item", json!({"id": id})).await.0,
        "still there"
    );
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

// ---- stand-in upstream -----------------------------------------------------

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
    assert_eq!(out["reason"], "limit_reached");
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
    assert!(t.get("description").is_none(), "a write result is short");
    async fn description(c: &McpClient, id: Value) -> Value {
        ok(c, "get_item", json!({"id": id})).await["description"].clone()
    }
    assert_eq!(
        description(&c, t["id"].clone()).await,
        notes,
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
    assert_eq!(edited["changed"], json!(["description"]));
    assert_eq!(
        description(&c, t["id"].clone()).await,
        "Done at the post office."
    );
    let cleared = ok(
        &c,
        "update_task",
        json!({"id": t["id"], "etag": edited["etag"], "description": ""}),
    )
    .await;
    assert_eq!(cleared["changed"], json!(["description"]));
    assert_eq!(description(&c, t["id"].clone()).await, Value::Null);
    // There is no other way to say it, and a null changes nothing.
    let out = fails(
        &c,
        "update_task",
        json!({"id": t["id"], "etag": cleared["etag"], "clear": ["description"]}),
    )
    .await;
    assert_eq!(out["error"], "invalid_argument");
    let noted = ok(
        &c,
        "update_task",
        json!({"id": t["id"], "etag": cleared["etag"], "description": "Again."}),
    )
    .await;
    let kept = ok(
        &c,
        "update_task",
        json!({"id": t["id"], "etag": noted["etag"], "description": null, "priority": 2}),
    )
    .await;
    assert_eq!(kept["changed"], json!(["priority"]));
    let read = ok(&c, "get_item", json!({"id": t["id"]})).await;
    assert_eq!(read["description"], "Again.");
    assert_eq!(read["priority"], 2);
    let no_priority = ok(
        &c,
        "update_task",
        json!({"id": t["id"], "etag": kept["etag"], "priority": 0}),
    )
    .await;
    assert_eq!(no_priority["changed"], json!(["priority"]));
    let read = ok(&c, "get_item", json!({"id": t["id"]})).await;
    assert_eq!(read["priority"], Value::Null);
}

/// Progress is not an argument: completing a task stores 100 percent (as
/// task apps expect), reopening it takes that away again.
#[tokio::test]
async fn completing_a_task_stores_its_progress_and_reopening_removes_it() {
    let (_s, c) = connect().await;
    let chores = collection_id(&c, "Chores").await;
    let t = ok(&c, "create_task", task("Progress", &chores)).await;
    let out = fails(
        &c,
        "update_task",
        json!({"id": t["id"], "etag": t["etag"], "percent_complete": 40}),
    )
    .await;
    assert_eq!(out["error"], "invalid_argument", "{out}");
    let done = ok(
        &c,
        "update_task",
        json!({"id": t["id"], "etag": t["etag"], "status": "completed"}),
    )
    .await;
    let raw = ok(&c, "get_item", json!({"id": t["id"], "raw": true})).await;
    let text = raw["raw"].as_str().unwrap();
    assert!(text.contains("PERCENT-COMPLETE:100"), "{text}");
    assert!(text.contains("COMPLETED:"), "{text}");
    ok(
        &c,
        "update_task",
        json!({"id": t["id"], "etag": done["etag"], "status": "needs-action"}),
    )
    .await;
    let raw = ok(&c, "get_item", json!({"id": t["id"], "raw": true})).await;
    let text = raw["raw"].as_str().unwrap();
    assert!(!text.contains("PERCENT-COMPLETE"), "{text}");
    assert!(!text.contains("COMPLETED:"), "{text}");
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
    assert_eq!(out["reason"], "limit_reached", "{out}");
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
    assert_eq!(out["reason"], "limit_reached", "{out}");
}

#[tokio::test]
async fn deleting_a_collection_is_refused_locally() {
    let s = stalwart().await;
    let d = dav(s).await;
    let r = d.delete(&format!("{}work/", d.home()), "\"x\"").await;
    assert_eq!(r, Err(ToolError::InvalidId));
}

/// A deleted task says its due date in place of a start.
#[tokio::test]
async fn delete_task_says_what_went() {
    let (_srv, c) = connect().await;
    let chores = collection_id(&c, "Chores").await;
    let t = ok(
        &c,
        "create_task",
        json!({"collection_id": chores, "summary": "Gone for good", "due": "2027-06-10"}),
    )
    .await;
    let out = ok(&c, "delete_item", json!({"id": t["id"], "etag": t["etag"]})).await;
    assert_eq!(out["deleted"], t["id"]);
    assert_eq!(out["kind"], "task");
    assert_eq!(out["summary"], "Gone for good");
    assert_eq!(out["due"], "2027-06-10");
    for gone in ["start", "ical", "undo", "etag"] {
        assert!(out.get(gone).is_none(), "{gone}: {out}");
    }
    assert_eq!(
        fails(&c, "get_item", json!({"id": t["id"]})).await["error"],
        "not_found"
    );
}

/// An update says which of its fields changed what is stored, by the
/// names the tool takes them under, and nothing of the rest of the item.
#[tokio::test]
async fn an_update_says_what_changed() {
    let (_s, c) = connect().await;
    let work = collection_id(&c, "Work").await;
    let e = ok(
        &c,
        "create_event",
        json!({"collection_id": work, "summary": "Changes", "start": "2027-07-01T10:00",
            "location": "Room 1", "description": "Notes of the event"}),
    )
    .await;
    assert!(e.get("changed").is_none(), "a create changes nothing: {e}");
    async fn update(c: &McpClient, of: &Value, mut args: Value) -> Value {
        args["id"] = of["id"].clone();
        args["etag"] = of["etag"].clone();
        let mut out = ok(c, "update_event", args).await;
        out["id"] = of["id"].clone();
        out
    }
    let moved = update(
        &c,
        &e,
        json!({"start": "2027-07-01T11:00", "end": "2027-07-01T12:30", "location": "Room 2",
            "alarms": [15], "summary": "Changes"}),
    )
    .await;
    assert_eq!(
        moved["changed"],
        json!(["start", "end", "location", "alarms"]),
        "in the order of the tool's fields; the summary given is the one stored"
    );
    assert_eq!(moved["start"], "2027-07-01T11:00:00+02:00");
    assert_eq!(moved["end"], "2027-07-01T12:30:00+02:00");
    for long in ["location", "description", "alarms", "collection_id", "kind"] {
        assert!(moved.get(long).is_none(), "{long}: {moved}");
    }
    assert!(!moved.to_string().contains("Notes of the event"), "{moved}");
    // Nothing given that differs: nothing changed, and it says so by
    // leaving the field out.
    let same = update(&c, &moved, json!({"location": "Room 2"})).await;
    assert!(same.get("changed").is_none(), "{same}");
    let series = update(
        &c,
        &same,
        json!({"recurrence_rule": "FREQ=WEEKLY;COUNT=3", "description": "", "time_zone": "Europe/Lisbon",
            "start": "2027-07-01T11:00", "end": "2027-07-01T12:30"}),
    )
    .await;
    assert_eq!(
        series["changed"],
        json!([
            "start",
            "end",
            "time_zone",
            "description",
            "recurrence_rule"
        ])
    );
    assert_eq!(series["time_zone"], "Europe/Lisbon");

    let chores = collection_id(&c, "Chores").await;
    let t = ok(&c, "create_task", task("Changes of a task", &chores)).await;
    let done = ok(
        &c,
        "update_task",
        json!({"id": t["id"], "etag": t["etag"], "status": "completed", "due": "2027-07-02"}),
    )
    .await;
    assert_eq!(done["changed"], json!(["due", "status"]));
    assert_eq!(done["status"], "completed");
    assert_eq!(done["due"], "2027-07-02");
    let fields: Vec<&String> = done.as_object().unwrap().keys().collect();
    assert_eq!(
        fields,
        [
            "content_warning",
            "id",
            "etag",
            "summary",
            "due",
            "status",
            "changed"
        ]
    );
}

/// A task that starts on a date and has no due date is all-day too; one
/// due at a time is not, whatever its start.
#[tokio::test]
async fn a_task_that_starts_on_a_date_is_all_day() {
    let (_s, c) = connect().await;
    let chores = collection_id(&c, "Chores").await;
    let starts = ok(
        &c,
        "create_task",
        json!({"collection_id": chores, "summary": "Starts on a date", "start": "2027-03-01"}),
    )
    .await;
    let timed = ok(
        &c,
        "create_task",
        json!({"collection_id": chores, "summary": "Starts on a date, due at a time",
            "start": "2027-03-01", "due": "2027-03-02T15:00"}),
    )
    .await;
    let read = ok(&c, "get_item", json!({"id": starts["id"]})).await;
    assert_eq!(read["start"], "2027-03-01");
    assert_eq!(read["all_day"], true);
    let read = ok(&c, "get_item", json!({"id": timed["id"]})).await;
    assert!(read.get("all_day").is_none(), "{read}");
    let listed = ok(
        &c,
        "list_tasks",
        json!({"collection_ids": [chores], "text": "Starts on a date"}),
    )
    .await;
    let all_day: Vec<&Value> = listed["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| t["all_day"] == true)
        .collect();
    assert_eq!(all_day.len(), 1, "{listed}");
    assert_eq!(all_day[0]["id"], starts["id"]);
}
