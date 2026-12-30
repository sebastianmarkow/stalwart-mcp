//! The usage log: one content-free line per tool call, in both formats,
//! against a live Stalwart container.

mod support;

use std::io::Write;
use std::sync::{Arc, Mutex, OnceLock};

use serde_json::{Value, json};
use stalwart_mcp::config::LogFormat;
use support::confirm::{answer_with, asked, done, forms, send_draft_call, yes};
use support::server::{TestServer, call, call_text, call_unknown, client, ok, spawn};
use support::stalwart::{APP_PASSWORD_PERMISSIONS, MAIL_SEND_PERMISSIONS, TestStalwart, shared};
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

#[derive(Clone, Default)]
struct Sink(Arc<Mutex<Vec<u8>>>);

impl Write for Sink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Sink {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
    }
}

/// The whole log of this test binary, once as text and once as JSON.
static SINKS: OnceLock<(Sink, Sink)> = OnceLock::new();

fn sinks() -> &'static (Sink, Sink) {
    SINKS.get_or_init(|| {
        let (text, json) = (Sink::default(), Sink::default());
        let (t, j) = (text.clone(), json.clone());
        tracing_subscriber::registry()
            .with(LevelFilter::DEBUG)
            .with(stalwart_mcp::logging::layer(
                LogFormat::Text,
                move || t.clone(),
                false,
            ))
            .with(stalwart_mcp::logging::layer(
                LogFormat::Json,
                move || j.clone(),
                false,
            ))
            .try_init()
            .expect("the first subscriber of this binary");
        (text, json)
    })
}

/// The usage lines of `tool` in the JSON log, oldest first, with the
/// members of `fields` next to `level`, `target` and `timestamp`. Every
/// line of the JSON log has to be one object with its fields in `fields`.
fn usage(tool: &str) -> Vec<Value> {
    sinks()
        .1
        .text()
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap_or_else(|e| panic!("{e}: {l}")))
        .map(|mut l| {
            let fields = l["fields"].take();
            let Value::Object(fields) = fields else {
                panic!("no fields in {l}");
            };
            l.as_object_mut().unwrap().extend(fields);
            l
        })
        .filter(|l| l["message"] == "tool call" && l["tool"] == tool)
        .collect()
}

/// The text lines of the usage lines of `tool`.
fn usage_text(tool: &str) -> Vec<String> {
    sinks()
        .0
        .text()
        .lines()
        .filter(|l| l.contains("tool call") && l.contains(&format!("tool=\"{tool}\"")))
        .map(String::from)
        .collect()
}

/// The newest usage line of `tool` from `client` with these `params`.
fn line(tool: &str, client: &str, params: &str) -> Value {
    usage(tool)
        .into_iter()
        .rev()
        .find(|l| l["client"] == client && l["params"] == params)
        .unwrap_or_else(|| panic!("no usage line of {tool} by {client} with params {params:?}"))
}

/// Every field the spec names is there, of the right kind.
fn assert_shape(l: &Value) {
    for key in ["client", "tool", "outcome", "params"] {
        assert!(l[key].is_string(), "{key}: {l}");
    }
    for key in ["duration_ms", "result_bytes"] {
        assert!(l[key].is_u64(), "{key}: {l}");
    }
    assert!(l["truncated"].is_boolean(), "truncated: {l}");
    assert_eq!(l["level"], "INFO", "{l}");
}

struct Mail {
    password: String,
}

static MAIL: tokio::sync::OnceCell<Mail> = tokio::sync::OnceCell::const_new();

async fn stalwart() -> (&'static TestStalwart, &'static Mail) {
    let s = shared().await;
    let mail = MAIL
        .get_or_init(|| async {
            let permissions: Vec<&str> = APP_PASSWORD_PERMISSIONS
                .iter()
                .chain(MAIL_SEND_PERMISSIONS.iter().skip(1))
                .copied()
                .collect();
            Mail {
                password: s.create_app_password(&permissions).await,
            }
        })
        .await;
    (s, mail)
}

async fn connect(extra: &str) -> (&'static TestStalwart, TestServer) {
    sinks();
    let (s, mail) = stalwart().await;
    let server = spawn(s.http_base.as_str(), &s.user, &mail.password, extra).await;
    (s, server)
}

/// The log is one for the whole binary: a test that counts or looks for
/// the newest line has it to itself.
static ONE_AT_A_TIME: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const ALLOW_EXAMPLE_COM: &str = "mail.send_allowed_recipients = [\"*@example.com\"]";

#[tokio::test]
async fn a_successful_call_has_every_field() {
    let _one = ONE_AT_A_TIME.lock().await;
    let (_, server) = connect("").await;
    let c = client(&server, &server.key).await;
    ok(
        &c,
        "create_event",
        json!({"summary": "Plover walk", "start": "2027-03-01T10:00"}),
    )
    .await;
    let args = json!({"from": "2027-03-01", "to": "2027-03-02", "text": "Plover"});
    let (err, text) = call_text(&c, "list_events", args).await;
    assert!(!err, "{text}");

    let l = line("list_events", "test-client", "from,text,to");
    assert_shape(&l);
    assert_eq!(l["outcome"], "ok", "{l}");
    assert!(l.get("reason").is_none(), "{l}");
    assert_eq!(l["result_bytes"], text.len(), "the bytes the client got");
    assert_eq!(l["truncated"], false, "{l}");
    assert_eq!(l["items"], 1, "{l}");
    assert!(l.get("confirmation").is_none(), "{l}");

    // A result without a list has no `items`.
    ok(&c, "list_collections", json!({})).await;
    let l = line("list_collections", "test-client", "");
    assert_shape(&l);
    assert_eq!(l["items"], 1, "{l}");
    let l = usage("create_event").pop().unwrap();
    assert_shape(&l);
    assert!(l.get("items").is_none(), "{l}");
    assert_eq!(l["params"], "start,summary", "{l}");

    // The same line as text.
    let text_line = usage_text("list_events")
        .pop()
        .expect("a usage line in the text log");
    for part in [
        "INFO",
        "client=\"test-client\"",
        "outcome=\"ok\"",
        "truncated=false",
        "items=1",
        "params=\"from,text,to\"",
    ] {
        assert!(text_line.contains(part), "{part}: {text_line}");
    }
    assert!(text_line.contains("duration_ms="), "{text_line}");
    assert!(text_line.contains("result_bytes="), "{text_line}");
}

#[tokio::test]
async fn a_refusal_carries_its_reason() {
    let _one = ONE_AT_A_TIME.lock().await;
    // No allowlist: send_draft is refused before it looks at anything.
    let (_, server) = connect("").await;
    let c = client(&server, &server.mail_send_key).await;
    let (err, out) = call(&c, "send_draft", json!({"id": "d1"})).await;
    assert!(err);
    assert_eq!(out["reason"], "send_not_configured");
    let l = line("send_draft", "test-mail-sender", "id");
    assert_shape(&l);
    assert_eq!(l["outcome"], "refused", "{l}");
    assert_eq!(l["reason"], "send_not_configured", "{l}");
    assert!(l.get("items").is_none(), "{l}");
    // Plain rmcp client: no forms, so the key's own approval is all there is.
    assert_eq!(l["confirmation"], "not_available", "{l}");
    let text_line = usage_text("send_draft").pop().unwrap();
    assert!(text_line.contains("outcome=\"refused\""), "{text_line}");
    assert!(
        text_line.contains("reason=\"send_not_configured\""),
        "{text_line}"
    );

    // A key without the level is refused by its code alone.
    let reader = client(&server, &server.read_key).await;
    let (err, _) = call(
        &reader,
        "create_event",
        json!({"summary": "x", "start": "2027-03-01"}),
    )
    .await;
    assert!(err);
    let l = line("create_event", "test-reader", "start,summary");
    assert_shape(&l);
    assert_eq!(l["outcome"], "not_permitted", "{l}");
    assert!(l.get("reason").is_none(), "{l}");
}

#[tokio::test]
async fn an_invalid_argument_is_a_line_too() {
    let _one = ONE_AT_A_TIME.lock().await;
    let (_, server) = connect("").await;
    let c = client(&server, &server.key).await;
    // A missing argument, a wrong value, an argument the tool has not.
    let (err, _) = call(&c, "list_events", json!({"from": "2027-03-01"})).await;
    assert!(err);
    let l = line("list_events", "test-client", "from");
    assert_shape(&l);
    assert_eq!(l["outcome"], "invalid_argument", "{l}");
    assert!(l.get("reason").is_none(), "{l}");

    let (err, _) = call(&c, "list_events", json!({"from": "nope", "to": "nope"})).await;
    assert!(err);
    assert_eq!(
        line("list_events", "test-client", "from,to")["outcome"],
        "invalid_argument"
    );

    // A name the tool does not have is not written: the client chooses it.
    let (err, _) = call(
        &c,
        "list_events",
        json!({"from": "2027-03-01", "to": "2027-03-02", "zz\nforged": 1}),
    )
    .await;
    assert!(err);
    let l = line("list_events", "test-client", "(unknown),from,to");
    assert_eq!(l["outcome"], "invalid_argument", "{l}");
    assert!(!sinks().0.text().contains("forged"));
    assert!(!sinks().1.text().contains("forged"));
}

#[tokio::test]
async fn send_draft_says_what_became_of_the_confirmation() {
    let _one = ONE_AT_A_TIME.lock().await;
    let (s, server) = connect(ALLOW_EXAMPLE_COM).await;
    let writer = client(&server, &server.mail_send_key).await;
    let draft = |subject: &'static str| {
        let writer = &writer;
        async move {
            let args = json!({"to": [{"email": "bob@example.com"}], "subject": subject,
                "body": "Hello Bob."});
            ok(writer, "create_draft", args).await["id"]
                .as_str()
                .unwrap()
                .to_string()
        }
    };
    let key = &server.mail_send_key;
    let before = usage("send_draft").len();
    let confirmation = |n: usize| {
        let all = usage("send_draft");
        assert_eq!(all.len() - before, n, "{all:?}");
        let l = all.last().unwrap().clone();
        assert_shape(&l);
        l
    };

    let first = draft("Usage log: asked, declined, confirmed").await;
    let (_, state) = asked(&send_draft_call(&server, key, &first, forms(), json!({})).await);
    let l = confirmation(1);
    assert_eq!(l["confirmation"], "asked", "{l}");
    assert_eq!(l["outcome"], "ok", "asking is not an error: {l}");
    assert!(l.get("reason").is_none(), "{l}");

    let no = json!({"action": "decline"});
    let result = send_draft_call(&server, key, &first, forms(), answer_with(&state, no)).await;
    assert!(done(&result).0);
    let l = confirmation(2);
    assert_eq!(l["confirmation"], "declined", "{l}");
    assert_eq!(l["outcome"], "refused", "{l}");
    assert_eq!(l["reason"], "not_confirmed", "{l}");

    let (_, state) = asked(&send_draft_call(&server, key, &first, forms(), json!({})).await);
    let result = send_draft_call(&server, key, &first, forms(), answer_with(&state, yes())).await;
    assert!(!done(&result).0);
    let l = confirmation(4);
    assert_eq!(l["confirmation"], "confirmed", "{l}");
    assert_eq!(l["outcome"], "ok", "{l}");

    // A client that shows no forms: its own approval of the call is all.
    let second = draft("Usage log: no forms").await;
    ok(&writer, "send_draft", json!({"id": second})).await;
    let l = confirmation(5);
    assert_eq!(l["confirmation"], "not_available", "{l}");
    assert_eq!(l["outcome"], "ok", "{l}");

    // The state of the question is nowhere in the log.
    for log in [sinks().0.text(), sinks().1.text()] {
        assert!(!log.contains(&state), "the state is in the log");
    }
    let _ = s;
}

/// Values that arrive as arguments, in every place a tool takes one, and
/// that no log line may hold: not in a call that works, not in one that is
/// refused, not in one that is invalid, in either format.
#[tokio::test]
async fn argument_values_never_reach_the_log() {
    let _one = ONE_AT_A_TIME.lock().await;
    let (_, server) = connect(ALLOW_EXAMPLE_COM).await;
    let all = client(&server, &server.mail_send_key).await;
    let calendar = client(&server, &server.key).await;
    let reader = client(&server, &server.read_key).await;

    let markers = [
        "harrier-marker@example.com",
        "Subject kittiwake-marker",
        "Body curlew-marker second line",
        "Summary godwit-marker",
        "Place avocet-marker",
        "Note dunlin-marker",
        "turnstone-marker",
        "knot-marker",
        "sanderling-marker",
        "ruff-marker",
        "skua-marker",
    ];
    let [
        address,
        subject,
        body,
        summary,
        place,
        note,
        id,
        name,
        text,
        other,
        thing,
    ] = markers;

    // Calls that work.
    ok(
        &calendar,
        "create_event",
        json!({"summary": summary, "start": "2027-04-01T10:00", "location": place,
               "description": note}),
    )
    .await;
    ok(
        &calendar,
        "list_events",
        json!({"from": "2027-04-01", "to": "2027-04-02", "text": text}),
    )
    .await;
    let drafted = ok(
        &all,
        "create_draft",
        json!({"to": [{"email": address, "name": other}], "subject": subject, "body": body}),
    )
    .await;
    ok(
        &all,
        "search_emails",
        json!({"text": text, "from": address}),
    )
    .await;
    ok(&all, "delete_draft", json!({"id": drafted["id"]})).await;
    // Refused by the key, and by the server.
    call(
        &reader,
        "create_event",
        json!({"summary": summary, "start": "2027-04-01", "location": place}),
    )
    .await;
    call(&all, "send_draft", json!({"id": id})).await;
    // Invalid: a bad id, a wrong value, a name the tool has not, a tool
    // there is not.
    call(&all, "get_email", json!({"id": id})).await;
    call(&all, "get_thread", json!({"id": thing})).await;
    call(&calendar, "get_item", json!({"id": id, name: text})).await;
    call(
        &calendar,
        "list_events",
        json!({"from": summary, "to": body}),
    )
    .await;
    call(&all, "create_draft", json!({"to": address, "body": body})).await;
    call_unknown(&all, name, json!({"id": id, "text": text})).await;
    // A question, and its state.
    let draft = ok(
        &all,
        "create_draft",
        json!({"to": [{"email": address}], "subject": subject, "body": body}),
    )
    .await;
    let asked_for = send_draft_call(
        &server,
        &server.mail_send_key,
        draft["id"].as_str().unwrap(),
        forms(),
        json!({}),
    )
    .await;
    let (message, state) = asked(&asked_for);
    assert!(message.contains(address), "the person is shown the address");

    let (text_log, json_log) = (sinks().0.text(), sinks().1.text());
    assert!(text_log.contains("tool call") && json_log.contains("tool call"));
    for (format, log) in [("text", &text_log), ("json", &json_log)] {
        for marker in markers.iter().copied().chain([state.as_str()]) {
            assert!(!log.contains(marker), "{marker} is in the {format} log");
        }
    }
    // Every line of the JSON log is one object.
    for l in json_log.lines() {
        serde_json::from_str::<Value>(l).unwrap_or_else(|e| panic!("{e}: {l}"));
    }
}
