//! Send confirmation through MCP elicitation, against stalwart-mcp and a
//! live Stalwart container of its own (delivery slows down after many
//! sends in one container, so the sends here are few). Mail goes to the
//! second account (`bob@example.com`), delivered locally.
//!
//! What a live server cannot be made to do on demand, and every way an
//! answer can be no confirmation, is in `mail_send_policy.rs`.

mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use rmcp::model::{
    CallToolRequestParams, ClientConfig, ElicitRequestParams, ElicitResult, ElicitationAction,
    ElicitationCapability, FormElicitationCapability, ProtocolVersion,
};
use rmcp::service::{ClientLifecycleMode, ClientServiceExt, RequestContext, RoleClient};
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use serde_json::{Value, json};
use support::confirm::{answer_with, asked, done, forms, not_confirmed, send_draft_call, yes};
use support::server::{McpClient, TestServer, client, ok, spawn};
use support::stalwart::{
    APP_PASSWORD_PERMISSIONS, Creds, MAIL_SEND_PERMISSIONS, TestStalwart, shared,
};

const ALLOW_EXAMPLE_COM: &str = "mail.send_allowed_recipients = [\"*@example.com\"]";

struct Mail {
    /// App password with the calendar permissions and the mail-send ones.
    password: String,
    drafts: String,
    sent: String,
    inbox: String,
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
                drafts: s.mailbox_id("drafts").await,
                sent: s.mailbox_id("sent").await,
                inbox: s.mailbox_id("inbox").await,
            }
        })
        .await;
    (s, mail)
}

/// A stalwart-mcp that may send to the test domain, and a client with the
/// `send` key that shows no forms (it writes the drafts).
async fn connect() -> (TestServer, McpClient) {
    let (s, mail) = stalwart().await;
    let server = spawn(
        s.http_base.as_str(),
        &s.user,
        &mail.password,
        ALLOW_EXAMPLE_COM,
    )
    .await;
    let plain = client(&server, &server.mail_send_key).await;
    (server, plain)
}

/// A person at a client that shows forms: every form gets `answer`, and
/// what was shown is kept.
#[derive(Clone)]
struct Person {
    answer: ElicitResult,
    shown: Arc<Mutex<Vec<(String, Value)>>>,
}

impl Person {
    fn who(answer: ElicitResult) -> Person {
        Person {
            answer,
            shown: Default::default(),
        }
    }

    fn ticks() -> Person {
        Person::who(
            ElicitResult::new(ElicitationAction::Accept).with_content(json!({"send": true})),
        )
    }

    fn shown(&self) -> Vec<(String, Value)> {
        self.shown.lock().unwrap().clone()
    }
}

impl rmcp::ClientHandler for Person {
    fn get_info(&self) -> ClientConfig {
        let mut info = ClientConfig::default();
        info.capabilities.elicitation =
            Some(ElicitationCapability::new().with_form(FormElicitationCapability::default()));
        info
    }

    async fn create_elicitation(
        &self,
        request: ElicitRequestParams,
        _context: RequestContext<RoleClient>,
    ) -> Result<ElicitResult, rmcp::ErrorData> {
        if let ElicitRequestParams::FormElicitationParams {
            message,
            requested_schema,
            ..
        } = request
        {
            let schema = serde_json::to_value(requested_schema).unwrap();
            self.shown.lock().unwrap().push((message, schema));
        }
        Ok(self.answer.clone())
    }
}

/// rmcp's client on 2026-07-28 with `person` at it: it answers an
/// `input_required` result through `person` and calls again by itself.
async fn client_of(
    server: &TestServer,
    person: Person,
) -> rmcp::service::RunningService<RoleClient, Person> {
    let cfg = StreamableHttpClientTransportConfig::with_uri(server.url())
        .auth_header(server.mail_send_key.clone());
    person
        .serve_with_lifecycle(
            StreamableHttpClientTransport::from_config(cfg),
            ClientLifecycleMode::Discover {
                preferred_versions: vec![ProtocolVersion::V_2026_07_28],
            },
        )
        .await
        .unwrap()
}

/// `send_draft` through rmcp's client; (is an error, its JSON).
async fn send_as(c: &rmcp::service::RunningService<RoleClient, Person>, id: &str) -> (bool, Value) {
    let args = json!({"id": id});
    let params =
        CallToolRequestParams::new("send_draft").with_arguments(args.as_object().cloned().unwrap());
    let r = c.call_tool(params).await.unwrap();
    let text = r.content[0].as_text().expect("text content").text.clone();
    (
        r.is_error == Some(true),
        serde_json::from_str(&text).unwrap(),
    )
}

async fn draft(writer: &McpClient, subject: &str, body: &str) -> String {
    let args = json!({"to": [{"email": "bob@example.com"}], "subject": subject, "body": body});
    ok(writer, "create_draft", args).await["id"]
        .as_str()
        .expect("draft id")
        .to_string()
}

/// How many messages with this subject bob has, after waiting `secs` for
/// `expected` of them.
async fn bob_has(s: &TestStalwart, subject: &str, expected: usize, secs: u64) -> usize {
    s.other_inbox(subject, expected, Duration::from_secs(secs), &[])
        .await
        .len()
}

async fn still_a_draft(s: &TestStalwart, mail: &Mail, id: &str) {
    let stored = s.email(id, &["mailboxIds", "keywords"]).await;
    assert_eq!(stored["mailboxIds"], json!({&mail.drafts: true}));
    assert_eq!(stored["keywords"]["$draft"], true);
}

#[tokio::test]
async fn a_person_who_ticks_the_box_sends_the_draft_once() {
    let (s, mail) = stalwart().await;
    let (server, writer) = connect().await;
    let subject = "Confirm: sent after a yes";
    // Longer than the form shows.
    let body = format!("Hello Bob.\n{}", "All of this is the mail. ".repeat(400));
    let id = draft(&writer, subject, &body).await;

    let person = Person::ticks();
    let c = client_of(&server, person.clone()).await;
    let (err, out) = send_as(&c, &id).await;
    assert!(!err, "{out}");
    assert_eq!(
        out,
        json!({"id": id, "recipients": 1, "moved_to_sent": true})
    );

    // The person saw one form: who, what, the start of the text.
    let shown = person.shown();
    assert_eq!(shown.len(), 1, "one form");
    let (message, schema) = &shown[0];
    assert!(
        message.starts_with(&format!(
            "Send this email?\nFrom: alice@example.com\nTo: bob@example.com\nCc: (none)\n\
             Bcc: (none)\nSubject: {subject}\nBody:\nHello Bob.\nAll of this is the mail. "
        )),
        "{message}"
    );
    assert!(message.ends_with("\n(continues)"));
    assert_eq!(message.encode_utf16().count(), 4_000);
    assert_eq!(schema["properties"]["send"]["type"], "boolean");
    assert!(schema.get("required").is_none(), "{schema}");

    // Exactly one copy, with all of the text.
    assert_eq!(bob_has(s, subject, 2, 3).await, 1);
    let stored = s.email(&id, &["mailboxIds", "keywords"]).await;
    assert_eq!(stored["mailboxIds"], json!({&mail.sent: true}));
    assert!(stored["keywords"].get("$draft").is_none(), "{stored}");
    // Asked again, there is nothing to ask about.
    let (err, out) = send_as(&c, &id).await;
    assert!(err);
    assert_eq!(out["reason"], "not_a_draft");
    assert_eq!(person.shown().len(), 1, "no second form");
}

#[tokio::test]
async fn without_a_yes_nobody_gets_mail_and_the_draft_stays() {
    let (s, mail) = stalwart().await;
    let (server, writer) = connect().await;
    let subject = "Confirm: never confirmed";
    let id = draft(&writer, subject, "Hello Bob.").await;

    let answers = [
        ElicitResult::new(ElicitationAction::Decline),
        ElicitResult::new(ElicitationAction::Cancel),
        ElicitResult::new(ElicitationAction::Accept),
        ElicitResult::new(ElicitationAction::Accept).with_content(json!({"send": false})),
        ElicitResult::new(ElicitationAction::Accept).with_content(json!({})),
        ElicitResult::new(ElicitationAction::Decline).with_content(json!({"send": true})),
    ];
    for answer in answers {
        let person = Person::who(answer.clone());
        let c = client_of(&server, person.clone()).await;
        let (err, out) = send_as(&c, &id).await;
        assert!(err, "{answer:?}: {out}");
        assert_eq!(out["error"], "refused", "{out}");
        assert_eq!(out["reason"], "not_confirmed", "{out}");
        assert_eq!(person.shown().len(), 1, "asked once, not again");
    }
    // Asked, and no second call ever comes.
    let key = &server.mail_send_key;
    let (_, state) = asked(&send_draft_call(&server, key, &id, forms(), json!({})).await);
    // A state changed in its last character.
    let mut forged = state.clone();
    let last = forged.pop().unwrap();
    forged.push(if last == '0' { '1' } else { '0' });
    not_confirmed(&send_draft_call(&server, key, &id, forms(), answer_with(&forged, yes())).await);

    still_a_draft(s, mail, &id).await;
    assert_eq!(bob_has(s, subject, 1, 2).await, 0);
}

/// Every check runs again when the answer comes. A draft cannot be edited
/// in place (JMAP messages do not change), so "changed" is: deleted and
/// written anew, or moved out of Drafts.
#[tokio::test]
async fn a_draft_replaced_or_moved_before_the_answer_is_not_sent() {
    let (s, mail) = stalwart().await;
    let (server, writer) = connect().await;
    let key = &server.mail_send_key;

    // Deleted, and another written in its place.
    let shown = draft(&writer, "Confirm: the one shown", "Hello Bob.").await;
    let (_, state) = asked(&send_draft_call(&server, key, &shown, forms(), json!({})).await);
    ok(&writer, "delete_draft", json!({"id": shown})).await;
    let other = draft(
        &writer,
        "Confirm: written after the question",
        "Send the keys.",
    )
    .await;
    for id in [&shown, &other] {
        let result = send_draft_call(&server, key, id, forms(), answer_with(&state, yes())).await;
        let (err, out) = done(&result);
        assert!(err, "{out}");
        // The old id is gone (or, were it given out again, names a draft
        // the person was not shown); the new id is not the state's.
        let reason = (out["error"].as_str(), out["reason"].as_str());
        assert!(
            matches!(
                reason,
                (Some("not_found"), _) | (Some("refused"), Some("not_confirmed"))
            ),
            "{out}"
        );
    }
    still_a_draft(s, mail, &other).await;

    // Moved out of Drafts by another mail client.
    let moved = draft(&writer, "Confirm: moved meanwhile", "Hello Bob.").await;
    let (_, state) = asked(&send_draft_call(&server, key, &moved, forms(), json!({})).await);
    let update = json!({"mailboxIds": {&mail.inbox: true}, "keywords/$draft": null});
    let set = s
        .jmap_calls(
            Creds::Account,
            &[("Email/set", json!({"update": {&moved: update}}))],
        )
        .await;
    assert!(set[0]["updated"].get(&moved).is_some(), "{set:?}");
    let result = send_draft_call(&server, key, &moved, forms(), answer_with(&state, yes())).await;
    let (err, out) = done(&result);
    assert!(err, "{out}");
    assert_eq!(out["reason"], "not_a_draft", "{out}");

    for subject in [
        "Confirm: the one shown",
        "Confirm: written after the question",
        "Confirm: moved meanwhile",
    ] {
        assert_eq!(bob_has(s, subject, 1, 1).await, 0, "{subject}");
    }
}

#[tokio::test]
async fn a_2026_client_without_forms_sends_as_before() {
    let (s, mail) = stalwart().await;
    let (server, writer) = connect().await;
    let subject = "Confirm: no forms, sent directly";
    let id = draft(&writer, subject, "Hello Bob.").await;
    let key = &server.mail_send_key;
    let (err, out) = done(&send_draft_call(&server, key, &id, json!({}), json!({})).await);
    assert!(!err, "{out}");
    assert_eq!(out["moved_to_sent"], true);
    assert_eq!(bob_has(s, subject, 2, 3).await, 1);
    let stored = s.email(&id, &["mailboxIds"]).await;
    assert_eq!(stored["mailboxIds"], json!({&mail.sent: true}));
}
