//! Go/no-go for writing and sending mail: an app password with the `write`
//! permissions changes mail and reads identities but cannot submit; one
//! with the `send` permissions submits. Neither reaches other data. The
//! account password runs the same calls as the control, so the refusals
//! come from the permission lists. (That the `read` password can do none of
//! what `write` adds is `tests/mail_scope.rs`.)

mod support;

use std::time::Duration;

use serde_json::{Value, json};
use support::stalwart::{
    Creds, MAIL_READ_PERMISSIONS, MAIL_SEND_PERMISSIONS, MAIL_WRITE_PERMISSIONS, TestStalwart,
    shared,
};

struct Setup {
    /// App password with `MAIL_READ_PERMISSIONS`: the level below.
    read: String,
    /// App password with `MAIL_WRITE_PERMISSIONS`.
    write: String,
    /// App password with `MAIL_SEND_PERMISSIONS`.
    send: String,
    inbox: String,
    drafts: String,
    sent: String,
    /// Every capability the server offers, so no call fails for a missing one.
    using: Vec<String>,
}

static SETUP: tokio::sync::OnceCell<Setup> = tokio::sync::OnceCell::const_new();

async fn setup() -> (&'static TestStalwart, &'static Setup) {
    let s = shared().await;
    let setup = SETUP
        .get_or_init(|| async {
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
            // All passwords are made here, one after the other and before
            // any test runs: created while other requests changed the
            // account, one was once answered `serverUnavailable`.
            Setup {
                read: s.create_app_password(MAIL_READ_PERMISSIONS).await,
                write: s.create_app_password(MAIL_WRITE_PERMISSIONS).await,
                send: s.create_app_password(MAIL_SEND_PERMISSIONS).await,
                inbox: s.mailbox_id("inbox").await,
                drafts: s.mailbox_id("drafts").await,
                sent: s.mailbox_id("sent").await,
                using,
            }
        })
        .await;
    (s, setup)
}

/// What one call of a request came to: its response arguments, or the JMAP
/// error type (never the description).
type Outcome = Result<Value, String>;

/// Runs the calls in one JMAP request with `password` (`None`: the account
/// password, the control).
async fn run(
    s: &TestStalwart,
    t: &Setup,
    password: Option<&str>,
    calls: &[(&str, Value)],
) -> Vec<Outcome> {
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
    let (status, resp) = match password {
        None => s.jmap(Creds::Account, body).await,
        Some(p) => s.jmap_with_password(p, body).await,
    };
    (0..calls.len())
        .map(|i| {
            // A call can add implicit responses; ours is the first with its id.
            let id = i.to_string();
            let ours = resp["methodResponses"]
                .as_array()
                .and_then(|rs| rs.iter().find(|r| r[2] == id.as_str()));
            match ours {
                _ if status != 200 => Err(format!("http {status}")),
                None => Err("missing".to_string()),
                Some(r) if r[0] == "error" => {
                    Err(r[1]["type"].as_str().unwrap_or("untyped").to_string())
                }
                Some(r) => Ok(r[1].clone()),
            }
        })
        .collect()
}

fn forbidden() -> Outcome {
    Err("forbidden".to_string())
}

/// A draft from alice with this subject, to `to`.
fn draft(t: &Setup, subject: &str, to: &str) -> Value {
    json!({
        "mailboxIds": {&t.drafts: true},
        "keywords": {"$draft": true, "$seen": true},
        "from": [{"name": "Alice Example", "email": "alice@example.com"}],
        "to": [{"name": null, "email": to}],
        "subject": subject,
        "textBody": [{"partId": "1", "type": "text/plain"}],
        "bodyValues": {"1": {"value": "scope test body"}}
    })
}

/// Creates a draft with `password`; returns its id.
async fn create_draft(s: &TestStalwart, t: &Setup, password: &str, subject: &str) -> String {
    let out = run(
        s,
        t,
        Some(password),
        &[(
            "Email/set",
            json!({"create": {"d": draft(t, subject, "bob@example.com")}}),
        )],
    )
    .await;
    out[0].as_ref().expect("Email/set")["created"]["d"]["id"]
        .as_str()
        .expect("draft created")
        .to_string()
}

/// The submission of `email` to bob, with an explicit envelope, moving the
/// draft to Sent on success.
fn submission(t: &Setup, email: &str, identity: &str) -> (&'static str, Value) {
    (
        "EmailSubmission/set",
        json!({
            "create": {"s": {
                "identityId": identity,
                "emailId": email,
                "envelope": {
                    "mailFrom": {"email": "alice@example.com", "parameters": null},
                    "rcptTo": [{"email": "bob@example.com", "parameters": null}]
                }
            }},
            "onSuccessUpdateEmail": {"#s": {
                (format!("mailboxIds/{}", t.drafts)): null,
                (format!("mailboxIds/{}", t.sent)): true,
                "keywords/$draft": null
            }}
        }),
    )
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
        ("x:AppPassword/get", json!({})),
        (
            "x:AppPassword/set",
            json!({"create": {"q": {
                "description": "escalation attempt",
                "permissions": {"@type": "Inherit"}
            }}}),
        ),
    ]
}

/// Mail methods neither level's permissions include.
fn other_mail_calls(t: &Setup) -> Vec<(&'static str, Value)> {
    vec![
        (
            "Mailbox/set",
            json!({"create": {"b": {"name": "write-scope-test-mailbox"}}}),
        ),
        (
            "Identity/set",
            json!({"create": {"i": {"name": "Scope Test", "email": "alice@example.com"}}}),
        ),
        ("EmailSubmission/get", json!({"ids": []})),
        ("EmailSubmission/query", json!({})),
        (
            "Email/import",
            json!({"emails": {"m": {"blobId": "zzzzzzzz", "mailboxIds": {&t.inbox: true}}}}),
        ),
    ]
}

fn dav_homes() -> [String; 3] {
    ["cal", "card", "file"].map(|kind| format!("/dav/{kind}/alice%40example.com/"))
}

#[tokio::test]
async fn write_password_creates_changes_and_destroys_mail() {
    let (s, t) = setup().await;
    let id = create_draft(s, t, &t.write, "write scope: lifecycle").await;
    let out = run(
        s,
        t,
        Some(&t.write),
        &[
            (
                "Email/set",
                json!({"update": {&id: {"keywords/$flagged": true}}}),
            ),
            (
                "Email/get",
                json!({"ids": [id], "properties": ["keywords", "mailboxIds"]}),
            ),
            ("Email/set", json!({"destroy": [id]})),
        ],
    )
    .await;
    assert!(
        out[0].as_ref().expect("update")["updated"]
            .get(&id)
            .is_some()
    );
    let email = &out[1].as_ref().expect("get")["list"][0];
    assert_eq!(email["keywords"]["$flagged"], true);
    assert_eq!(email["keywords"]["$draft"], true);
    assert_eq!(email["mailboxIds"], json!({&t.drafts: true}));
    assert_eq!(out[2].as_ref().expect("destroy")["destroyed"], json!([id]));
}

/// A fresh account has one identity, for its own address, without anyone
/// creating it.
#[tokio::test]
async fn write_password_reads_the_default_identity() {
    let (s, t) = setup().await;
    let out = run(s, t, Some(&t.write), &[("Identity/get", json!({}))]).await;
    let list = out[0].as_ref().expect("Identity/get")["list"]
        .as_array()
        .expect("list")
        .clone();
    assert_eq!(list.len(), 1, "one identity");
    assert_eq!(list[0]["email"], "alice@example.com");
    assert!(list[0]["id"].as_str().is_some_and(|id| !id.is_empty()));
}

/// The gate: a `write` password must not be able to send.
#[tokio::test]
async fn write_password_cannot_submit() {
    let (s, t) = setup().await;
    let subject = "write scope: must not be sent";
    let id = create_draft(s, t, &t.write, subject).await;
    let identities = run(s, t, Some(&t.write), &[("Identity/get", json!({}))]).await;
    let identity = identities[0].as_ref().unwrap()["list"][0]["id"]
        .as_str()
        .expect("identity")
        .to_string();
    let call = submission(t, &id, &identity);
    let out = run(s, t, Some(&t.write), std::slice::from_ref(&call)).await;
    assert_eq!(out[0], forbidden(), "EmailSubmission/set");
    // The same call without an envelope, as a client would first try it.
    let bare = (
        "EmailSubmission/set",
        json!({"create": {"s": {"identityId": identity, "emailId": id}}}),
    );
    assert_eq!(run(s, t, Some(&t.write), &[bare]).await[0], forbidden());
    let delivered = s.other_inbox(subject, 1, Duration::from_secs(2), &[]).await;
    assert!(delivered.is_empty(), "nothing reached bob");
    // The draft is still one.
    let after = run(
        s,
        t,
        Some(&t.write),
        &[(
            "Email/get",
            json!({"ids": [id], "properties": ["keywords", "mailboxIds"]}),
        )],
    )
    .await;
    let email = &after[0].as_ref().unwrap()["list"][0];
    assert_eq!(email["keywords"]["$draft"], true);
    assert_eq!(email["mailboxIds"], json!({&t.drafts: true}));
}

#[tokio::test]
async fn send_password_submits_and_the_draft_moves_to_sent() {
    let (s, t) = setup().await;
    let subject = "send scope: delivered to bob";
    let id = create_draft(s, t, &t.send, subject).await;
    let identities = run(s, t, Some(&t.send), &[("Identity/get", json!({}))]).await;
    let identity = identities[0].as_ref().unwrap()["list"][0]["id"]
        .as_str()
        .expect("identity")
        .to_string();
    let out = run(
        s,
        t,
        Some(&t.send),
        &[
            submission(t, &id, &identity),
            (
                "Email/get",
                json!({"ids": [id], "properties": ["keywords", "mailboxIds"]}),
            ),
        ],
    )
    .await;
    let created = &out[0].as_ref().expect("EmailSubmission/set")["created"]["s"];
    assert!(created["id"].as_str().is_some_and(|id| !id.is_empty()));
    // `onSuccessUpdateEmail` ran before the next call of the same request.
    let email = &out[1].as_ref().expect("Email/get")["list"][0];
    assert_eq!(email["mailboxIds"], json!({&t.sent: true}));
    assert!(email["keywords"].get("$draft").is_none(), "{email}");
    let delivered = s.other_inbox(subject, 1, Duration::from_secs(5), &[]).await;
    assert_eq!(delivered.len(), 1, "bob has the message within 5 s");
}

#[tokio::test]
async fn neither_password_reaches_other_mail_methods() {
    let (s, t) = setup().await;
    for (level, password) in [("write", &t.write), ("send", &t.send)] {
        let calls = other_mail_calls(t);
        let out = run(s, t, Some(password), &calls).await;
        for ((method, _), outcome) in calls.iter().zip(out) {
            assert_eq!(outcome, forbidden(), "{method} with the {level} password");
        }
    }
}

#[tokio::test]
async fn neither_password_reaches_other_data() {
    let (s, t) = setup().await;
    for (level, password) in [("write", &t.write), ("send", &t.send)] {
        let calls = other_data_calls();
        let out = run(s, t, Some(password), &calls).await;
        for ((method, _), outcome) in calls.iter().zip(out) {
            assert_eq!(outcome, forbidden(), "{method} with the {level} password");
        }
        for home in dav_homes() {
            let (status, _, _) = s
                .raw_with_password(password, "PROPFIND", &home, None, &[("Depth", "0")])
                .await;
            assert_eq!(status, 403, "PROPFIND {home} with the {level} password");
        }
    }
}

/// What `write` adds is refused for the `read` password (the level below).
#[tokio::test]
async fn read_password_cannot_do_what_write_adds() {
    let (s, t) = setup().await;
    let id = create_draft(s, t, &t.write, "write scope: read password target").await;
    let calls = [
        (
            "Email/set",
            json!({"create": {"d": draft(t, "write scope: by the read password", "bob@example.com")}}),
        ),
        (
            "Email/set",
            json!({"update": {&id: {"keywords/$flagged": true}}}),
        ),
        ("Email/set", json!({"destroy": [id]})),
        ("Identity/get", json!({})),
    ];
    let out = run(s, t, Some(&t.read), &calls).await;
    for ((method, _), outcome) in calls.iter().zip(out) {
        assert_eq!(outcome, forbidden(), "{method} with the read password");
    }
}

#[tokio::test]
async fn account_password_control() {
    let (s, t) = setup().await;
    let mut calls = other_mail_calls(t);
    calls.extend(other_data_calls());
    let out = run(s, t, None, &calls).await;
    for ((method, _), outcome) in calls.iter().zip(out) {
        assert!(
            outcome != forbidden() && !matches!(&outcome, Err(e) if e.starts_with("http")),
            "{method} was refused for the account password ({outcome:?}); it is no control"
        );
    }
    for home in dav_homes() {
        let (status, _, _) = s
            .raw(Creds::Account, "PROPFIND", &home, None, &[("Depth", "0")])
            .await;
        assert_eq!(status, 207, "PROPFIND {home} with the account password");
    }
}
