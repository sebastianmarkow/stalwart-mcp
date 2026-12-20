//! `send_draft` against a scripted stand-in for Stalwart: what a live
//! server cannot be made to do on demand (reject a submission, fail in the
//! middle, skip `onSuccessUpdateEmail`), and the request as it is built.

mod support;

use std::sync::{Arc, Mutex};

use axum::http::StatusCode;
use serde_json::{Value, json};
use support::server::{McpClient, call, captured_logs, client, spawn};

/// What the stand-in does with the next `EmailSubmission/set`.
#[derive(Clone, Copy, PartialEq)]
enum Submission {
    /// Accepts it; applies `onSuccessUpdateEmail` or leaves the draft.
    Created { moves_draft: bool },
    /// Answers `notCreated`.
    NotCreated,
    /// Answers with a method error.
    MethodError,
    /// Answers the whole request with HTTP 500.
    Http500,
    /// Answers 200 without a response to the submission.
    NoResponse,
}

struct State {
    submission: Submission,
    /// Whether `Email/set` updates are applied.
    updates_work: bool,
    /// Whether a destroy is refused because the account's mail changed.
    destroy_mismatch: bool,
    /// Whether a destroy gets no answer (HTTP 500 for the request).
    destroy_unanswered: bool,
    /// Whether the draft was destroyed.
    destroyed: bool,
    /// The draft's `from`, `to`, `cc`, `bcc`.
    draft: Value,
    /// Whether the draft was moved to Sent.
    moved: bool,
    /// Arguments of every `EmailSubmission/set` and `Email/set` received.
    submissions: Vec<Value>,
    email_sets: Vec<Value>,
}

type Shared = Arc<Mutex<State>>;

const DRAFT: &str = "draft1";

fn answer(state: &mut State, name: &str, args: &Value, id: &Value) -> Result<Vec<Value>, ()> {
    let one = |args: Value| Ok(vec![json!([name, args, id])]);
    match name {
        "Mailbox/get" => one(json!({"list": [
            {"id": "mi", "role": "inbox"},
            {"id": "md", "role": "drafts"},
            {"id": "ms", "role": "sent"},
            {"id": "mt", "role": "trash"}
        ]})),
        "Identity/get" => one(json!({"list": [
            {"id": "ident", "name": "", "email": "alice@example.com"}
        ]})),
        "Email/get" => {
            let mut email = state.draft.clone();
            email["id"] = json!(DRAFT);
            email["bodyStructure"] = json!({"partId": "1", "type": "text/plain", "subParts": null});
            email["textBody"] = json!([{"partId": "1", "type": "text/plain"}]);
            email["bodyValues"] = json!({"1": {"value": "Noon?\n", "isTruncated": false}});
            email["headers"] = json!([
                {"name": "From", "value": " \"Alice\" <alice@example.com>"},
                {"name": "To", "value": " <bob@example.com>"},
                {"name": "Message-ID", "value": " <draft1@example.com>"},
                {"name": "Date", "value": " Mon, 02 Nov 2026 09:00:00 +0000"}
            ]);
            email["attachments"] = json!([]);
            email["mailboxIds"] = if state.moved {
                json!({"ms": true})
            } else {
                json!({"md": true})
            };
            email["keywords"] = if state.moved {
                json!({})
            } else {
                json!({"$draft": true})
            };
            if state.destroyed {
                return one(json!({"state": "st1", "list": [], "notFound": [DRAFT]}));
            }
            one(json!({"state": "st1", "list": [email], "notFound": []}))
        }
        "EmailSubmission/set" => {
            state.submissions.push(args.clone());
            match state.submission {
                Submission::Http500 => Err(()),
                Submission::NoResponse => Ok(vec![]),
                Submission::MethodError => Ok(vec![json!(["error", {"type": "serverFail"}, id])]),
                Submission::NotCreated => one(json!({
                    "notCreated": {"s": {"type": "forbiddenToSend", "description": "secret-detail"}}
                })),
                Submission::Created { moves_draft } => {
                    let mut out = vec![json!([name, {"created": {"s": {"id": "sub1"}}}, id])];
                    if moves_draft {
                        state.moved = true;
                        out.push(json!(["Email/set", {"updated": {DRAFT: null}}, id]));
                    }
                    Ok(out)
                }
            }
        }
        "Email/set" => {
            state.email_sets.push(args.clone());
            if args["destroy"].is_array() {
                if state.destroy_unanswered {
                    return Err(());
                }
                if state.destroy_mismatch {
                    return Ok(vec![json!(["error", {"type": "stateMismatch"}, id])]);
                }
                state.destroyed = true;
                return one(json!({"destroyed": [DRAFT]}));
            }
            if state.updates_work {
                state.moved = true;
                one(json!({"updated": {DRAFT: null}}))
            } else {
                one(json!({"notUpdated": {DRAFT: {"type": "forbidden"}}}))
            }
        }
        _ => Ok(vec![json!(["error", {"type": "unknownMethod"}, id])]),
    }
}

/// Starts the stand-in; returns its URL and its state.
async fn stand_in() -> (String, Shared) {
    let state: Shared = Arc::new(Mutex::new(State {
        submission: Submission::Created { moves_draft: true },
        updates_work: true,
        destroy_mismatch: false,
        destroy_unanswered: false,
        destroyed: false,
        draft: json!({
            "from": [{"name": "Alice", "email": "alice@example.com"}],
            "to": [{"name": null, "email": "bob@example.com"}],
            "cc": null,
            "bcc": null
        }),
        moved: false,
        submissions: Vec::new(),
        email_sets: Vec::new(),
    }));
    let for_api = state.clone();
    let app = axum::Router::new()
        .route(
            "/jmap/session",
            axum::routing::get(|| async {
                axum::Json(json!({
                    "capabilities": {},
                    "primaryAccounts": {"urn:ietf:params:jmap:mail": "acct"},
                    "apiUrl": "/jmap/"
                }))
            }),
        )
        .route(
            "/jmap/",
            axum::routing::post(move |body: String| {
                let state = for_api.clone();
                async move {
                    let request: Value = serde_json::from_str(&body).unwrap();
                    let mut state = state.lock().unwrap();
                    let mut responses = Vec::new();
                    for c in request["methodCalls"].as_array().unwrap() {
                        match answer(&mut state, c[0].as_str().unwrap(), &c[1], &c[2]) {
                            Ok(r) => responses.extend(r),
                            Err(()) => return Err(StatusCode::INTERNAL_SERVER_ERROR),
                        }
                    }
                    Ok(axum::Json(json!({"methodResponses": responses})))
                }
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (format!("http://{addr}"), state)
}

/// The stand-in, and a `send` client of a stalwart-mcp in front of it.
async fn connect(extra_toml: &str) -> (Shared, McpClient, support::server::TestServer) {
    let (url, state) = stand_in().await;
    let server = spawn(&url, "alice@example.com", "x", extra_toml).await;
    let c = client(&server, &server.mail_send_key).await;
    (state, c, server)
}

const CAP_ONE: &str =
    "mail.send_allowed_recipients = [\"*@example.com\"]\nmail.send_limit_per_day = 1";

async fn send(c: &McpClient) -> (bool, Value) {
    call(c, "send_draft", json!({"id": DRAFT})).await
}

fn set(state: &Shared, change: impl FnOnce(&mut State)) {
    change(&mut state.lock().unwrap());
}

#[tokio::test]
async fn submission_is_built_from_the_checked_recipients() {
    let (state, c, _server) = connect(CAP_ONE).await;
    set(&state, |s| {
        s.draft["to"] = json!([
            {"name": "Bob", "email": "bob@example.com"},
            {"name": null, "email": "BOB@example.com"}
        ]);
        s.draft["bcc"] = json!([{"name": null, "email": "carol@example.com"}]);
    });
    let (err, out) = send(&c).await;
    assert!(!err, "{out}");
    assert_eq!(
        out,
        json!({"id": DRAFT, "recipients": 2, "moved_to_sent": true})
    );
    let state = state.lock().unwrap();
    assert_eq!(state.submissions.len(), 1);
    let args = &state.submissions[0];
    assert_eq!(
        args["create"],
        json!({"s": {
            "identityId": "ident",
            "emailId": DRAFT,
            "envelope": {
                "mailFrom": {"email": "alice@example.com", "parameters": null},
                "rcptTo": [
                    {"email": "bob@example.com", "parameters": null},
                    {"email": "carol@example.com", "parameters": null}
                ]
            }
        }}),
        "an explicit envelope: the recipients that were checked, each once"
    );
    assert_eq!(
        args["onSuccessUpdateEmail"],
        json!({"#s": {"mailboxIds": {"ms": true}, "keywords/$draft": null}})
    );
    assert!(state.email_sets.is_empty(), "no second update was needed");
}

#[tokio::test]
async fn star_allows_any_recipient_only_when_written() {
    let (state, c, _server) = connect("mail.send_allowed_recipients = [\"*\"]").await;
    set(&state, |s| {
        s.draft["to"] = json!([{"name": null, "email": "anyone@example.org"}]);
    });
    let (err, out) = send(&c).await;
    assert!(!err, "{out}");
    let rcpt = state.lock().unwrap().submissions[0]["create"]["s"]["envelope"]["rcptTo"].clone();
    assert_eq!(
        rcpt,
        json!([{"email": "anyone@example.org", "parameters": null}])
    );
}

#[tokio::test]
async fn nothing_reaches_stalwart_before_every_check_passed() {
    // Not configured, a recipient outside the list, an address or a count
    // create_draft would not have written, a foreign sender, no
    // recipients: no submission is attempted.
    let (state, c, _server) = connect("").await;
    let (_, out) = send(&c).await;
    assert_eq!(out["reason"], "send_not_configured");
    assert!(state.lock().unwrap().submissions.is_empty());

    let (state, c, _server) = connect(CAP_ONE).await;
    let many: Vec<Value> = (0..51)
        .map(|i| json!({"name": null, "email": format!("r{i}@example.com")}))
        .collect();
    let cases = [
        (
            json!([{"name": null, "email": "bob@example.com"}, {"name": null, "email": "eve@example.org"}]),
            "recipient_not_allowed",
        ),
        (
            json!([{"name": null, "email": "bob@example.com"}, {"name": "a group", "email": null}]),
            "not_sendable",
        ),
        (
            json!([{"name": null, "email": "bob@example.com\r\nRCPT TO:<eve@example.org>"}]),
            "not_sendable",
        ),
        (json!([]), "no_recipients"),
        (json!(many), "not_sendable"),
    ];
    for (to, reason) in cases {
        set(&state, |s| s.draft["to"] = to.clone());
        let (err, out) = send(&c).await;
        assert!(err, "{out}");
        assert_eq!(out["reason"], reason, "{to}");
    }
    set(&state, |s| {
        s.draft["to"] = json!([{"name": null, "email": "bob@example.com"}]);
        s.draft["from"] = json!([{"name": null, "email": "mallory@example.com"}]);
    });
    let (_, out) = send(&c).await;
    assert_eq!(out["reason"], "unknown_sender");
    let state = state.lock().unwrap();
    assert!(state.submissions.is_empty(), "nothing was submitted");
    assert!(state.email_sets.is_empty(), "nothing was changed");
}

#[tokio::test]
async fn rejected_submission_does_not_use_up_the_daily_cap() {
    let (state, c, _server) = connect(CAP_ONE).await;
    set(&state, |s| s.submission = Submission::NotCreated);
    let (err, out) = send(&c).await;
    assert!(err, "{out}");
    assert_eq!(out["error"], "refused");
    assert_eq!(out["reason"], "submission_rejected");
    assert!(!out.to_string().contains("secret-detail"), "{out}");
    set(&state, |s| s.submission = Submission::MethodError);
    let (err, out) = send(&c).await;
    assert!(err, "{out}");
    assert_eq!(out["error"], "upstream_error");
    // Both gave the send back: the one allowed today still goes out.
    set(&state, |s| {
        s.submission = Submission::Created { moves_draft: true }
    });
    let (err, out) = send(&c).await;
    assert!(!err, "{out}");
    // And that one counts.
    set(&state, |s| s.moved = false);
    let (_, out) = send(&c).await;
    assert_eq!(out["reason"], "limit_reached");
    assert_eq!(state.lock().unwrap().submissions.len(), 3);
    assert!(!captured_logs().contains("secret-detail"));
}

#[tokio::test]
async fn submission_without_an_answer_stays_counted() {
    for unanswered in [Submission::Http500, Submission::NoResponse] {
        let (state, c, _server) = connect(CAP_ONE).await;
        set(&state, |s| s.submission = unanswered);
        let (err, out) = send(&c).await;
        assert!(err, "{out}");
        assert_eq!(out["error"], "upstream_error");
        // Whether it went out is unknown, so it counts toward today's cap.
        set(&state, |s| {
            s.submission = Submission::Created { moves_draft: true }
        });
        let (_, out) = send(&c).await;
        assert_eq!(out["reason"], "limit_reached");
        assert_eq!(state.lock().unwrap().submissions.len(), 1);
    }
}

#[tokio::test]
async fn draft_left_in_drafts_after_sending_is_moved() {
    let (state, c, _server) = connect("mail.send_allowed_recipients = [\"*@example.com\"]").await;
    set(&state, |s| {
        s.submission = Submission::Created { moves_draft: false }
    });
    let (err, out) = send(&c).await;
    assert!(!err, "{out}");
    assert_eq!(out["moved_to_sent"], true);
    {
        let state = state.lock().unwrap();
        assert_eq!(
            state.email_sets,
            [json!({
                "accountId": "acct",
                "update": {DRAFT: {"mailboxIds": {"ms": true}, "keywords/$draft": null}}
            })]
        );
    }
    // It is no draft any more, so a second call sends nothing.
    let (_, out) = send(&c).await;
    assert_eq!(out["reason"], "not_a_draft");
    assert_eq!(state.lock().unwrap().submissions.len(), 1);
}

#[tokio::test]
async fn sent_draft_that_cannot_be_moved_is_reported() {
    let (state, c, _server) = connect("mail.send_allowed_recipients = [\"*@example.com\"]").await;
    set(&state, |s| {
        s.submission = Submission::Created { moves_draft: false };
        s.updates_work = false;
    });
    let (err, out) = send(&c).await;
    assert!(!err, "the mail went out: {out}");
    assert_eq!(out["moved_to_sent"], false);
    assert!(
        out["warning"]
            .as_str()
            .is_some_and(|w| w.contains("still in Drafts")),
        "{out}"
    );
    // The server remembers what it sent: the same draft is not sent twice.
    let (err, out) = send(&c).await;
    assert!(err, "{out}");
    assert_eq!(out["reason"], "not_a_draft");
    assert!(
        out["message"]
            .as_str()
            .is_some_and(|m| m.contains("sent already")),
        "{out}"
    );
    assert_eq!(state.lock().unwrap().submissions.len(), 1);
}

/// I1: the destroy is conditional on the state the draft was checked in,
/// so a change by any other mail client in between stops it.
#[tokio::test]
async fn delete_draft_is_conditional_on_the_state_it_checked() {
    let (state, c, _server) = connect("").await;
    set(&state, |s| s.destroy_mismatch = true);
    let (err, out) = call(&c, "delete_draft", json!({"id": DRAFT})).await;
    assert!(err, "{out}");
    assert_eq!(out["error"], "conflict");
    {
        let state = state.lock().unwrap();
        assert!(!state.destroyed);
        assert_eq!(state.email_sets.len(), 8, "checked again and retried");
        for args in &state.email_sets {
            assert_eq!(args["ifInState"], "st1");
            assert_eq!(args["destroy"], json!([DRAFT]));
        }
    }
    set(&state, |s| s.destroy_mismatch = false);
    let (err, out) = call(&c, "delete_draft", json!({"id": DRAFT})).await;
    assert!(!err, "{out}");
    assert!(state.lock().unwrap().destroyed);
}

/// M2: an address that only looks like an allowed one is not allowed, and
/// is no duplicate of it.
#[tokio::test]
async fn lookalike_address_is_not_the_allowed_one() {
    let (state, c, _server) = connect("mail.send_allowed_recipients = [\"kob@example.com\"]").await;
    set(&state, |s| {
        s.draft["to"] = json!([
            {"name": null, "email": "kob@example.com"},
            {"name": null, "email": "\u{212A}ob@example.com"}
        ]);
    });
    let (err, out) = send(&c).await;
    assert!(err, "{out}");
    assert_eq!(out["reason"], "recipient_not_allowed");
    assert!(
        out["message"]
            .as_str()
            .is_some_and(|m| m.starts_with("1 of the draft's 2")),
        "{out}"
    );
    assert!(state.lock().unwrap().submissions.is_empty());
    // The sender is compared the same way.
    set(&state, |s| {
        s.draft["to"] = json!([{"name": null, "email": "KOB@example.com"}]);
        s.draft["from"] = json!([{"name": null, "email": "alice@example.\u{212A}om"}]);
    });
    let (_, out) = send(&c).await;
    assert_eq!(out["reason"], "unknown_sender");
    assert!(state.lock().unwrap().submissions.is_empty());
}

/// Sec2 8: a tool name is the client's text; only the names of real tools
/// are logged.
#[tokio::test]
async fn unknown_tool_names_are_not_logged() {
    let (_state, c, _server) = connect("").await;
    let forged = "nope\n2026-12-19T00:00:00Z  INFO stalwart_mcp::mcp: forged-line \u{1b}[31mred";
    let (err, out) = call(&c, forged, json!({})).await;
    assert!(err, "{out}");
    let (err, _) = call(&c, "list_events_typo", json!({})).await;
    assert!(err);
    let logs = captured_logs();
    assert!(!logs.contains("forged-line"), "the name reached the log");
    assert!(!logs.contains("list_events_typo"));
    assert!(!logs.contains('\u{1b}'));
    assert!(logs.contains("tool=\"unknown\""), "logged as unknown");
}

/// A deletion whose outcome is unknown (no answer, a timeout) stays
/// counted: Stalwart may have carried it out.
#[tokio::test]
async fn delete_without_an_answer_stays_counted() {
    let (state, c, _server) = connect("limits = { deletes_per_day = 1 }").await;
    set(&state, |s| s.destroy_unanswered = true);
    let (err, out) = call(&c, "delete_draft", json!({"id": DRAFT})).await;
    assert!(err, "{out}");
    assert_eq!(out["error"], "upstream_error");
    set(&state, |s| s.destroy_unanswered = false);
    let (_, out) = call(&c, "delete_draft", json!({"id": DRAFT})).await;
    assert_eq!(out["reason"], "limit_reached", "{out}");
    assert!(!state.lock().unwrap().destroyed);
}

/// An error that says nothing happened gives the deletion back.
#[tokio::test]
async fn delete_that_changed_nothing_is_given_back() {
    let (state, c, _server) = connect("limits = { deletes_per_day = 1 }").await;
    set(&state, |s| s.destroy_mismatch = true);
    let (_, out) = call(&c, "delete_draft", json!({"id": DRAFT})).await;
    assert_eq!(out["error"], "conflict");
    let (_, out) = call(&c, "delete_draft", json!({"id": "../x"})).await;
    assert_eq!(out["error"], "invalid_argument");
    set(&state, |s| s.destroy_mismatch = false);
    let (err, out) = call(&c, "delete_draft", json!({"id": DRAFT})).await;
    assert!(!err, "{out}");
}
