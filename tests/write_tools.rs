//! The write path against a live Stalwart 1.3.1 (its own container).

mod support;

use stalwart_mcp::caldav::{CalDav, Precondition};
use stalwart_mcp::config::{Secret, StalwartConfig};
use stalwart_mcp::error::ToolError;
use support::stalwart::{TestStalwart, shared};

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
