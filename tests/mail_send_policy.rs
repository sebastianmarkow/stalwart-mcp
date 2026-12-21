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

// ---- confirmation by the person (elicitation, 2026-07-28) -------------------

use std::sync::atomic::{AtomicI64, Ordering};

use support::confirm::{answer_with, asked, done, forms, not_confirmed, send_draft_call, yes};
use support::server::{TestServer, meta_2026, rpc, spawn_ahead};

/// A stalwart-mcp in front of the stand-in, to be called over the wire;
/// its clock is `ahead` seconds ahead.
async fn wired(extra_toml: &str) -> (Shared, TestServer, Arc<AtomicI64>) {
    let (url, state) = stand_in().await;
    let ahead = Arc::new(AtomicI64::new(0));
    let server = spawn_ahead(&url, "alice@example.com", "x", extra_toml, ahead.clone()).await;
    (state, server, ahead)
}

/// One `send_draft` call for the stand-in's draft, as a 2026-07-28 client
/// sends it with the `send` key.
async fn wire_send(server: &TestServer, capabilities: Value, more: Value) -> Value {
    wire_send_of(server, DRAFT, capabilities, more).await
}

async fn wire_send_of(server: &TestServer, id: &str, capabilities: Value, more: Value) -> Value {
    send_draft_call(server, &server.mail_send_key, id, capabilities, more).await
}

fn submissions(state: &Shared) -> usize {
    state.lock().unwrap().submissions.len()
}

#[tokio::test]
async fn a_client_that_shows_forms_is_asked_and_nothing_is_sent() {
    let (state, server, _) = wired(CAP_ONE).await;
    set(&state, |s| {
        s.draft["cc"] = json!([{"name": "Carol", "email": "carol@example.com"}]);
        s.draft["subject"] = json!("Lunch");
    });
    for capabilities in [
        forms(),
        json!({"elicitation": {}}),
        json!({"elicitation": {"form": {}, "url": {}}}),
    ] {
        let result = wire_send(&server, capabilities, json!({})).await;
        let (message, request_state) = asked(&result);
        assert_eq!(
            message,
            "Send this email?\nFrom: alice@example.com\nTo: bob@example.com\n\
             Cc: carol@example.com\nBcc: (none)\nSubject: Lunch\nBody:\nNoon?\n"
        );
        assert!(request_state.contains(DRAFT));
        assert!(
            !request_state.contains("Noon"),
            "no draft text in the state"
        );
        assert!(!request_state.contains("example.com"));
    }
    let s = state.lock().unwrap();
    assert!(s.submissions.is_empty(), "asking sends nothing");
    assert!(s.email_sets.is_empty(), "and changes nothing");
    assert!(!s.moved);
}

#[tokio::test]
async fn an_answer_with_true_sends_exactly_once() {
    let (state, server, _) = wired(CAP_ONE).await;
    // Asking takes nothing from the daily cap of one: asked twice, the
    // one send is still there.
    let (_, unused) = asked(&wire_send(&server, forms(), json!({})).await);
    let (_, request_state) = asked(&wire_send(&server, forms(), json!({})).await);
    assert_eq!(submissions(&state), 0);

    let result = wire_send(&server, forms(), answer_with(&request_state, yes())).await;
    let (err, out) = done(&result);
    assert!(!err, "{out}");
    assert_eq!(
        out,
        json!({"id": DRAFT, "recipients": 1, "moved_to_sent": true})
    );
    assert_eq!(submissions(&state), 1);
    let rcpt = state.lock().unwrap().submissions[0]["create"]["s"]["envelope"]["rcptTo"].clone();
    assert_eq!(
        rcpt,
        json!([{"email": "bob@example.com", "parameters": null}])
    );

    // The same answer again, and the other state: the draft is sent.
    for state_again in [&request_state, &unused] {
        let again = wire_send(&server, forms(), answer_with(state_again, yes())).await;
        let (err, out) = done(&again);
        assert!(err, "{out}");
        assert_eq!(out["reason"], "not_a_draft", "{out}");
    }
    assert_eq!(submissions(&state), 1);
}

/// A confirmation is used up by the submission it led to, whatever became
/// of that: the same answer does not submit a second time.
#[tokio::test]
async fn a_confirmation_is_good_for_one_submission() {
    let (state, server, _) = wired("mail.send_allowed_recipients = [\"*@example.com\"]").await;
    for first in [
        Submission::Http500,
        Submission::NoResponse,
        Submission::NotCreated,
        Submission::Created { moves_draft: false },
    ] {
        set(&state, |s| {
            s.submission = first;
            s.updates_work = false;
        });
        let before = submissions(&state);
        let (_, request_state) = asked(&wire_send(&server, forms(), json!({})).await);
        wire_send(&server, forms(), answer_with(&request_state, yes())).await;
        assert_eq!(submissions(&state), before + 1);
        // The draft is still in Drafts, and the stand-in would take it now.
        set(&state, |s| {
            s.submission = Submission::Created { moves_draft: true }
        });
        let again = wire_send(&server, forms(), answer_with(&request_state, yes())).await;
        let (err, out) = done(&again);
        assert!(err, "{out}");
        assert_eq!(out["error"], "refused", "{out}");
        // Sent and left in Drafts, it is known as sent; in every other
        // case the draft could go out, and the used state stops it.
        let sent_before = first == Submission::Created { moves_draft: false };
        let reason = if sent_before {
            "not_a_draft"
        } else {
            "not_confirmed"
        };
        assert_eq!(out["reason"], reason, "{out}");
        assert_eq!(submissions(&state), before + 1, "no second submission");
    }
}

/// A used confirmation stays used when the clock goes back: it is not
/// forgotten as "ended" and then found good again.
#[tokio::test]
async fn a_used_confirmation_does_not_come_back_with_the_clock() {
    let (state, server, ahead) = wired("mail.send_allowed_recipients = [\"*@example.com\"]").await;
    set(&state, |s| s.submission = Submission::Http500);
    let (_, first) = asked(&wire_send(&server, forms(), json!({})).await);
    wire_send(&server, forms(), answer_with(&first, yes())).await;
    // Later than the first state lasts, another confirmed submission.
    ahead.store(700, Ordering::SeqCst);
    let (_, second) = asked(&wire_send(&server, forms(), json!({})).await);
    wire_send(&server, forms(), answer_with(&second, yes())).await;
    assert_eq!(submissions(&state), 2);
    // The clock steps back to when the first state was good.
    ahead.store(0, Ordering::SeqCst);
    set(&state, |s| {
        s.submission = Submission::Created { moves_draft: true }
    });
    for used in [&first, &second] {
        not_confirmed(&wire_send(&server, forms(), answer_with(used, yes())).await);
    }
    assert_eq!(
        submissions(&state),
        2,
        "no submission on a used confirmation"
    );
}

/// One send at a time: of the same answer sent several times at once, the
/// first uses the confirmation up.
#[tokio::test]
async fn the_same_answer_several_times_at_once_submits_once() {
    let (state, server, _) = wired("mail.send_allowed_recipients = [\"*@example.com\"]").await;
    set(&state, |s| s.submission = Submission::Http500);
    let (_, request_state) = asked(&wire_send(&server, forms(), json!({})).await);
    let answer = answer_with(&request_state, yes());
    let calls = (0..8).map(|_| wire_send(&server, forms(), answer.clone()));
    futures::future::join_all(calls).await;
    assert_eq!(submissions(&state), 1);
}

#[tokio::test]
async fn everything_but_a_valid_yes_sends_nothing() {
    let (state, server, ahead) = wired(CAP_ONE).await;
    let (_, request_state) = asked(&wire_send(&server, forms(), json!({})).await);

    // The person's answer, with the right state.
    for response in [
        json!({"action": "decline"}),
        json!({"action": "decline", "content": {"send": true}}),
        json!({"action": "cancel"}),
        json!({"action": "accept", "content": {"send": false}}),
        json!({"action": "accept", "content": {}}),
        json!({"action": "accept"}),
        json!({"action": "accept", "content": {"send": "true"}}),
        json!({"action": "accept", "content": {"send": 1}}),
        json!({"action": "approve", "content": {"send": true}}),
        json!({}),
        json!("accept"),
        json!(true),
        json!(null),
    ] {
        let result = wire_send(&server, forms(), answer_with(&request_state, response)).await;
        not_confirmed(&result);
    }

    // A state changed in one place: in its code, its draft, its time.
    let mut tampered = Vec::new();
    let last = request_state.len() - 1;
    for at in [0, 3, request_state.len() / 2, last] {
        let mut bytes = request_state.clone().into_bytes();
        bytes[at] = if bytes[at] == b'0' { b'1' } else { b'0' };
        tampered.push(String::from_utf8(bytes).unwrap());
    }
    tampered.push(request_state.replace(DRAFT, "draft2"));
    tampered.push(format!("{request_state}0"));
    tampered.push(request_state[..last].to_string());
    tampered.push(String::new());
    tampered.push("v1.draft1.9999999999.00.00".to_string());
    for forged in &tampered {
        assert_ne!(forged, &request_state);
        not_confirmed(&wire_send(&server, forms(), answer_with(forged, yes())).await);
    }

    // No state, no response, a response under another name, no response
    // at all.
    for more in [
        json!({"inputResponses": {"confirm_send": yes()}}),
        json!({"requestState": request_state}),
        json!({"requestState": request_state, "inputResponses": {}}),
        json!({"requestState": request_state, "inputResponses": {"other": yes()}}),
        json!({"inputResponses": {}}),
    ] {
        not_confirmed(&wire_send(&server, forms(), more).await);
    }
    // The same without the capability on the answering call: a call that
    // answers is never a call that sends as before.
    for more in [
        json!({"requestState": request_state}),
        json!({"inputResponses": {"confirm_send": json!({"action": "decline"})}}),
        answer_with(&request_state, json!({"action": "cancel"})),
        answer_with("x", yes()),
    ] {
        not_confirmed(&wire_send(&server, json!({}), more).await);
    }

    // A state for another draft: this one answers for `draft2`.
    let other = wire_send_of(
        &server,
        "draft2",
        forms(),
        answer_with(&request_state, yes()),
    )
    .await;
    not_confirmed(&other);

    // A state of another process (a restart): its key is another.
    let (url, _) = stand_in().await;
    let restarted = spawn(&url, "alice@example.com", "x", CAP_ONE).await;
    not_confirmed(&wire_send(&restarted, forms(), answer_with(&request_state, yes())).await);

    // Too late: ten minutes after the form went out.
    ahead.store(600, Ordering::SeqCst);
    let late =
        not_confirmed(&wire_send(&server, forms(), answer_with(&request_state, yes())).await);
    assert!(
        late["message"].as_str().unwrap().contains("too late"),
        "{late}"
    );
    ahead.store(0, Ordering::SeqCst);

    {
        let s = state.lock().unwrap();
        assert!(s.submissions.is_empty(), "nothing was submitted");
        assert!(s.email_sets.is_empty());
        assert!(!s.moved);
    }
    // None of it took the day's one send, or used the state up: a minute
    // before it ends, the yes still sends. (A minute, not a second: real time
    // passes during the test too, and the state counts whole seconds.)
    ahead.store(540, Ordering::SeqCst);
    let result = wire_send(&server, forms(), answer_with(&request_state, yes())).await;
    let (err, out) = done(&result);
    assert!(!err, "{out}");
    assert_eq!(submissions(&state), 1);
}

/// Every send check runs again when the answer comes: the draft may be
/// another by then.
#[tokio::test]
async fn a_draft_changed_between_the_request_and_the_answer_is_not_sent() {
    let (state, server, _) = wired("mail.send_allowed_recipients = [\"*@example.com\"]").await;
    let original = state.lock().unwrap().draft.clone();
    // What the person was not shown, with the reason each is refused for.
    let changes: [(&str, Value, &str); 6] = [
        (
            "bcc",
            json!([{"name": null, "email": "carol@example.com"}]),
            "not_confirmed",
        ),
        (
            "to",
            json!([{"name": null, "email": "carol@example.com"}]),
            "not_confirmed",
        ),
        (
            "to",
            json!([{"name": "Robert", "email": "bob@example.com"}]),
            "not_confirmed",
        ),
        ("subject", json!("Another subject"), "not_confirmed"),
        (
            "to",
            json!([{"name": null, "email": "eve@example.org"}]),
            "recipient_not_allowed",
        ),
        (
            "from",
            json!([{"name": null, "email": "mallory@example.com"}]),
            "unknown_sender",
        ),
    ];
    for (field, value, reason) in changes {
        set(&state, |s| s.draft = original.clone());
        let (_, request_state) = asked(&wire_send(&server, forms(), json!({})).await);
        set(&state, |s| s.draft[field] = value.clone());
        let result = wire_send(&server, forms(), answer_with(&request_state, yes())).await;
        let (err, out) = done(&result);
        assert!(err, "{field}: {out}");
        assert_eq!(out["error"], "refused", "{field}: {out}");
        assert_eq!(out["reason"], reason, "{field}: {out}");
        if reason == "not_confirmed" {
            assert!(
                out["message"].as_str().unwrap().contains("not the one"),
                "{out}"
            );
        }
    }
    // Sent or moved by someone else meanwhile: no draft any more.
    set(&state, |s| s.draft = original.clone());
    let (_, request_state) = asked(&wire_send(&server, forms(), json!({})).await);
    set(&state, |s| s.moved = true);
    let result = wire_send(&server, forms(), answer_with(&request_state, yes())).await;
    assert_eq!(done(&result).1["reason"], "not_a_draft");
    // Deleted meanwhile.
    set(&state, |s| {
        s.moved = false;
        s.destroyed = true;
    });
    let result = wire_send(&server, forms(), answer_with(&request_state, yes())).await;
    assert_eq!(done(&result).1["error"], "not_found");
    assert_eq!(submissions(&state), 0);
}

#[tokio::test]
async fn a_call_without_the_capability_sends_as_before() {
    // 2026-07-28 without elicitation, and with links only: no form can be
    // shown, so none is asked for.
    for capabilities in [
        json!({}),
        json!({"elicitation": {"url": {}}}),
        json!({"sampling": {}}),
    ] {
        let (state, server, _) = wired(CAP_ONE).await;
        let result = wire_send(&server, capabilities.clone(), json!({})).await;
        let (err, out) = done(&result);
        assert!(!err, "{capabilities}: {out}");
        assert_eq!(out["moved_to_sent"], true);
        assert_eq!(submissions(&state), 1, "{capabilities}");
    }
    // An older version, whatever the call claims in its `_meta`: it has no
    // way to be asked.
    let (state, server, _) = wired(CAP_ONE).await;
    let mut meta = meta_2026(forms());
    meta["io.modelcontextprotocol/protocolVersion"] = json!("2025-11-25");
    let body = json!({"jsonrpc": "2.0", "id": 7, "method": "tools/call", "params": {
        "name": "send_draft", "arguments": {"id": DRAFT}, "_meta": meta}});
    let (status, out) = rpc(
        &server,
        Some(&server.mail_send_key),
        Some("2025-11-25"),
        body,
    )
    .await;
    assert_eq!(status, 200, "{out}");
    let (err, out) = done(&out["result"]);
    assert!(!err, "{out}");
    assert_eq!(submissions(&state), 1);
    // rmcp's client after `initialize`, as every other test here sends.
    let (state, c, _server) = connect(CAP_ONE).await;
    let (err, out) = send(&c).await;
    assert!(!err, "{out}");
    assert_eq!(submissions(&state), 1);
}

/// What would be refused anyway is refused at once: the person is not
/// asked about a draft that cannot be sent.
#[tokio::test]
async fn a_send_that_would_be_refused_is_not_asked_about() {
    let (state, server, _) = wired("").await;
    let (err, out) = done(&wire_send(&server, forms(), json!({})).await);
    assert!(err);
    assert_eq!(out["reason"], "send_not_configured");

    let (state2, server, _) = wired(CAP_ONE).await;
    set(&state2, |s| {
        s.draft["to"] = json!([{"name": null, "email": "eve@example.org"}]);
    });
    let (_, out) = done(&wire_send(&server, forms(), json!({})).await);
    assert_eq!(out["reason"], "recipient_not_allowed");
    set(&state2, |s| {
        s.draft["to"] = json!([{"name": null, "email": "bob@example.com"}]);
        s.moved = true;
    });
    let (_, out) = done(&wire_send(&server, forms(), json!({})).await);
    assert_eq!(out["reason"], "not_a_draft");
    // The day's sends are used up: asking would only lead to a refusal.
    set(&state2, |s| s.moved = false);
    let (err, out) = done(&wire_send(&server, json!({}), json!({})).await);
    assert!(!err, "{out}");
    set(&state2, |s| s.moved = false);
    let (_, out) = done(&wire_send(&server, forms(), json!({})).await);
    assert_eq!(out["reason"], "limit_reached");
    assert_eq!(submissions(&state) + submissions(&state2), 1);
}

/// Sender, recipients and subject are shown whole, or the mail is not
/// sent through a client that confirms.
#[tokio::test]
async fn recipients_too_long_to_show_are_not_asked_about_and_not_sent() {
    let (state, server, _) = wired("mail.send_allowed_recipients = [\"*@example.com\"]").await;
    let many: Vec<Value> = (0..50)
        .map(|i| json!({"name": null, "email": format!("{}{i:02}@example.com", "r".repeat(60))}))
        .collect();
    set(&state, |s| s.draft["to"] = json!(many));
    let (err, out) = done(&wire_send(&server, forms(), json!({})).await);
    assert!(err, "{out}");
    assert_eq!(out["reason"], "not_sendable", "{out}");
    assert!(
        out["message"].as_str().unwrap().contains("confirm"),
        "{out}"
    );
    assert_eq!(submissions(&state), 0);
}

#[tokio::test]
async fn confirmed_sends_keep_the_counter_rules() {
    // Rejected: Stalwart took nothing, the count is given back.
    let (state, server, _) = wired(CAP_ONE).await;
    set(&state, |s| s.submission = Submission::NotCreated);
    let (_, request_state) = asked(&wire_send(&server, forms(), json!({})).await);
    let (err, out) = done(&wire_send(&server, forms(), answer_with(&request_state, yes())).await);
    assert!(err);
    assert_eq!(out["reason"], "submission_rejected", "{out}");
    set(&state, |s| {
        s.submission = Submission::Created { moves_draft: true }
    });
    let (_, request_state) = asked(&wire_send(&server, forms(), json!({})).await);
    let (err, out) = done(&wire_send(&server, forms(), answer_with(&request_state, yes())).await);
    assert!(!err, "the day's one send was given back: {out}");
    assert_eq!(submissions(&state), 2);

    // Unknown: the mail may be out, the count stays.
    for unknown in [Submission::Http500, Submission::NoResponse] {
        let (state, server, _) = wired(CAP_ONE).await;
        set(&state, |s| s.submission = unknown);
        let (_, request_state) = asked(&wire_send(&server, forms(), json!({})).await);
        let (err, out) =
            done(&wire_send(&server, forms(), answer_with(&request_state, yes())).await);
        assert!(err);
        assert_eq!(out["error"], "upstream_error", "{out}");
        set(&state, |s| {
            s.submission = Submission::Created { moves_draft: true }
        });
        let (err, out) = done(&wire_send(&server, forms(), json!({})).await);
        assert!(err);
        assert_eq!(out["reason"], "limit_reached", "the count stayed: {out}");
        assert_eq!(submissions(&state), 1);
    }

    // Declined: nothing was counted, so nothing is given back either: a
    // second cap of one is not opened by a no.
    let (state, server, _) = wired(CAP_ONE).await;
    let (_, request_state) = asked(&wire_send(&server, forms(), json!({})).await);
    let declined = answer_with(&request_state, json!({"action": "decline"}));
    not_confirmed(&wire_send(&server, forms(), declined).await);
    let (err, _) = done(&wire_send(&server, json!({}), json!({})).await);
    assert!(!err);
    set(&state, |s| s.moved = false);
    let (_, out) = done(&wire_send(&server, json!({}), json!({})).await);
    assert_eq!(out["reason"], "limit_reached");
    assert_eq!(submissions(&state), 1);
}

/// The log says that a confirmation was asked for and how it ended, and
/// holds neither the state nor anything of the draft.
#[tokio::test]
async fn confirmation_logs_hold_no_state_and_no_draft_text() {
    let (state, server, _) = wired(CAP_ONE).await;
    set(&state, |s| {
        s.draft["subject"] = json!("limpet-marker");
        s.draft["to"] = json!([{"name": "Whelk", "email": "barnacle-marker@example.com"}]);
    });
    let (_, declined_state) = asked(&wire_send(&server, forms(), json!({})).await);
    let no = answer_with(&declined_state, json!({"action": "decline"}));
    not_confirmed(&wire_send(&server, forms(), no).await);
    not_confirmed(&wire_send(&server, forms(), answer_with("v1.winkle-marker", yes())).await);
    let (_, request_state) = asked(&wire_send(&server, forms(), json!({})).await);
    let (err, _) = done(&wire_send(&server, forms(), answer_with(&request_state, yes())).await);
    assert!(!err);

    let logs = captured_logs();
    for expected in [
        "send confirmation requested",
        "why=\"declined\"",
        "why=\"invalid_state\"",
        "confirmed=true",
    ] {
        assert!(logs.contains(expected), "{expected} is logged");
    }
    let code = request_state.rsplit('.').next().unwrap();
    let declined_code = declined_state.rsplit('.').next().unwrap();
    for secret in [
        request_state.as_str(),
        declined_state.as_str(),
        code,
        declined_code,
        "winkle-marker",
        "limpet-marker",
        "barnacle-marker",
        "Whelk",
        "Noon",
        "Send this email",
    ] {
        assert!(!logs.contains(secret), "{secret} is in the log");
    }
}
