//! Go/no-go for mail: an app password with exactly the five mail-read
//! permissions reads mail and can do nothing else. The account password runs
//! the same calls as the control, so the refusals come from the permission
//! list.

mod support;

use serde_json::{Value, json};
use support::stalwart::{Creds, Imported, MAIL_READ_PERMISSIONS, TestStalwart, shared};

const PLAIN: &[u8] = include_bytes!("fixtures/mail/plain.eml");
const ATTACHMENT: &[u8] = include_bytes!("fixtures/mail/attachment.eml");

struct Setup {
    /// App password with `MAIL_READ_PERMISSIONS`.
    password: String,
    plain: Imported,
    attachment: Imported,
    inbox: String,
    drafts: String,
    /// Every capability the server offers, so no call fails for a missing one.
    using: Vec<String>,
}

static SETUP: tokio::sync::OnceCell<Setup> = tokio::sync::OnceCell::const_new();

async fn setup() -> (&'static TestStalwart, &'static Setup) {
    let s = shared().await;
    let setup = SETUP
        .get_or_init(|| async {
            let password = s.create_app_password(MAIL_READ_PERMISSIONS).await;
            let plain = s
                .import_email(PLAIN, "inbox", &[], "2026-11-02T09:00:00Z")
                .await;
            let attachment = s
                .import_email(ATTACHMENT, "inbox", &["$seen"], "2026-11-02T14:00:00Z")
                .await;
            let session = s.session(Creds::Account).await;
            let mut using: Vec<String> = session["capabilities"]
                .as_object()
                .expect("capabilities in session")
                .keys()
                .cloned()
                .collect();
            if !using.iter().any(|c| c == "urn:stalwart:jmap") {
                using.push("urn:stalwart:jmap".into());
            }
            Setup {
                password,
                plain,
                attachment,
                inbox: s.mailbox_id("inbox").await,
                drafts: s.mailbox_id("drafts").await,
                using,
            }
        })
        .await;
    (s, setup)
}

/// Whose credentials a request uses.
#[derive(Clone, Copy)]
enum Who<'a> {
    /// The account's own password (the control).
    Account,
    /// The default, calendar-only app password.
    Calendar,
    /// An app password given here.
    Password(&'a str),
}

/// Runs the calls in one JMAP request. Per call: `None` when it answered
/// with its own response, otherwise the JMAP error type (never the
/// description).
async fn run(s: &TestStalwart, t: &Setup, who: Who<'_>, calls: &[(&str, Value)]) -> Vec<Outcome> {
    let method_calls: Vec<Value> = calls
        .iter()
        .enumerate()
        .map(|(i, (name, args))| {
            let mut args = args.clone();
            args["accountId"] = json!(s.account_id());
            json!([name, args, i.to_string()])
        })
        .collect();
    let body = json!({"using": t.using, "methodCalls": method_calls});
    let (status, resp) = match who {
        Who::Account => s.jmap(Creds::Account, body).await,
        Who::Calendar => s.jmap(Creds::AppPassword, body).await,
        Who::Password(p) => s.jmap_with_password(p, body).await,
    };
    calls
        .iter()
        .enumerate()
        .map(|(i, (name, _))| {
            // A call can add implicit responses; find ours by its call id.
            let id = i.to_string();
            let ours = resp["methodResponses"]
                .as_array()
                .and_then(|rs| rs.iter().find(|r| r[2] == id.as_str()));
            let (error, args) = match ours {
                _ if status != 200 => (Some(format!("http {status}")), Value::Null),
                None => (Some("missing".to_string()), Value::Null),
                Some(r) if r[0] == "error" => (
                    Some(r[1]["type"].as_str().unwrap_or("untyped").to_string()),
                    Value::Null,
                ),
                Some(r) => (None, r[1].clone()),
            };
            Outcome {
                method: name.to_string(),
                error,
                args,
            }
        })
        .collect()
}

struct Outcome {
    method: String,
    error: Option<String>,
    args: Value,
}

fn assert_all_forbidden(outcomes: &[Outcome]) {
    for o in outcomes {
        assert_eq!(
            o.error.as_deref(),
            Some("forbidden"),
            "{} was not refused as forbidden",
            o.method
        );
    }
}

fn assert_none_forbidden(outcomes: &[Outcome]) {
    for o in outcomes {
        assert!(
            o.error.as_deref() != Some("forbidden") && o.error.as_deref() != Some("http 403"),
            "{} was refused for the account password ({:?}); it is no control",
            o.method,
            o.error
        );
    }
}

/// Calls that change mail, aimed at the message `email` (blob `blob`).
fn change_calls(t: &Setup, email: &str, blob: &str) -> Vec<(&'static str, Value)> {
    vec![
        (
            "Email/set",
            json!({"update": {email: {"keywords/$flagged": true}}}),
        ),
        (
            "Email/set",
            json!({"create": {"d": {
                "mailboxIds": {&t.drafts: true},
                "keywords": {"$draft": true},
                "subject": "scope test draft",
                "textBody": [{"partId": "1", "type": "text/plain"}],
                "bodyValues": {"1": {"value": "draft body"}}
            }}}),
        ),
        (
            "Email/import",
            json!({"emails": {"m": {"blobId": blob, "mailboxIds": {&t.inbox: true}}}}),
        ),
        (
            "Mailbox/set",
            json!({"create": {"b": {"name": "scope-test-mailbox"}}}),
        ),
        ("Email/set", json!({"destroy": [email]})),
    ]
}

fn send_calls(email: &str) -> Vec<(&'static str, Value)> {
    vec![
        ("Identity/get", json!({})),
        (
            "Identity/set",
            json!({"create": {"i": {"name": "Scope Test", "email": "alice@example.com"}}}),
        ),
        ("EmailSubmission/get", json!({"ids": []})),
        // An identity that does not exist: with the account password this
        // reaches validation and sends nothing.
        (
            "EmailSubmission/set",
            json!({"create": {"s": {"emailId": email, "identityId": "zzzzzzzz"}}}),
        ),
    ]
}

fn other_data_calls() -> Vec<(&'static str, Value)> {
    vec![
        ("Calendar/get", json!({})),
        ("CalendarEvent/query", json!({})),
        ("AddressBook/get", json!({})),
        ("ContactCard/query", json!({})),
        ("FileNode/get", json!({})),
        ("SieveScript/get", json!({})),
        ("VacationResponse/get", json!({})),
    ]
}

fn dav_homes() -> [String; 3] {
    ["cal", "card", "file"].map(|kind| format!("/dav/{kind}/alice%40example.com/"))
}

#[tokio::test]
async fn mail_password_reads_mail() {
    let (s, t) = setup().await;
    let out = run(
        s,
        t,
        Who::Password(&t.password),
        &[
            ("Mailbox/get", json!({"properties": ["name", "role"]})),
            ("Email/query", json!({"filter": {"text": "zeppelin"}})),
            (
                "Email/get",
                json!({
                    "ids": [t.plain.id],
                    "properties": ["subject", "textBody", "bodyValues"],
                    "fetchTextBodyValues": true
                }),
            ),
            ("Thread/get", json!({"ids": [t.plain.thread_id]})),
        ],
    )
    .await;
    for o in &out {
        assert_eq!(o.error, None, "{}", o.method);
    }
    assert!(
        out[0].args["list"]
            .as_array()
            .is_some_and(|l| l.iter().any(|m| m["role"] == "inbox")),
        "Mailbox/get lists the inbox"
    );
    assert!(
        out[1].args["ids"]
            .as_array()
            .is_some_and(|ids| ids.iter().any(|id| id == t.plain.id.as_str())),
        "Email/query finds the message by its text"
    );
    let email = &out[2].args["list"][0];
    assert_eq!(email["subject"], "Airship schedule");
    let part = email["textBody"][0]["partId"].as_str().expect("partId");
    assert!(
        email["bodyValues"][part]["value"]
            .as_str()
            .is_some_and(|v| v.contains("zeppelin")),
        "Email/get returns the body"
    );
    assert!(
        out[3].args["list"][0]["emailIds"]
            .as_array()
            .is_some_and(|ids| ids.iter().any(|id| id == t.plain.id.as_str())),
        "Thread/get lists the message"
    );
}

#[tokio::test]
async fn mail_password_cannot_change_mail() {
    let (s, t) = setup().await;
    let calls = change_calls(t, &t.plain.id, &t.plain.blob_id);
    assert_all_forbidden(&run(s, t, Who::Password(&t.password), &calls).await);
}

#[tokio::test]
async fn mail_password_cannot_send() {
    let (s, t) = setup().await;
    assert_all_forbidden(&run(s, t, Who::Password(&t.password), &send_calls(&t.plain.id)).await);
}

#[tokio::test]
async fn mail_password_cannot_reach_other_data() {
    let (s, t) = setup().await;
    assert_all_forbidden(&run(s, t, Who::Password(&t.password), &other_data_calls()).await);
    for home in dav_homes() {
        let (status, _, _) = s
            .raw_with_password(&t.password, "PROPFIND", &home, None, &[("Depth", "0")])
            .await;
        assert_eq!(status, 403, "PROPFIND {home}");
    }
}

#[tokio::test]
async fn mail_password_cannot_manage_credentials() {
    let (s, t) = setup().await;
    let calls = [
        ("x:AppPassword/get", json!({})),
        (
            "x:AppPassword/set",
            json!({"create": {"q": {
                "description": "escalation attempt",
                "permissions": {"@type": "Inherit"}
            }}}),
        ),
    ];
    assert_all_forbidden(&run(s, t, Who::Password(&t.password), &calls).await);
}

#[tokio::test]
async fn account_password_control() {
    let (s, t) = setup().await;
    // A message of its own: the control really changes and deletes it.
    let own = s
        .import_email(PLAIN, "inbox", &[], "2026-11-02T09:30:00Z")
        .await;
    let changed = run(
        s,
        t,
        Who::Account,
        &change_calls(t, &own.id, &t.attachment.blob_id),
    )
    .await;
    assert_none_forbidden(&changed);
    for o in &changed {
        assert_eq!(o.error, None, "{} with the account password", o.method);
    }
    assert!(changed[0].args["updated"].get(&own.id).is_some(), "flagged");
    assert!(changed[1].args["created"]["d"].is_object(), "draft created");
    assert!(
        changed[3].args["created"]["b"].is_object(),
        "mailbox created"
    );
    assert_eq!(changed[4].args["destroyed"], json!([own.id]), "destroyed");
    assert_none_forbidden(&run(s, t, Who::Account, &send_calls(&t.attachment.id)).await);
    assert_none_forbidden(&run(s, t, Who::Account, &other_data_calls()).await);
    for home in dav_homes() {
        let (status, _, _) = s
            .raw(Creds::Account, "PROPFIND", &home, None, &[("Depth", "0")])
            .await;
        assert_eq!(status, 207, "PROPFIND {home} with the account password");
    }
}

/// Stalwart's blob endpoints ignore the permission list. Recorded as it is,
/// so an upgrade that changes it fails here and gets looked at.
#[tokio::test]
async fn blob_endpoints_are_not_gated_by_permissions() {
    let (s, t) = setup().await;
    let download = format!(
        "/jmap/download/{}/{}/x",
        s.account_id(),
        t.attachment.blob_id
    );
    let upload = format!("/jmap/upload/{}/", s.account_id());
    for (who, password) in [("mail", t.password.as_str()), ("calendar", &s.app_password)] {
        let (status, _, _) = s
            .raw_with_password(password, "GET", &download, None, &[])
            .await;
        assert_eq!(status, 200, "download with the {who} password");
        let (status, _, _) = s
            .raw_with_password(
                password,
                "POST",
                &upload,
                Some(b"scope test blob"),
                &[("Content-Type", "application/octet-stream")],
            )
            .await;
        assert_eq!(status, 200, "upload with the {who} password");
    }
    let http = reqwest::Client::new();
    let get = http
        .get(s.http_base.join(&download).unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(get.status(), 401, "download without credentials");
    let post = http
        .post(s.http_base.join(&upload).unwrap())
        .body("x")
        .send()
        .await
        .unwrap();
    assert_eq!(post.status(), 401, "upload without credentials");
}

#[tokio::test]
async fn calendar_password_still_cannot_read_mail() {
    let (s, t) = setup().await;
    let out = run(
        s,
        t,
        Who::Calendar,
        &[("Email/get", json!({"ids": [t.plain.id]}))],
    )
    .await;
    assert_all_forbidden(&out);
}

/// `get_thread` takes the last 50 of a thread's `emailIds` as its newest
/// messages. RFC 8621 has them oldest first by time of receipt; this checks
/// that Stalwart does so whatever the order the messages arrived in.
#[tokio::test]
async fn thread_email_ids_are_oldest_first_whatever_the_import_order() {
    let (s, t) = setup().await;
    let message = |n: u8, references: &str| {
        format!(
            "From: Order Test <order@example.org>\r\nTo: Alice Example <alice@example.com>\r\n\
             Subject: Re: Import order\r\nMessage-ID: <order-{n}@example.org>\r\n{references}\
             MIME-Version: 1.0\r\nContent-Type: text/plain\r\n\r\nmessage {n}\r\n"
        )
        .into_bytes()
    };
    let refs_1 = "In-Reply-To: <order-1@example.org>\r\nReferences: <order-1@example.org>\r\n";
    let refs_2 = "In-Reply-To: <order-2@example.org>\r\n\
                  References: <order-1@example.org> <order-2@example.org>\r\n";
    // Newest first, then the oldest, then the one in between.
    let third = s
        .import_email(&message(3, refs_2), "inbox", &[], "2026-11-03T12:00:00Z")
        .await;
    let first = s
        .import_email(&message(1, ""), "inbox", &[], "2026-11-03T10:00:00Z")
        .await;
    let second = s
        .import_email(&message(2, refs_1), "inbox", &[], "2026-11-03T11:00:00Z")
        .await;
    assert_eq!(first.thread_id, second.thread_id, "one thread");
    assert_eq!(first.thread_id, third.thread_id, "one thread");
    let out = run(
        s,
        t,
        Who::Password(&t.password),
        &[("Thread/get", json!({"ids": [first.thread_id]}))],
    )
    .await;
    assert_eq!(out[0].error, None);
    assert_eq!(
        out[0].args["list"][0]["emailIds"],
        json!([first.id, second.id, third.id])
    );
}
