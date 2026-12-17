mod support;

use support::stalwart::{Creds, TestStalwart};

#[tokio::test]
async fn app_password_reads_calendar_home() {
    let s = TestStalwart::start().await;
    let (status, body, _) = s
        .raw(
            Creds::AppPassword,
            "PROPFIND",
            &s.calendar_home(),
            None,
            &[("Depth", "1")],
        )
        .await;
    assert_eq!(status, 207, "PROPFIND calendar home");
    let calendars = body.matches("<D:href>").count();
    assert!(
        calendars >= 2,
        "home plus at least one calendar, got: {body}"
    );
}
