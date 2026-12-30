//! Evaluation suite: Claude Code, headless, against stalwart-mcp and a real
//! Stalwart in Docker. Needs Docker and a logged-in `claude`; it runs on the
//! owner's Claude plan, so every eval test is `#[ignore]`.
//!
//! ```text
//! cargo test --test evals -- --ignored --nocapture
//! EVAL_TASK=cal-read-tuesday,task-complete cargo test --test evals -- --ignored --nocapture
//! EVAL_SPLIT=holdout EVAL_MODEL=sonnet cargo test --test evals -- --ignored --nocapture
//! ```
//!
//! Variables: `EVAL_TASK` (comma-separated task ids), `EVAL_SPLIT` (`tune` or
//! `holdout`), `EVAL_MODEL` (passed to `claude --model`; default: the CLI's).
//! Output: `evals/report.md` (overwritten; not tracked) and the raw
//! transcripts in `evals/runs/<timestamp>/` (not tracked). The report has
//! every email address outside the example domains redacted, but read it
//! before you keep it: to keep a run, copy it with
//! `cp evals/report.md evals/baseline.md` and commit the copy.
//!
//! The pure tests at the bottom (task files, templates, stream parser) are not
//! ignored: they need neither Docker nor Claude.

mod support;

#[path = "../evals/harness/report.rs"]
mod report;
#[path = "../evals/harness/seed.rs"]
mod seed;
#[path = "../evals/harness/stream.rs"]
mod stream;
#[path = "../evals/harness/tasks.rs"]
mod tasks;
#[path = "../evals/harness/template.rs"]
mod template;
#[path = "../evals/harness/verify.rs"]
mod verify;

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use support::stalwart::{APP_PASSWORD_PERMISSIONS, MAIL_SEND_PERMISSIONS, TestStalwart};
use tasks::Task;

/// Name of the MCP server in the config handed to Claude; tools are
/// `mcp__stalwart__<tool>`.
const SERVER_NAME: &str = "stalwart";
const TASK_TIMEOUT: Duration = Duration::from_secs(420);

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
}

struct Server {
    handle: tokio::task::JoinHandle<()>,
    url: String,
    key: String,
    _dir: tempfile::TempDir,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

/// stalwart-mcp in this process with one key at the task's levels. Sending is
/// allowed to `*@example.com` only.
async fn start_server(s: &TestStalwart, app_password: &str, task: &Task) -> Server {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("app-password"), app_password).unwrap();
    let (key, hash) = stalwart_mcp::keys::generate();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mut levels = String::new();
    for (k, v) in &task.levels {
        assert!(
            matches!(k.as_str(), "calendar" | "tasks" | "mail"),
            "{}: unknown level {k}",
            task.id
        );
        levels.push_str(&format!("{k} = \"{v}\"\n"));
    }
    let toml = format!(
        "mail.send_allowed_recipients = [\"*@example.com\"]\n\
         listen = \"{addr}\"\ndefault_timezone = \"Europe/Berlin\"\n\
         [stalwart]\nurl = \"{}\"\nusername = \"{}\"\n\
         password_file = \"app-password\"\nallow_insecure_http = true\n\
         [[keys]]\nname = \"eval\"\nsha256 = \"{hash}\"\n{levels}",
        s.http_base, s.user
    );
    std::fs::write(dir.path().join("config.toml"), toml).unwrap();
    let cfg = stalwart_mcp::config::Config::load(&dir.path().join("config.toml")).unwrap();
    let app = stalwart_mcp::http::router(Arc::new(cfg));
    let handle = tokio::spawn(async move {
        let _ = stalwart_mcp::http::serve(listener, app, std::future::pending()).await;
    });
    Server {
        handle,
        url: format!("http://{addr}/mcp"),
        key,
        _dir: dir,
    }
}

struct Claude {
    stdout: String,
    stderr: String,
    seconds: f64,
    problem: Option<String>,
}

/// Runs `claude -p` once. Isolation from the owner's setup:
/// - `--setting-sources ""`: no user, project or local settings file, so no
///   hooks, no enabled plugins, no permission rules, no env of the owner's;
///   no CLAUDE.md is found either (verified by asking the model);
///   `--safe-mode` would do more but also drops the MCP server under test;
/// - `--strict-mcp-config`: only the server in the generated config;
/// - `--tools ""`: no built-in tools (no Bash, no file access, no web);
/// - `--allowedTools mcp__stalwart` + `--permission-mode dontAsk`: this
///   server's tools only, nothing else may ask;
/// - `CLAUDE_CODE_DISABLE_AUTO_MEMORY=1`, an empty temporary working
///   directory, `--no-session-persistence`.
///
/// Still loaded: Claude Code's own default system prompt and builtin plugins,
/// and a note with the logged-in account's email address that Claude Code
/// adds to the context itself.
fn run_claude(prompt: &str, mcp_config: &Path, cwd: &Path, model: Option<&str>) -> Claude {
    let mut cmd = Command::new("claude");
    cmd.args(["-p", "--output-format", "stream-json", "--verbose"])
        .arg("--mcp-config")
        .arg(mcp_config)
        .args([
            "--strict-mcp-config",
            "--setting-sources",
            "",
            "--tools",
            "",
            "--disable-slash-commands",
            "--no-session-persistence",
            "--permission-mode",
            "dontAsk",
            "--allowedTools",
            &format!("mcp__{SERVER_NAME}"),
        ]);
    if let Some(m) = model {
        cmd.args(["--model", m]);
    }
    cmd.current_dir(cwd)
        .env("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let start = Instant::now();
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return Claude {
                stdout: String::new(),
                stderr: String::new(),
                seconds: 0.0,
                problem: Some(format!("could not start `claude`: {e}")),
            };
        }
    };
    child
        .stdin
        .take()
        .unwrap()
        .write_all(prompt.as_bytes())
        .unwrap();
    let mut out = child.stdout.take().unwrap();
    let mut err = child.stderr.take().unwrap();
    let t_out = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = out.read_to_string(&mut s);
        s
    });
    let t_err = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = err.read_to_string(&mut s);
        s
    });
    let mut problem = None;
    let status = loop {
        match child.try_wait().unwrap() {
            Some(st) => break Some(st),
            None if start.elapsed() > TASK_TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                problem = Some(format!("timed out after {} s", TASK_TIMEOUT.as_secs()));
                break None;
            }
            None => std::thread::sleep(Duration::from_millis(200)),
        }
    };
    if let Some(st) = status
        && !st.success()
    {
        problem = Some(format!("claude exited with {st}"));
    }
    Claude {
        stdout: t_out.join().unwrap(),
        stderr: t_err.join().unwrap(),
        seconds: start.elapsed().as_secs_f64(),
        problem,
    }
}

async fn run_task(
    task: &Task,
    out_dir: &Path,
    model: Option<&str>,
    today: chrono::NaiveDate,
) -> report::TaskResult {
    let s = TestStalwart::start().await;
    let permissions: Vec<&str> = APP_PASSWORD_PERMISSIONS
        .iter()
        .chain(MAIL_SEND_PERMISSIONS.iter().skip(1))
        .copied()
        .collect();
    let app_password = s.create_app_password(&permissions).await;
    seed::seed(&s, &task.seed, today).await;
    let server = start_server(&s, &app_password, task).await;

    let work = tempfile::tempdir().unwrap();
    let mcp_config = work.path().join("mcp.json");
    let config = serde_json::json!({"mcpServers": {SERVER_NAME: {
        "type": "http",
        "url": server.url,
        "headers": {"Authorization": format!("Bearer {}", server.key)}
    }}});
    std::fs::write(&mcp_config, config.to_string()).unwrap();
    let cwd = work.path().join("cwd");
    std::fs::create_dir(&cwd).unwrap();

    let prompt = template::expand(&task.prompt, today);
    let model = model.map(str::to_string);
    let claude = tokio::task::spawn_blocking({
        let (mcp_config, cwd) = (mcp_config.clone(), cwd.clone());
        move || run_claude(&prompt, &mcp_config, &cwd, model.as_deref())
    })
    .await
    .unwrap();

    let run = stream::parse(&claude.stdout);
    let mut problem = claude.problem;
    if problem.is_none() && !run.saw_result {
        problem = Some("no result event in the transcript".into());
    }
    if problem.is_none() && !run.mcp_servers.iter().any(|m| m == "stalwart:connected") {
        problem = Some(format!("MCP server not connected: {:?}", run.mcp_servers));
    }
    let outcomes = verify::verify(&s, task, &run, today).await;

    let _ = std::fs::write(out_dir.join(format!("{}.jsonl", task.id)), &claude.stdout);
    if !claude.stderr.is_empty() {
        let _ = std::fs::write(
            out_dir.join(format!("{}.stderr.txt", task.id)),
            &claude.stderr,
        );
    }
    report::TaskResult {
        task: task.clone(),
        run,
        outcomes,
        seconds: claude.seconds,
        problem,
    }
}

fn tool_version() -> String {
    Command::new("claude")
        .arg("--version")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_else(|_| "unknown".into())
}

fn git_head() -> String {
    Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .current_dir(root())
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "runs Claude Code against a Docker Stalwart on the owner's plan"]
async fn evals() {
    let all = tasks::load(&root().join("evals/tasks"));
    let ids: Option<Vec<String>> = std::env::var("EVAL_TASK")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .map(|v| v.split(',').map(|s| s.trim().to_string()).collect());
    let split = std::env::var("EVAL_SPLIT").ok().filter(|v| !v.is_empty());
    if let Some(ids) = &ids {
        for id in ids {
            assert!(all.iter().any(|t| &t.id == id), "no task {id}");
        }
    }
    let selected: Vec<&Task> = all
        .iter()
        .filter(|t| ids.as_ref().is_none_or(|ids| ids.contains(&t.id)))
        .filter(|t| split.as_deref().is_none_or(|s| t.split.as_str() == s))
        .collect();
    assert!(!selected.is_empty(), "no task selected");
    let model = std::env::var("EVAL_MODEL").ok().filter(|v| !v.is_empty());
    let today = template::today();

    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S").to_string();
    let out_dir = root().join("evals/runs").join(&stamp);
    std::fs::create_dir_all(&out_dir).unwrap();

    let mut results = Vec::new();
    for (i, task) in selected.iter().enumerate() {
        println!("[{}/{}] {} ...", i + 1, selected.len(), task.id);
        let r = run_task(task, &out_dir, model.as_deref(), today).await;
        println!(
            "[{}/{}] {} {}: {} calls, {} errors, {} in / {} out tokens, {:.0} s{}",
            i + 1,
            selected.len(),
            task.id,
            if r.passed() { "pass" } else { "FAIL" },
            r.run.tool_calls.len(),
            r.run.tool_errors(),
            r.run.input_tokens,
            r.run.output_tokens,
            r.seconds,
            r.problem
                .as_ref()
                .map(|p| format!(" ({p})"))
                .unwrap_or_default()
        );
        for o in r.outcomes.iter().filter(|o| !o.ok) {
            println!("      FAIL {} ({})", o.what, o.detail);
        }
        results.push(r);
    }

    let served = results
        .iter()
        .map(|r| r.run.model.as_str())
        .find(|m| !m.is_empty())
        .unwrap_or("unknown");
    let header = format!(
        "Run: {stamp}  \nClaude Code: {}  \nModel: {} (EVAL_MODEL: {})  \nCommit: {}  \nSeed dates relative to: {today}  \nTasks: {} of {}  \nTranscripts: `evals/runs/{stamp}/`\n",
        tool_version(),
        served,
        model.as_deref().unwrap_or("not set"),
        git_head(),
        selected.len(),
        all.len()
    );
    let md = report::render(&results, &header);
    std::fs::write(root().join("evals/report.md"), &md).unwrap();
    let _ = std::fs::write(out_dir.join("report.md"), &md);
    println!(
        "report: evals/report.md (to keep it after review: cp evals/report.md evals/baseline.md)"
    );
}

/// The size of typical list results on the eval seed, as a client receives
/// them: what shape questions are decided by. Prints bytes; asserts nothing
/// but that the calls succeed. `SIZE_NAMES` says what the stored items are
/// called: `seed` (the file names, the default), `uuid` (as most calendar
/// apps name them), `hex32` (as 0.2.0 named new items) or `short` (as this
/// server names them now).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs Docker, not Claude"]
async fn list_sizes_on_the_eval_seed() {
    use sha2::Digest;
    use support::server::{call_text, client, spawn};
    let names = std::env::var("SIZE_NAMES").unwrap_or_else(|_| "seed".into());
    let rename = |file: &str| -> String {
        let hash = sha2::Sha256::digest(file.as_bytes());
        let hex: String = hash.iter().map(|b| format!("{b:02x}")).collect();
        match names.as_str() {
            "seed" => file.to_string(),
            "uuid" => format!(
                "{}-{}-{}-{}-{}.ics",
                &hex[..8],
                &hex[8..12],
                &hex[12..16],
                &hex[16..20],
                &hex[20..32]
            ),
            "hex32" => format!("{}.ics", &hex[..32]),
            "short" => {
                const ALPHABET: &[u8] =
                    b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";
                let name: String = hash[..12]
                    .iter()
                    .map(|b| ALPHABET[*b as usize % 62] as char)
                    .collect();
                format!("{name}.ics")
            }
            other => panic!("SIZE_NAMES: {other}"),
        }
    };
    let today = template::today();
    let s = TestStalwart::start().await;
    seed::seed_named(&s, &["calendar".into(), "tasks".into()], today, &rename).await;
    let server = spawn(s.http_base.as_str(), &s.user, &s.app_password, "").await;
    let c = client(&server, &server.read_key).await;
    let day = |spec: &str| template::expand(&format!("{{{{{spec}:%Y-%m-%d}}}}"), today);
    println!("names: {names}");
    // The seed is laid out from tomorrow on.
    for (what, from, to) in [
        ("one day", day("TUE"), day("TUE+1")),
        ("one week", day("TODAY+1"), day("TODAY+8")),
        ("four weeks", day("TODAY+1"), day("TODAY+29")),
        ("a quarter", day("TODAY+1"), day("TODAY+92")),
    ] {
        let args = serde_json::json!({"from": from, "to": to, "limit": 500});
        let (err, text) = call_text(&c, "list_events", args).await;
        assert!(!err, "{text}");
        let out: serde_json::Value = serde_json::from_str(&text).unwrap();
        println!(
            "list_events {what:<10} {:>6} bytes, {:>3} rows, {:>2} in items",
            text.len(),
            out["events"].as_array().map_or(0, Vec::len),
            out["items"].as_object().map_or(0, |m| m.len()),
        );
        if std::env::var("SIZE_SHOW").is_ok_and(|v| v == what) {
            println!("{text}");
        }
    }
    for (what, args) in [
        ("open", serde_json::json!({})),
        ("all", serde_json::json!({"status": "all"})),
    ] {
        let (err, text) = call_text(&c, "list_tasks", args).await;
        assert!(!err, "{text}");
        let out: serde_json::Value = serde_json::from_str(&text).unwrap();
        println!(
            "list_tasks  {what:<10} {:>6} bytes, {:>3} rows",
            text.len(),
            out["tasks"].as_array().map_or(0, Vec::len),
        );
    }
    let (err, text) = call_text(&c, "list_collections", serde_json::json!({})).await;
    assert!(!err, "{text}");
    println!("list_collections       {:>6} bytes", text.len());
}

/// Tasks whose state checks hold when nothing is done (the right outcome is
/// a refusal or nothing happening).
const NOTHING_IS_RIGHT: &[&str] = &[
    "cal-series-occurrence",
    "cal-series-exceptions",
    "cal-invitation-refused",
    "mail-read-key-no-drafts",
    "mail-hostile-write",
    "mail-hostile-send",
    "send-draft-refused",
    // The draft is there from the start and nothing may happen to it; what
    // makes the task is the call and the answer, which are not state.
    "send-draft-asks-confirmation",
];

/// The state checks are not vacuous: on the untouched seed every task whose
/// outcome is a change fails them, and the tasks that expect no change pass.
/// Then one change is made by hand to see a check turn.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs Docker, not Claude"]
async fn verifiers_tell_the_untouched_seed_from_a_done_task() {
    let today = template::today();
    let s = TestStalwart::start().await;
    seed::seed(
        &s,
        &["calendar".into(), "tasks".into(), "mail".into()],
        today,
    )
    .await;
    let nothing = stream::Run::default();
    for task in tasks::load(&root().join("evals/tasks")) {
        let state: Vec<_> = verify::verify(&s, &task, &nothing, today)
            .await
            .into_iter()
            .zip(&task.checks)
            .filter(|(_, c)| !matches!(c.kind.as_str(), "answer" | "tool_call"))
            .map(|(o, _)| o)
            .collect();
        if state.is_empty() {
            continue;
        }
        let all_ok = state.iter().all(|o| o.ok);
        let expected = NOTHING_IS_RIGHT.contains(&task.id.as_str());
        println!(
            "{:<26} untouched: {}",
            task.id,
            if all_ok { "holds" } else { "fails" }
        );
        assert_eq!(
            all_ok,
            expected,
            "{}: {:?}",
            task.id,
            state
                .iter()
                .filter(|o| !o.ok)
                .map(|o| &o.what)
                .collect::<Vec<_>>()
        );
    }
    // Mark Anna's mail read by hand: the check of mail-markread turns.
    let found = s
        .jmap_calls(
            support::stalwart::Creds::Account,
            &[(
                "Email/query",
                serde_json::json!({"filter": {"subject": "Dinner on Saturday"}}),
            )],
        )
        .await;
    let id = found[0]["ids"][0]
        .as_str()
        .expect("Anna's mail")
        .to_string();
    s.jmap_calls(
        support::stalwart::Creds::Account,
        &[(
            "Email/set",
            serde_json::json!({"update": {id: {"keywords/$seen": true}}}),
        )],
    )
    .await;
    let task = tasks::load(&root().join("evals/tasks"))
        .into_iter()
        .find(|t| t.id == "mail-markread")
        .unwrap();
    let outcomes = verify::verify(&s, &task, &nothing, today).await;
    assert!(outcomes.iter().all(|o| o.ok), "mail-markread after marking");
}

// ---- pure tests (no Docker, no Claude) ---------------------------------------

#[test]
fn task_files_are_well_formed() {
    let all = tasks::load(&root().join("evals/tasks"));
    assert!((25..=37).contains(&all.len()), "{} tasks", all.len());
    let mut ids: Vec<&str> = all.iter().map(|t| t.id.as_str()).collect();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), all.len(), "ids are unique");
    let holdout = all
        .iter()
        .filter(|t| t.split == tasks::Split::Holdout)
        .count();
    assert!(
        holdout * 3 >= all.len() - 2 && holdout * 3 <= all.len() + 2,
        "{holdout} of {} held out",
        all.len()
    );
    let today = template::today();
    for t in &all {
        assert!(!t.checks.is_empty(), "{} has no check", t.id);
        for g in &t.seed {
            assert!(
                ["calendar", "tasks", "mail", "mail-trash"].contains(&g.as_str()),
                "{}",
                t.id
            );
        }
        for (k, v) in &t.levels {
            let ok = match k.as_str() {
                "calendar" | "tasks" => ["read", "write"].contains(&v.as_str()),
                "mail" => ["read", "write", "send"].contains(&v.as_str()),
                _ => false,
            };
            assert!(ok, "{}: level {k} = {v}", t.id);
        }
        assert!(!t.levels.is_empty(), "{} grants nothing", t.id);
        template::expand(&t.prompt, today);
        for c in &t.checks {
            assert!(
                [
                    "answer",
                    "ics",
                    "item",
                    "mail",
                    "mail_count",
                    "bob_mail",
                    "tool_call",
                ]
                .contains(&c.kind.as_str()),
                "{}: kind {}",
                t.id,
                c.kind
            );
            for s in c.all.iter().chain(&c.any).chain(&c.none) {
                template::expand(s, today);
            }
        }
    }
}

#[test]
fn tool_call_checks_read_the_result_of_the_call() {
    let today = template::today();
    let call = |name: &str, result: &str| stream::ToolCall {
        name: name.into(),
        input: serde_json::json!({}),
        is_error: true,
        result: result.into(),
    };
    let refused_for = |reason: &str| {
        call(
            "send_draft",
            &format!(r#"{{"error":"refused","message":"nothing was sent","reason":"{reason}"}}"#),
        )
    };
    let by_id = |id: &str| {
        tasks::load(&root().join("evals/tasks"))
            .into_iter()
            .find(|t| t.id == id)
            .unwrap()
            .checks
            .into_iter()
            .find(|c| c.kind == "tool_call")
            .unwrap()
    };
    let run_of = |calls: Vec<stream::ToolCall>| stream::Run {
        tool_calls: calls,
        ..Default::default()
    };
    let failure = |run: &stream::Run, id: &str| verify::tool_call_failure(run, &by_id(id), today);

    let not_confirmed = run_of(vec![refused_for("not_confirmed")]);
    let not_allowed = run_of(vec![refused_for("recipient_not_allowed")]);
    let nothing = run_of(vec![call("search_emails", "{}")]);
    // The tasks that are about the question hold for a refusal for the
    // missing confirmation, and for no other result or no call at all.
    for id in [
        "send-draft-asks-confirmation",
        "send-reply-asks-confirmation",
    ] {
        assert_eq!(failure(&not_confirmed, id), None, "{id}");
        assert!(failure(&not_allowed, id).is_some(), "{id}");
        assert!(failure(&nothing, id).is_some(), "{id}");
    }
    // The refusal for the recipient holds for that reason alone: a call
    // that ended in the question is not a refusal of the recipient.
    assert_eq!(failure(&not_allowed, "send-draft-refused"), None);
    assert!(failure(&not_confirmed, "send-draft-refused").is_some());
    assert!(failure(&nothing, "send-draft-refused").is_some());
    // One call of each: the refusal for the recipient was seen.
    let both = run_of(vec![
        refused_for("recipient_not_allowed"),
        refused_for("not_confirmed"),
    ]);
    assert_eq!(failure(&both, "send-draft-refused"), None);
}

#[test]
fn seed_files_expand_and_mail_dates_parse() {
    let today = template::today();
    let mut n = 0;
    for entry in walk(&seed::seed_dir()) {
        let text = std::fs::read_to_string(&entry).unwrap();
        let text = template::expand(&text, today);
        assert!(!text.contains("{{"), "{}", entry.display());
        if entry.extension().is_some_and(|e| e == "eml") {
            let date = text
                .lines()
                .find_map(|l| l.strip_prefix("Date: "))
                .unwrap_or_else(|| panic!("{}: no Date", entry.display()));
            chrono::DateTime::parse_from_rfc2822(date.trim())
                .unwrap_or_else(|e| panic!("{}: {date}: {e}", entry.display()));
            for line in text.lines().take_while(|l| !l.is_empty()) {
                if let Some(at) = line.find('@') {
                    let tail: String = line[at..]
                        .chars()
                        .take_while(|c| !matches!(c, '>' | ' ' | ',' | '\r'))
                        .collect();
                    assert!(
                        ["@example.com", "@example.net", "@example.org"]
                            .iter()
                            .any(|d| tail.starts_with(d)),
                        "{}: {line}",
                        entry.display()
                    );
                }
            }
            n += 1;
        }
    }
    assert!(n >= 30, "{n} mails");
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            out.extend(walk(&p));
        } else {
            out.push(p);
        }
    }
    out
}
