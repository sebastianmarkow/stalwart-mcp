//! Several agents at once: four keys with different levels (calendar,
//! tasks, mail, all) call one stalwart-mcp at the same time, each through
//! an MCP client of its own, against a Stalwart container of this file's
//! own. They read, write shared items, make drafts and send.
//!
//! What has to hold: every call ends in a result or in the error that was
//! expected of it, two writers of one item give one success and one
//! `conflict`, the daily counts are exact, and no call times out. The
//! latencies the test saw are printed (`cargo test --test multi_agent --
//! --nocapture`); nothing is asserted about them but the timeout, so a
//! slow runner does not fail it.

mod support;

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use support::server::{McpClient, call_text, client_at};
use support::stalwart::{APP_PASSWORD_PERMISSIONS, Creds, MAIL_SEND_PERMISSIONS, TestStalwart};

/// Longest one call may take. The server's own deadline is 120 s; a call
/// that needs half of that on a test container is stuck.
const CALL_TIMEOUT: Duration = Duration::from_secs(60);

/// The limits of the server under test, small enough to reach.
const WRITES_PER_DAY: usize = 24;
const DELETES_PER_DAY: usize = 6;

/// Calls fired past a limit: these have to be refused, the others not.
const OVER: usize = 3;

/// Rounds of two writers on one item.
const ROUNDS: usize = 4;

const SUBJECT: &str = "Multi-agent: hello Bob";

const WRITE_TOOLS: [&str; 6] = [
    "create_event",
    "update_event",
    "create_task",
    "update_task",
    "create_draft",
    "organize_email",
];
const DELETE_TOOLS: [&str; 2] = ["delete_item", "delete_draft"];

/// One call as the test saw it.
struct Seen {
    agent: &'static str,
    tool: String,
    took: Duration,
    /// `ok`, or the error's reason or code.
    outcome: String,
}

type Log = Arc<Mutex<Vec<Seen>>>;

struct Agent {
    name: &'static str,
    client: McpClient,
    log: Log,
}

impl Agent {
    /// One call, timed. A call that does not end is the test's failure.
    async fn call(&self, tool: &str, args: Value) -> Result<Value, Value> {
        let started = Instant::now();
        let (is_error, text) =
            tokio::time::timeout(CALL_TIMEOUT, call_text(&self.client, tool, args))
                .await
                .unwrap_or_else(|_| {
                    panic!("{}: {tool} did not end in {CALL_TIMEOUT:?}", self.name)
                });
        let took = started.elapsed();
        let out: Value = serde_json::from_str(&text)
            .unwrap_or_else(|_| panic!("{}: {tool} answered no JSON", self.name));
        let outcome = if is_error {
            out["reason"]
                .as_str()
                .or(out["error"].as_str())
                .unwrap_or("error")
                .to_string()
        } else {
            "ok".to_string()
        };
        self.log.lock().unwrap().push(Seen {
            agent: self.name,
            tool: tool.to_string(),
            took,
            outcome,
        });
        if is_error { Err(out) } else { Ok(out) }
    }

    async fn ok(&self, tool: &str, args: Value) -> Value {
        self.call(tool, args)
            .await
            .unwrap_or_else(|e| panic!("{}: {tool} failed: {e}", self.name))
    }

    /// A call that has to end in this error (a code, or the reason of a
    /// refusal).
    async fn fails_as(&self, tool: &str, args: Value, expected: &str) -> Value {
        let out = self
            .call(tool, args)
            .await
            .expect_err(&format!("{}: {tool} should fail as {expected}", self.name));
        let got = out["reason"].as_str().or(out["error"].as_str());
        assert_eq!(got, Some(expected), "{}: {tool}: {out}", self.name);
        out
    }

    /// Successful calls of this agent to one of `tools` so far: what the
    /// server counted for it today (every error here leaves the count).
    fn counted(&self, tools: &[&str]) -> usize {
        self.log
            .lock()
            .unwrap()
            .iter()
            .filter(|s| s.agent == self.name && s.outcome == "ok")
            .filter(|s| tools.contains(&s.tool.as_str()))
            .count()
    }
}

fn id_of(out: &Value) -> String {
    out["id"].as_str().expect("an id").to_string()
}

fn etag_of(out: &Value) -> String {
    out["etag"].as_str().expect("an etag").to_string()
}

async fn put(s: &TestStalwart, path: &str, body: &str) {
    let path = format!("{}{path}", s.calendar_home());
    let headers = [("Content-Type", "text/calendar")];
    let (status, text, _) = s
        .raw(Creds::Account, "PUT", &path, Some(body), &headers)
        .await;
    assert_eq!(status, 201, "PUT {path}: {text}");
}

/// A task list, an event and a task that several agents write, and mail
/// in the inbox. Returns the ids of the messages.
async fn seed(s: &TestStalwart) -> Vec<String> {
    let body = r#"<?xml version="1.0"?><C:mkcalendar xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav"><D:set><D:prop><D:displayname>Chores</D:displayname><C:supported-calendar-component-set><C:comp name="VTODO"/></C:supported-calendar-component-set></D:prop></D:set></C:mkcalendar>"#;
    let path = format!("{}chores/", s.calendar_home());
    let (status, text, _) = s
        .raw(Creds::Account, "MKCALENDAR", &path, Some(body), &[])
        .await;
    assert_eq!(status, 201, "MKCALENDAR: {text}");
    put(
        s,
        "default/shared-event.ics",
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//test//EN\r\nBEGIN:VEVENT\r\nUID:shared-event\r\n\
         DTSTAMP:20261201T000000Z\r\nDTSTART:20270601T090000Z\r\nDTEND:20270601T100000Z\r\n\
         SUMMARY:Shared event\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
    )
    .await;
    put(
        s,
        "chores/shared-task.ics",
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//test//EN\r\nBEGIN:VTODO\r\nUID:shared-task\r\n\
         DTSTAMP:20261201T000000Z\r\nSUMMARY:Shared task\r\nEND:VTODO\r\nEND:VCALENDAR\r\n",
    )
    .await;
    let mut ids = Vec::new();
    for n in 1..=3 {
        let raw = format!(
            "From: Carol <carol@example.com>\r\nTo: alice@example.com\r\n\
             Subject: Multi-agent inbox {n}\r\nDate: Mon, 02 Nov 2026 09:0{n}:00 +0000\r\n\
             Message-ID: <multi-agent-{n}@example.com>\r\nMIME-Version: 1.0\r\n\
             Content-Type: text/plain; charset=utf-8\r\n\r\nNote number {n} about the quince harvest.\r\n"
        );
        let received = format!("2026-11-02T09:0{n}:00Z");
        let imported = s
            .import_email(raw.as_bytes(), "inbox", &[], &received)
            .await;
        ids.push(imported.id);
    }
    s.wait_until_searchable("quince", &ids[2]).await;
    ids
}

struct Server {
    handle: tokio::task::JoinHandle<()>,
    url: String,
    _dir: tempfile::TempDir,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

/// stalwart-mcp with one key per agent: `(name, calendar, tasks, mail)`.
/// One address may be sent to, once a day.
async fn start(
    s: &TestStalwart,
    app_password: &str,
    keys: &[(&str, &str, &str, &str)],
) -> (Server, Vec<String>) {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("app-password"), app_password).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mut toml = format!(
        "listen = \"{addr}\"\ndefault_timezone = \"Europe/Berlin\"\n\
         limits = {{ writes_per_day = {WRITES_PER_DAY}, deletes_per_day = {DELETES_PER_DAY} }}\n\
         [mail]\nsend_allowed_recipients = [\"bob@example.com\"]\nsend_limit_per_day = 1\n\
         [stalwart]\nurl = \"{}\"\nusername = \"{}\"\n\
         password_file = \"app-password\"\nallow_insecure_http = true\n",
        s.http_base, s.user
    );
    let mut secrets = Vec::new();
    for (name, calendar, tasks, mail) in keys {
        let (key, hash) = stalwart_mcp::keys::generate();
        toml.push_str(&format!(
            "[[keys]]\nname = \"{name}\"\nsha256 = \"{hash}\"\ncalendar = \"{calendar}\"\n\
             tasks = \"{tasks}\"\nmail = \"{mail}\"\n"
        ));
        secrets.push(key);
    }
    std::fs::write(dir.path().join("config.toml"), toml).unwrap();
    let cfg = stalwart_mcp::config::Config::load(&dir.path().join("config.toml")).unwrap();
    let app = stalwart_mcp::http::router(Arc::new(cfg));
    let handle = tokio::spawn(async move {
        let _ = stalwart_mcp::http::serve(listener, app, std::future::pending()).await;
    });
    let server = Server {
        handle,
        url: format!("http://{addr}/mcp"),
        _dir: dir,
    };
    (server, secrets)
}

/// Runs the calls at the same time, each in a task of its own.
async fn together<T: Send + 'static>(
    calls: Vec<impl Future<Output = T> + Send + 'static>,
) -> Vec<T> {
    let tasks: Vec<_> = calls.into_iter().map(tokio::spawn).collect();
    let mut out = Vec::new();
    for task in tasks {
        out.push(task.await.expect("a task of the test panicked"));
    }
    out
}

/// Two agents change one item on the same etag at the same time, `ROUNDS`
/// times: each time one change lands and the other is a `conflict`.
async fn two_writers(a: Arc<Agent>, b: Arc<Agent>, tool: &'static str, id: String) {
    for round in 0..ROUNDS {
        let etag = etag_of(&a.ok("get_item", json!({"id": id})).await);
        let change = |agent: Arc<Agent>| {
            let args = json!({
                "id": id, "etag": etag,
                "summary": format!("Changed by {} in round {round}", agent.name)
            });
            async move { (agent.name, agent.call(tool, args).await) }
        };
        let results = together(vec![change(a.clone()), change(b.clone())]).await;
        let won: Vec<&str> = results
            .iter()
            .filter(|(_, r)| r.is_ok())
            .map(|(name, _)| *name)
            .collect();
        assert_eq!(won.len(), 1, "{tool} round {round}: {results:?}");
        for (name, result) in &results {
            if let Err(e) = result {
                assert_eq!(e["error"], "conflict", "{name} in round {round}: {e}");
            }
        }
        // What is stored is the winner's change, whole.
        let stored = a.ok("get_item", json!({"id": id})).await;
        assert_eq!(
            stored["summary"],
            format!("Changed by {} in round {round}", won[0])
        );
        assert_ne!(etag_of(&stored), etag);
    }
}

/// `writes` at the same time, of which the agent has `left` for today:
/// that many succeed, and every other one is refused as over the limit
/// and changes nothing. Returns the results of those that succeeded.
async fn up_to_the_limit(
    agent: &Arc<Agent>,
    left: usize,
    calls: Vec<(&'static str, Value)>,
) -> Vec<Value> {
    let fired = calls.len();
    let calls = calls
        .into_iter()
        .map(|(tool, args)| {
            let agent = agent.clone();
            async move { agent.call(tool, args).await }
        })
        .collect();
    let results = together(calls).await;
    let mut done = Vec::new();
    for result in results {
        match result {
            Ok(out) => done.push(out),
            Err(e) => assert_eq!(e["reason"], "limit_reached", "{}: {e}", agent.name),
        }
    }
    assert_eq!(
        done.len(),
        left,
        "{}: {fired} calls with {left} left for today",
        agent.name
    );
    done
}

fn percentile(sorted: &[Duration], per_cent: usize) -> Duration {
    sorted[(sorted.len() - 1) * per_cent / 100]
}

/// Prints what the calls took: all of them, and by tool.
fn print_latencies(log: &[Seen]) {
    let line = |what: &str, calls: Vec<&Seen>| {
        let mut took: Vec<Duration> = calls.iter().map(|s| s.took).collect();
        took.sort();
        println!(
            "{what:<16} {:>4} calls   median {:>6.1} ms   p95 {:>6.1} ms   max {:>6.1} ms",
            took.len(),
            percentile(&took, 50).as_secs_f64() * 1000.0,
            percentile(&took, 95).as_secs_f64() * 1000.0,
            took[took.len() - 1].as_secs_f64() * 1000.0,
        );
    };
    println!("multi-agent latencies (as the clients saw them):");
    line("all calls", log.iter().collect());
    let mut tools: Vec<&str> = log.iter().map(|s| s.tool.as_str()).collect();
    tools.sort();
    tools.dedup();
    for tool in tools {
        line(tool, log.iter().filter(|s| s.tool == tool).collect());
    }
    let mut outcomes = std::collections::BTreeMap::<&str, usize>::new();
    for seen in log {
        *outcomes.entry(seen.outcome.as_str()).or_default() += 1;
    }
    println!("outcomes: {outcomes:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn four_agents_at_once() {
    let s = TestStalwart::start().await;
    let permissions: Vec<&str> = APP_PASSWORD_PERMISSIONS
        .iter()
        .chain(MAIL_SEND_PERMISSIONS.iter().skip(1))
        .copied()
        .collect();
    let app_password = s.create_app_password(&permissions).await;
    let inbox = seed(&s).await;
    let (server, keys) = start(
        &s,
        &app_password,
        &[
            ("agent-calendar", "write", "none", "none"),
            ("agent-tasks", "none", "write", "none"),
            ("agent-mail", "none", "none", "send"),
            ("agent-all", "write", "write", "send"),
        ],
    )
    .await;
    let log: Log = Default::default();
    let mut agents = Vec::new();
    for (name, key) in ["calendar", "tasks", "mail", "all"].into_iter().zip(&keys) {
        agents.push(Arc::new(Agent {
            name,
            client: client_at(&server.url, key).await,
            log: log.clone(),
        }));
    }
    let [calendar, tasks, mail, all] = [0, 1, 2, 3].map(|i| agents[i].clone());
    let (event, task) = ("default/shared-event", "chores/shared-task");
    let range = json!({"from": "2027-06-01", "to": "2027-06-08"});

    // ---- reads at the same time, and what each level does not reach ------
    let reads = {
        let (calendar, tasks, mail, all) =
            (calendar.clone(), tasks.clone(), mail.clone(), all.clone());
        let (range, inbox) = (range.clone(), inbox.clone());
        let as_calendar = {
            let range = range.clone();
            async move {
                for _ in 0..3 {
                    let listed = calendar.ok("list_events", range.clone()).await;
                    assert_eq!(listed["events"][0]["id"], event);
                    assert_eq!(
                        calendar.ok("get_item", json!({"id": event})).await["kind"],
                        "event"
                    );
                    calendar.ok("list_collections", json!({})).await;
                }
                // The other side: no tool for it, and no item of it.
                calendar
                    .fails_as("list_tasks", json!({}), "not_permitted")
                    .await;
                calendar
                    .fails_as("get_item", json!({"id": task}), "not_found")
                    .await;
                calendar
                    .fails_as("search_emails", json!({}), "not_permitted")
                    .await;
            }
        };
        let as_tasks = async move {
            for _ in 0..3 {
                let listed = tasks.ok("list_tasks", json!({})).await;
                assert_eq!(listed["tasks"][0]["id"], task);
                assert_eq!(
                    tasks.ok("get_item", json!({"id": task})).await["kind"],
                    "task"
                );
                tasks.ok("list_collections", json!({})).await;
            }
            tasks.fails_as("list_events", range, "not_permitted").await;
            tasks
                .fails_as("get_item", json!({"id": event}), "not_found")
                .await;
            tasks
                .fails_as("create_draft", json!({"body": "x"}), "not_permitted")
                .await;
        };
        let as_mail = {
            let inbox = inbox.clone();
            async move {
                for id in &inbox {
                    let found = mail.ok("search_emails", json!({"text": "quince"})).await;
                    assert_eq!(found["total"], 3, "{found}");
                    mail.ok("get_email", json!({"id": id})).await;
                    mail.ok("list_mailboxes", json!({})).await;
                }
                mail.fails_as("list_collections", json!({}), "not_permitted")
                    .await;
                mail.fails_as("get_item", json!({"id": event}), "not_permitted")
                    .await;
            }
        };
        let as_all = async move {
            for id in &inbox {
                all.ok(
                    "list_events",
                    json!({"from": "2027-06-01", "to": "2027-06-08"}),
                )
                .await;
                all.ok("list_tasks", json!({})).await;
                all.ok("get_item", json!({"id": event})).await;
                all.ok("get_item", json!({"id": task})).await;
                all.ok("get_email", json!({"id": id})).await;
            }
            all.fails_as(
                "get_item",
                json!({"id": "default/no-such-item"}),
                "not_found",
            )
            .await;
        };
        (as_calendar, as_tasks, as_mail, as_all)
    };
    let (a, b, c, d) = reads;
    let (a, b, c, d) = tokio::join!(
        tokio::spawn(a),
        tokio::spawn(b),
        tokio::spawn(c),
        tokio::spawn(d)
    );
    for joined in [a, b, c, d] {
        joined.expect("a reading agent failed");
    }

    // ---- writes at the same time ------------------------------------------
    // Each agent makes items of its own and changes them, while two pairs
    // of agents change the shared event and the shared task.
    let own_events = |agent: Arc<Agent>, count: usize| async move {
        let mut made = Vec::new();
        for n in 0..count {
            let out = agent
                .ok(
                    "create_event",
                    json!({"summary": format!("{} event {n}", agent.name),
                        "start": format!("2027-06-0{}T1{n}:00", n + 2)}),
                )
                .await;
            assert_eq!(out["set"], json!(["summary", "start", "end", "time_zone"]));
            made.push(out);
        }
        let first = &made[0];
        let changed = agent
            .ok(
                "update_event",
                json!({"id": first["id"], "etag": first["etag"], "location": "Room 1"}),
            )
            .await;
        assert_eq!(changed["changed"], json!(["location"]));
        made[0] = changed;
        made
    };
    let own_tasks = |agent: Arc<Agent>, count: usize| async move {
        let mut made = Vec::new();
        for n in 0..count {
            let out = agent
                .ok(
                    "create_task",
                    json!({"collection_id": "chores", "summary": format!("{} task {n}", agent.name)}),
                )
                .await;
            made.push(out);
        }
        let first = &made[0];
        let done = agent
            .ok(
                "update_task",
                json!({"id": first["id"], "etag": first["etag"], "status": "completed"}),
            )
            .await;
        assert_eq!(done["status"], "completed");
        made
    };
    // Drafts, flags on the mail both mail agents see, and one deletion.
    // Returns the draft to Bob that is left for sending.
    let own_mail = |agent: Arc<Agent>, inbox: Vec<String>| async move {
        let mut drafts = Vec::new();
        for n in 0..3 {
            let out = agent
                .ok(
                    "create_draft",
                    json!({"to": [{"email": "bob@example.com"}], "subject": SUBJECT,
                        "body": format!("Hello Bob, draft {n} of {}.", agent.name)}),
                )
                .await;
            drafts.push(id_of(&out));
        }
        for id in &inbox {
            agent
                .ok("organize_email", json!({"id": id, "flagged": true}))
                .await;
        }
        for id in &inbox {
            let read = agent.ok("get_email", json!({"id": id})).await;
            assert_eq!(read["flagged"], true, "{read}");
        }
        agent
            .ok("delete_draft", json!({"id": drafts.pop().unwrap()}))
            .await;
        drafts
    };
    let (calendar_events, task_tasks, mail_drafts, all_made, _, _) = tokio::join!(
        tokio::spawn(own_events(calendar.clone(), 4)),
        tokio::spawn(own_tasks(tasks.clone(), 4)),
        tokio::spawn(own_mail(mail.clone(), inbox.clone())),
        tokio::spawn({
            let all = all.clone();
            let inbox = inbox.clone();
            async move {
                let events = own_events(all.clone(), 2).await;
                let tasks = own_tasks(all.clone(), 2).await;
                let drafts = own_mail(all.clone(), inbox).await;
                // One of its events goes again.
                let gone = &events[1];
                let out = all
                    .ok(
                        "delete_item",
                        json!({"id": gone["id"], "etag": gone["etag"]}),
                    )
                    .await;
                assert_eq!(out["deleted"], gone["id"]);
                (events, tasks, drafts)
            }
        }),
        tokio::spawn(two_writers(
            calendar.clone(),
            all.clone(),
            "update_event",
            event.into()
        )),
        tokio::spawn(two_writers(
            tasks.clone(),
            all.clone(),
            "update_task",
            task.into()
        )),
    );
    let calendar_events = calendar_events.expect("the calendar agent failed");
    let task_tasks = task_tasks.expect("the tasks agent failed");
    let mail_drafts = mail_drafts.expect("the mail agent failed");
    let (all_events, _all_tasks, all_drafts) = all_made.expect("the agent with every level failed");
    // No two items got one id.
    let mut ids: Vec<String> = calendar_events
        .iter()
        .chain(&task_tasks)
        .chain(&all_events)
        .map(id_of)
        .collect();
    let count = ids.len();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), count, "{ids:?}");

    // ---- a send: two agents at once, one message a day ---------------------
    // A client that shows no form sends on the call alone, as before.
    let send = |agent: Arc<Agent>, id: String| async move {
        (
            agent.name,
            agent.call("send_draft", json!({"id": id})).await,
        )
    };
    let sends = together(vec![
        send(mail.clone(), mail_drafts[0].clone()),
        send(all.clone(), all_drafts[0].clone()),
    ])
    .await;
    let sent: Vec<_> = sends.iter().filter(|(_, r)| r.is_ok()).collect();
    assert_eq!(sent.len(), 1, "one send a day: {sends:?}");
    for (name, result) in &sends {
        if let Err(e) = result {
            assert_eq!(e["reason"], "limit_reached", "{name}: {e}");
        }
    }
    let arrived = s
        .other_inbox(SUBJECT, 1, Duration::from_secs(60), &[])
        .await;
    assert_eq!(arrived.len(), 1, "Bob has the one message");
    // The other draft was not sent late either.
    let later = s.other_inbox(SUBJECT, 2, Duration::from_secs(3), &[]).await;
    assert_eq!(later.len(), 1, "{later:?}");

    // ---- the daily counts are exact ---------------------------------------
    // Each agent fires more writes at once than it has left for today:
    // exactly what is left goes through.
    let event_call = |n: usize| {
        (
            "create_event",
            json!({"summary": format!("Burst {n}"), "start": "2027-07-01T09:00"}),
        )
    };
    let task_call = |n: usize| {
        (
            "create_task",
            json!({"collection_id": "chores", "summary": format!("Burst {n}")}),
        )
    };
    let draft_call = |n: usize| {
        (
            "create_draft",
            json!({"to": [{"email": "bob@example.com"}], "body": format!("Burst {n}")}),
        )
    };
    let mut bursts = Vec::new();
    for agent in &agents {
        let used = agent.counted(&WRITE_TOOLS);
        assert!(used > 0 && used < WRITES_PER_DAY, "{}: {used}", agent.name);
        let left = WRITES_PER_DAY - used;
        let calls: Vec<(&'static str, Value)> = (0..left + OVER)
            .map(|n| match (agent.name, n % 3) {
                ("calendar", _) | ("all", 0) => event_call(n),
                ("tasks", _) | ("all", 1) => task_call(n),
                _ => draft_call(n),
            })
            .collect();
        let agent = agent.clone();
        bursts.push(async move { up_to_the_limit(&agent, left, calls).await });
    }
    let made = together(bursts).await;
    for agent in &agents {
        assert_eq!(
            agent.counted(&WRITE_TOOLS),
            WRITES_PER_DAY,
            "{}",
            agent.name
        );
        // And none after that, whatever the tool.
        let (tool, args) = match agent.name {
            "calendar" | "all" => event_call(99),
            "tasks" => task_call(99),
            _ => draft_call(99),
        };
        agent.fails_as(tool, args, "limit_reached").await;
    }
    // Deletions have a count of their own: the mail agent deletes its
    // drafts, and the agent with every level events, its own and those of
    // the calendar agent.
    let events: Vec<Value> = made[3].iter().chain(&made[0]).cloned().collect();
    let mut bursts = Vec::new();
    for (agent, made) in [(&mail, &made[2]), (&all, &events)] {
        let used = agent.counted(&DELETE_TOOLS);
        assert_eq!(used, 1 + usize::from(agent.name == "all"), "{}", agent.name);
        let left = DELETES_PER_DAY - used;
        let calls: Vec<(&'static str, Value)> = made
            .iter()
            .filter_map(|item| {
                let id = item["id"].as_str()?;
                match (agent.name, id.split_once('/')) {
                    ("mail", None) => Some(("delete_draft", json!({"id": id}))),
                    ("all", Some(("default", _))) => {
                        Some(("delete_item", json!({"id": id, "etag": item["etag"]})))
                    }
                    _ => None,
                }
            })
            .take(left + OVER)
            .collect();
        assert_eq!(calls.len(), left + OVER, "{}: items to delete", agent.name);
        let agent = agent.clone();
        bursts.push(async move { up_to_the_limit(&agent, left, calls).await });
    }
    together(bursts).await;
    for agent in [&mail, &all] {
        assert_eq!(
            agent.counted(&DELETE_TOOLS),
            DELETES_PER_DAY,
            "{}",
            agent.name
        );
    }
    // Reading is not counted, and still works for every agent.
    calendar.ok("list_events", range).await;
    tasks.ok("list_tasks", json!({})).await;
    mail.ok("search_emails", json!({})).await;
    all.ok("list_collections", json!({})).await;

    // ---- what the test saw -------------------------------------------------
    let log = log.lock().unwrap();
    let expected = [
        "ok",
        "conflict",
        "limit_reached",
        "not_permitted",
        "not_found",
    ];
    for seen in log.iter() {
        assert!(
            expected.contains(&seen.outcome.as_str()),
            "{}: {} ended as {}",
            seen.agent,
            seen.tool,
            seen.outcome
        );
        assert!(seen.took < CALL_TIMEOUT);
    }
    let conflicts = log.iter().filter(|s| s.outcome == "conflict").count();
    assert_eq!(conflicts, 2 * ROUNDS, "one per round and shared item");
    print_latencies(&log);
}
