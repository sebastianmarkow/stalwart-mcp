//! `list_tasks` where a collection holds more tasks than Stalwart returns
//! for one query (`maxResults`), against a Stalwart with that limit lowered.

mod support;

use serde_json::{Value, json};
use support::server::{call, client, ok, spawn};
use support::stalwart::{Creds, TestStalwart, redact};

/// What Stalwart returns at most for one query, in place of its 2,000.
const MAX_RESULTS: usize = 5;

async fn lower_max_results(s: &TestStalwart) {
    let (status, resp) = s
        .jmap(
            Creds::Admin,
            json!({
                "using": ["urn:ietf:params:jmap:core", "urn:stalwart:jmap"],
                "methodCalls": [
                    ["x:WebDav/set", {"update": {
                        "singleton": {"maxResults": MAX_RESULTS}
                    }}, "0"],
                    ["x:Action/set", {"create": {"r": {"@type": "ReloadSettings"}}}, "1"]
                ]
            }),
        )
        .await;
    let [set, reload] = [0, 1].map(|i| &resp["methodResponses"][i][1]);
    assert!(
        status == 200
            && set["updated"].get("singleton").is_some()
            && reload["created"].get("r").is_some(),
        "{status} {}",
        redact(&resp)
    );
}

async fn put_task(s: &TestStalwart, name: &str, lines: &str) {
    let body = format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//t//EN\r\nBEGIN:VTODO\r\nUID:{name}\r\n\
         DTSTAMP:20260101T000000Z\r\nSUMMARY:{name}\r\n{lines}END:VTODO\r\nEND:VCALENDAR\r\n"
    );
    let path = format!("{}default/{name}.ics", s.calendar_home());
    let (status, _, _) = s
        .raw(
            Creds::Account,
            "PUT",
            &path,
            Some(&body),
            &[("Content-Type", "text/calendar")],
        )
        .await;
    assert_eq!(status, 201, "PUT {name}");
}

fn summaries(out: &Value) -> Vec<&str> {
    let mut names: Vec<&str> = out["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["summary"].as_str().unwrap())
        .collect();
    names.sort();
    names
}

#[tokio::test]
async fn finished_tasks_do_not_hide_open_ones() {
    let s = TestStalwart::start().await;
    let done = "STATUS:COMPLETED\r\nCOMPLETED:20260102T000000Z\r\nPERCENT-COMPLETE:100\r\n";
    for i in 0..2 * MAX_RESULTS {
        put_task(&s, &format!("done-{i}"), done).await;
    }
    put_task(&s, "dropped", "STATUS:CANCELLED\r\n").await;
    // Every form of an open task: also one without a status, one that was
    // reopened by a client that left its completion time, and a series
    // without a status of its own.
    put_task(&s, "open-bare", "").await;
    put_task(&s, "open-needs-action", "STATUS:NEEDS-ACTION\r\n").await;
    put_task(&s, "open-in-process", "STATUS:IN-PROCESS\r\n").await;
    put_task(
        &s,
        "open-reopened",
        "STATUS:NEEDS-ACTION\r\nCOMPLETED:20260102T000000Z\r\n",
    )
    .await;
    put_task(
        &s,
        "open-series",
        "DTSTART:20260105T090000Z\r\nRRULE:FREQ=WEEKLY\r\nEND:VTODO\r\nBEGIN:VTODO\r\n\
         UID:open-series\r\nDTSTAMP:20260101T000000Z\r\nRECURRENCE-ID:20260105T090000Z\r\n\
         DTSTART:20260105T090000Z\r\nSUMMARY:open-series\r\nSTATUS:COMPLETED\r\n",
    )
    .await;
    lower_max_results(&s).await;

    let server = spawn(s.http_base.as_str(), &s.user, &s.app_password, "").await;
    let c = client(&server, &server.key).await;
    let open = ok(&c, "list_tasks", json!({})).await;
    assert_eq!(
        summaries(&open),
        [
            "open-bare",
            "open-in-process",
            "open-needs-action",
            "open-reopened",
            "open-series"
        ],
        "{open}"
    );
    assert_eq!(open["total"], 5);
    assert_eq!(open["truncated"], false, "{open}");

    // The control: the limit is in force, and a list it cut says so.
    let (_, all) = call(&c, "list_tasks", json!({"status": "all"})).await;
    assert_eq!(all["total"], MAX_RESULTS, "{all}");
    assert_eq!(all["truncated"], true);
    let (_, done) = call(&c, "list_tasks", json!({"status": "completed"})).await;
    assert_eq!(done["total"], MAX_RESULTS, "only completed ones: {done}");
    assert_eq!(done["truncated"], true);
}
