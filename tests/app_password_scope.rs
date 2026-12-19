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

/// An event 30 days from now: Stalwart sends no invitations for past events.
fn event(uid: &str, extra: &str) -> String {
    let start = chrono::Utc::now() + chrono::TimeDelta::days(30);
    let end = start + chrono::TimeDelta::hours(1);
    let f = |t: chrono::DateTime<chrono::Utc>| t.format("%Y%m%dT%H0000Z").to_string();
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//test//EN\r\nBEGIN:VEVENT\r\nUID:{uid}\r\nDTSTAMP:20261201T000000Z\r\nDTSTART:{}\r\nDTEND:{}\r\nSUMMARY:{uid}\r\n{extra}END:VEVENT\r\nEND:VCALENDAR\r\n",
        f(start),
        f(end)
    )
}

#[tokio::test]
async fn can_write_and_delete_own_calendar() {
    let s = shared().await;
    let path = format!("{}default/scope-write.ics", s.calendar_home());
    let ics = event("scope-write", "");
    let (status, _, _) = s
        .raw(
            Creds::AppPassword,
            "PUT",
            &path,
            Some(&ics),
            &[("Content-Type", "text/calendar")],
        )
        .await;
    assert_eq!(status, 201, "PUT with the app password");
    let (status, _, _) = s.raw(Creds::AppPassword, "DELETE", &path, None, &[]).await;
    assert!(
        status == 204 || status == 200,
        "DELETE with the app password: {status}"
    );
}

#[tokio::test]
async fn cannot_write_other_accounts_calendar() {
    let s = shared().await;
    let path = format!("{}default/intruder.ics", s.other_calendar_home());
    let ics = event("intruder", "");
    let (status, _, _) = s
        .raw(
            Creds::AppPassword,
            "PUT",
            &path,
            Some(&ics),
            &[("Content-Type", "text/calendar")],
        )
        .await;
    assert!(
        status == 403 || status == 404,
        "PUT into another account: {status}"
    );
}

/// Whether anything about invitation `uid` reached the second account: an
/// email mentioning it or a calendar object with that UID.
async fn reached_other(s: &TestStalwart, uid: &str) -> bool {
    let session = s.session(Creds::Other).await;
    let id = session["primaryAccounts"]["urn:ietf:params:jmap:mail"]
        .as_str()
        .unwrap()
        .to_string();
    let (_, resp) = s
        .jmap(
            Creds::Other,
            json!({
                "using": ["urn:ietf:params:jmap:core", "urn:ietf:params:jmap:mail"],
                "methodCalls": [["Email/query", {"accountId": id, "filter": {"text": uid}}, "0"]]
            }),
        )
        .await;
    let emails = resp["methodResponses"][0][1]["ids"]
        .as_array()
        .map_or(0, Vec::len);
    let report = format!(
        r#"<?xml version="1.0"?><C:calendar-query xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav"><D:prop><D:getetag/></D:prop><C:filter><C:comp-filter name="VCALENDAR"><C:comp-filter name="VEVENT"><C:prop-filter name="UID"><C:text-match collation="i;octet">{uid}</C:text-match></C:prop-filter></C:comp-filter></C:comp-filter></C:filter></C:calendar-query>"#
    );
    let (_, body, _) = s
        .raw(
            Creds::Other,
            "REPORT",
            &format!("{}default/", s.other_calendar_home()),
            Some(&report),
            &[("Depth", "1")],
        )
        .await;
    emails > 0 || body.contains("<D:href>")
}

/// PUTs an invitation from alice to bob with `creds`; returns the PUT status
/// and whether anything reached bob within five seconds.
async fn invite_other(s: &TestStalwart, creds: Creds, uid: &str) -> (u16, bool) {
    let ics = event(
        uid,
        "ORGANIZER:mailto:alice@example.com\r\nATTENDEE;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:bob@example.com\r\n",
    );
    let path = format!("{}default/{uid}.ics", s.calendar_home());
    let (status, _, _) = s
        .raw(
            creds,
            "PUT",
            &path,
            Some(&ics),
            &[("Content-Type", "text/calendar")],
        )
        .await;
    for _ in 0..20 {
        if reached_other(s, uid).await {
            return (status, true);
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    (status, false)
}

#[tokio::test]
async fn account_password_invitation_reaches_attendee() {
    // Control: proves the check below can see an invitation arrive.
    let s = shared().await;
    let (status, reached) = invite_other(s, Creds::Account, "invite-control").await;
    assert_eq!(status, 201);
    assert!(
        reached,
        "an invitation from the account password should reach bob"
    );
}

#[tokio::test]
async fn scheduling_not_sent_with_app_password() {
    let s = shared().await;
    let (status, reached) = invite_other(s, Creds::AppPassword, "invite-app-password").await;
    eprintln!("app password invitation: PUT {status}, reached bob: {reached}");
    assert!(
        status == 403 || !reached,
        "an app password without calendarSchedulingSend sent an invitation (PUT {status})"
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
