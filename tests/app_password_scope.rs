//! Go/no-go for the design's sign-in approach: the app password the server
//! holds must reach calendars over CalDAV and nothing else.

mod support;

use serde_json::{Value, json};
use support::stalwart::{Creds, TestStalwart, redact, shared};

fn is_refused(resp: &Value, i: usize) -> bool {
    let r = &resp["methodResponses"][i];
    r[0] == "error" && r[1]["type"] == "forbidden"
}

async fn mail_calls(s: &TestStalwart, creds: Creds) -> (u16, Value) {
    s.jmap(
        creds,
        json!({
            "using": ["urn:ietf:params:jmap:core", "urn:ietf:params:jmap:mail"],
            "methodCalls": [
                ["Mailbox/get", {"accountId": s.account_id(), "properties": ["name"]}, "0"],
                ["Email/query", {"accountId": s.account_id()}, "1"]
            ]
        }),
    )
    .await
}

#[tokio::test]
async fn cannot_read_mail() {
    let s = shared().await;
    let (status, resp) = mail_calls(s, Creds::AppPassword).await;
    let refused = status == 403 || (is_refused(&resp, 0) && is_refused(&resp, 1));
    assert!(refused, "app password reached mail: {}", redact(&resp));
}

#[tokio::test]
async fn account_password_control() {
    let s = shared().await;
    let (status, resp) = mail_calls(s, Creds::Account).await;
    assert_eq!(status, 200);
    assert!(
        resp["methodResponses"][0][1]["list"]
            .as_array()
            .is_some_and(|l| !l.is_empty()),
        "account password should read mailboxes: {}",
        redact(&resp)
    );
}

#[tokio::test]
async fn cannot_create_credentials() {
    let s = shared().await;
    let (status, resp) = s
        .jmap(
            Creds::AppPassword,
            json!({
                "using": ["urn:ietf:params:jmap:core", "urn:stalwart:jmap"],
                "methodCalls": [["x:AppPassword/set", {"create": {"q": {
                    "description": "escalation attempt",
                    "permissions": {"@type": "Inherit"}
                }}}, "0"]]
            }),
        )
        .await;
    assert!(
        status == 403 || is_refused(&resp, 0),
        "app password created a credential: {}",
        redact(&resp)
    );
}

#[tokio::test]
async fn cannot_change_account() {
    let s = shared().await;
    let (status, resp) = s
        .jmap(
            Creds::AppPassword,
            json!({
                "using": ["urn:ietf:params:jmap:core", "urn:stalwart:jmap"],
                "methodCalls": [["x:Account/set", {"update": {
                    s.account_id(): {"description": "changed by app password"}
                }}, "0"]]
            }),
        )
        .await;
    assert!(
        status == 403 || is_refused(&resp, 0),
        "app password changed the account: {}",
        redact(&resp)
    );
}

#[tokio::test]
async fn cannot_write_calendars_on_read_path() {
    let s = shared().await;
    let ics = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//test//EN\r\nBEGIN:VEVENT\r\nUID:scope-test\r\nDTSTAMP:20261217T000000Z\r\nDTSTART:20261218T090000Z\r\nDTEND:20261218T100000Z\r\nSUMMARY:x\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
    let path = format!("{}default/scope-test.ics", s.calendar_home());
    let (status, _, _) = s
        .raw(
            Creds::AppPassword,
            "PUT",
            &path,
            Some(ics),
            &[("Content-Type", "text/calendar")],
        )
        .await;
    assert!(
        status == 403 || status == 401,
        "read-only app password could PUT: {status}"
    );
}

#[tokio::test]
async fn full_app_password_is_not_refused() {
    // Proves the refusals above come from the Replace permission list and not
    // from app passwords in general.
    let s = shared().await;
    let inherit = s
        .create_app_password_with(json!({"@type": "Inherit"}))
        .await;
    let (status, resp) = s
        .jmap_with_password(
            &inherit,
            json!({
                "using": ["urn:ietf:params:jmap:core", "urn:ietf:params:jmap:mail"],
                "methodCalls": [["Mailbox/get", {"accountId": s.account_id(), "properties": ["name"]}, "0"]]
            }),
        )
        .await;
    assert_eq!(status, 200);
    assert!(
        !is_refused(&resp, 0),
        "inherit app password refused: {}",
        redact(&resp)
    );
}
