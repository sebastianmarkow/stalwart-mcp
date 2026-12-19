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
        assert_eq!(error_of(&c, tool).await, "calendar_not_enabled", "{tool}");
    }
}

#[tokio::test]
async fn calendar_key_lists_no_task_tools() {
    let s = offline().await;
    let c = client(&s, &s.calendar_key).await;
    assert_eq!(tool_names(&c).await, sorted(&[&EVENT_TOOLS, &SHARED_TOOLS]));
    for tool in TASK_TOOLS {
        assert_eq!(error_of(&c, tool).await, "tasks_not_enabled", "{tool}");
    }
}

#[tokio::test]
async fn mail_only_key_lists_no_calendar_tools() {
    let s = offline().await;
    let c = client(&s, &s.mail_only_key).await;
    assert_eq!(tool_names(&c).await, sorted(&[&MAIL_READ_TOOLS]));
    for tool in EVENT_TOOLS {
        assert_eq!(error_of(&c, tool).await, "calendar_not_enabled", "{tool}");
    }
    for tool in TASK_TOOLS {
        assert_eq!(error_of(&c, tool).await, "tasks_not_enabled", "{tool}");
    }
    // The tools of both sides: a key with neither has no calendar.
    for tool in SHARED_TOOLS {
        assert_eq!(error_of(&c, tool).await, "calendar_not_enabled", "{tool}");
    }
    let (_, out) = call(&c, "list_events", valid_args("list_events")).await;
    assert_eq!(out["message"], "this key has no access to the calendar");
    let (_, out) = call(&c, "list_tasks", json!({})).await;
    assert_eq!(out["message"], "this key has no access to tasks");
}

/// Keys written with `access` see what they saw before the levels.
#[tokio::test]
async fn access_keys_unchanged() {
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
        assert_eq!(error_of(&reader, tool).await, "read_only_key", "{tool}");
    }
    let mail = client(&s, &s.mail_key).await;
    assert_eq!(
        tool_names(&mail).await,
        sorted(&[&READ_TOOLS, &MAIL_READ_TOOLS])
    );
    assert_eq!(error_of(&mail, "delete_item").await, "read_only_key");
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
        assert_eq!(error_of(&c, tool).await, "read_only_key", "{tool}");
    }
}
