//! Runs stalwart-mcp in-process on a random port for tests.

use std::io::Write;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, OnceLock};

use rmcp::ServiceExt;
use rmcp::model::{CallToolRequestParams, CallToolResult};
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use serde_json::{Value, json};

pub struct TestServer {
    pub addr: SocketAddr,
    /// A key with access to every tool.
    pub key: String,
    /// A key limited to the read tools.
    pub read_key: String,
    /// A key limited to the read tools that may also read mail.
    pub mail_key: String,
    /// A key limited to the read tools with the mail level `write`.
    pub mail_write_key: String,
    /// A key limited to the read tools with the mail level `send`.
    pub mail_send_key: String,
    /// A key for events alone: calendar `write`, no tasks, no mail.
    pub calendar_key: String,
    /// A key for tasks alone: tasks `write`, no calendar, no mail.
    pub tasks_key: String,
    /// A key for mail alone: mail `read`, no calendar, no tasks.
    pub mail_only_key: String,
    /// A key that writes events and only reads tasks.
    pub planner_key: String,
    /// A key for contacts alone: contacts `write`.
    pub contacts_key: String,
    /// A key that reads contacts and nothing else.
    pub contacts_read_key: String,
    _dir: tempfile::TempDir,
}

impl TestServer {
    pub fn url(&self) -> String {
        format!("http://{}/mcp", self.addr)
    }
}

/// A key's lines for the same level on the calendar and on tasks.
const BOTH_WRITE: &str = "calendar = \"write\"\ntasks = \"write\"\n";
const BOTH_READ: &str = "calendar = \"read\"\ntasks = \"read\"\n";

/// Starts the server against `stalwart_url` with the given account and app
/// password. `extra_toml` is prepended to the generated configuration.
pub async fn spawn(
    stalwart_url: &str,
    user: &str,
    app_password: &str,
    extra_toml: &str,
) -> TestServer {
    spawn_ahead(
        stalwart_url,
        user,
        app_password,
        extra_toml,
        Default::default(),
    )
    .await
}

/// As `spawn`, with a clock that is `ahead` seconds ahead of the time: a
/// test moves it to let time pass for the server.
pub async fn spawn_ahead(
    stalwart_url: &str,
    user: &str,
    app_password: &str,
    extra_toml: &str,
    ahead: Arc<std::sync::atomic::AtomicI64>,
) -> TestServer {
    spawn_with(stalwart_url, user, app_password, extra_toml, ahead, |ctx| {
        ctx
    })
    .await
}

/// As `spawn_ahead`, with `tweak` applied to the server's state before it
/// serves (e.g. `Ctx::with_names`).
pub async fn spawn_with(
    stalwart_url: &str,
    user: &str,
    app_password: &str,
    extra_toml: &str,
    ahead: Arc<std::sync::atomic::AtomicI64>,
    tweak: impl FnOnce(stalwart_mcp::tools::Ctx) -> stalwart_mcp::tools::Ctx,
) -> TestServer {
    capture_logs();
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("app-password"), app_password).unwrap();
    let (key, hash) = stalwart_mcp::keys::generate();
    let (read_key, read_hash) = stalwart_mcp::keys::generate();
    let (mail_key, mail_hash) = stalwart_mcp::keys::generate();
    let (mail_write_key, write_hash) = stalwart_mcp::keys::generate();
    let (mail_send_key, send_hash) = stalwart_mcp::keys::generate();
    let (calendar_key, calendar_hash) = stalwart_mcp::keys::generate();
    let (tasks_key, tasks_hash) = stalwart_mcp::keys::generate();
    let (mail_only_key, mail_only_hash) = stalwart_mcp::keys::generate();
    let (planner_key, planner_hash) = stalwart_mcp::keys::generate();
    let (contacts_key, contacts_hash) = stalwart_mcp::keys::generate();
    let (contacts_read_key, contacts_read_hash) = stalwart_mcp::keys::generate();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let toml = format!(
        "{extra_toml}\nlisten = \"{addr}\"\ndefault_timezone = \"Europe/Berlin\"\n\
         [stalwart]\nurl = \"{stalwart_url}\"\nusername = \"{user}\"\n\
         password_file = \"app-password\"\nallow_insecure_http = true\n\
         [[keys]]\nname = \"test-client\"\nsha256 = \"{hash}\"\n{BOTH_WRITE}\
         [[keys]]\nname = \"test-reader\"\nsha256 = \"{read_hash}\"\n{BOTH_READ}\
         [[keys]]\nname = \"test-mail-reader\"\nsha256 = \"{mail_hash}\"\n{BOTH_READ}\
         mail = \"read\"\n\
         [[keys]]\nname = \"test-mail-writer\"\nsha256 = \"{write_hash}\"\n{BOTH_READ}\
         mail = \"write\"\n\
         [[keys]]\nname = \"test-mail-sender\"\nsha256 = \"{send_hash}\"\n{BOTH_READ}\
         mail = \"send\"\n\
         [[keys]]\nname = \"test-calendar\"\nsha256 = \"{calendar_hash}\"\n\
         calendar = \"write\"\n\
         [[keys]]\nname = \"test-tasks\"\nsha256 = \"{tasks_hash}\"\ntasks = \"write\"\n\
         [[keys]]\nname = \"test-mail-only\"\nsha256 = \"{mail_only_hash}\"\n\
         mail = \"read\"\n\
         [[keys]]\nname = \"test-planner\"\nsha256 = \"{planner_hash}\"\n\
         calendar = \"write\"\ntasks = \"read\"\n\
         [[keys]]\nname = \"test-contacts\"\nsha256 = \"{contacts_hash}\"\n\
         contacts = \"write\"\n\
         [[keys]]\nname = \"test-contacts-reader\"\nsha256 = \"{contacts_read_hash}\"\n\
         contacts = \"read\"\n"
    );
    std::fs::write(dir.path().join("config.toml"), toml).unwrap();
    let cfg = stalwart_mcp::config::Config::load(&dir.path().join("config.toml")).unwrap();
    let clock = move || {
        let ahead = ahead.load(std::sync::atomic::Ordering::SeqCst);
        chrono::Utc::now() + chrono::Duration::seconds(ahead)
    };
    let ctx = tweak(stalwart_mcp::tools::Ctx::with_clock(Arc::new(cfg), clock));
    let app = stalwart_mcp::http::router_with(ctx);
    tokio::spawn(async move {
        stalwart_mcp::http::serve(listener, app, std::future::pending())
            .await
            .unwrap()
    });
    TestServer {
        addr,
        key,
        read_key,
        mail_key,
        mail_write_key,
        mail_send_key,
        calendar_key,
        tasks_key,
        mail_only_key,
        planner_key,
        contacts_key,
        contacts_read_key,
        _dir: dir,
    }
}

pub type McpClient = rmcp::service::RunningService<rmcp::RoleClient, ()>;

pub async fn client(server: &TestServer, key: &str) -> McpClient {
    client_at(&server.url(), key).await
}

/// A client of the server at `url` (its `/mcp` endpoint) with `key`.
pub async fn client_at(url: &str, key: &str) -> McpClient {
    let cfg =
        StreamableHttpClientTransportConfig::with_uri(url.to_string()).auth_header(key.to_string());
    ().serve(StreamableHttpClientTransport::from_config(cfg))
        .await
        .unwrap()
}

/// A client on the 2026-07-28 protocol: `server/discover` and per-request
/// metadata instead of `initialize` (what claude.ai uses when offered).
pub async fn client_2026(server: &TestServer, key: &str) -> McpClient {
    use rmcp::model::ProtocolVersion;
    use rmcp::service::{ClientLifecycleMode, ClientServiceExt};
    let cfg =
        StreamableHttpClientTransportConfig::with_uri(server.url()).auth_header(key.to_string());
    ().serve_with_lifecycle(
        StreamableHttpClientTransport::from_config(cfg),
        ClientLifecycleMode::Discover {
            preferred_versions: vec![ProtocolVersion::V_2026_07_28],
        },
    )
    .await
    .unwrap()
}

/// The `_meta` a request of 2026-07-28 carries, with these client
/// capabilities.
pub fn meta_2026(capabilities: Value) -> Value {
    serde_json::json!({
        "io.modelcontextprotocol/protocolVersion": "2026-07-28",
        "io.modelcontextprotocol/clientInfo": {"name": "test", "version": "0"},
        "io.modelcontextprotocol/clientCapabilities": capabilities
    })
}

/// Posts one JSON-RPC message as it goes over the wire; returns the HTTP
/// status and the answer (null when it is no JSON). With `version`, the
/// request carries the headers of that specification version: 2026-07-28
/// names the method, and the tool of a call, in headers too.
pub async fn rpc(
    server: &TestServer,
    key: Option<&str>,
    version: Option<&str>,
    body: Value,
) -> (u16, Value) {
    let mut req = reqwest::Client::new()
        .post(server.url())
        .header("Content-Type", "application/json")
        .header("Accept", "application/json, text/event-stream");
    if let Some(key) = key {
        req = req.header("Authorization", format!("Bearer {key}"));
    }
    if let Some(version) = version {
        req = req.header("MCP-Protocol-Version", version);
        if version >= "2026-07-28" {
            req = req.header("Mcp-Method", body["method"].as_str().unwrap_or_default());
            if let Some(name) = body["params"]["name"].as_str() {
                req = req.header("Mcp-Name", name);
            }
        }
    }
    let response = req.body(body.to_string()).send().await.unwrap();
    let status = response.status().as_u16();
    let text = response.text().await.unwrap();
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

pub async fn tool_names(c: &McpClient) -> Vec<String> {
    let mut names: Vec<String> = c
        .list_all_tools()
        .await
        .unwrap()
        .into_iter()
        .map(|t| t.name.to_string())
        .collect();
    names.sort();
    names
}

/// Calls a tool; returns (is_error, JSON of the first text block).
pub async fn call(c: &McpClient, name: &str, args: Value) -> (bool, Value) {
    let (is_error, text) = call_text(c, name, args).await;
    (is_error, serde_json::from_str(&text).unwrap())
}

/// Calls a tool; returns (is_error, the first text block as the client
/// receives it).
/// The result of a call that has to succeed.
pub async fn ok(c: &McpClient, tool: &str, args: Value) -> Value {
    let (err, out) = call(c, tool, args).await;
    assert!(!err, "{tool}: {out}");
    out
}

/// The error of a call that has to fail.
pub async fn fails(c: &McpClient, tool: &str, args: Value) -> Value {
    let (err, out) = call(c, tool, args).await;
    assert!(err, "{tool} should fail: {out}");
    out
}

pub async fn call_text(c: &McpClient, name: &str, args: Value) -> (bool, String) {
    let params = CallToolRequestParams::new(name.to_string())
        .with_arguments(args.as_object().cloned().unwrap_or_default());
    let r: CallToolResult = c.call_tool(params).await.unwrap();
    let text = r.content[0].as_text().expect("text content").text.clone();
    (r.is_error == Some(true), text)
}

/// Calls a tool that does not exist, which is an error of the protocol.
pub async fn call_unknown(c: &McpClient, name: &str, args: Value) {
    let params = CallToolRequestParams::new(name.to_string())
        .with_arguments(args.as_object().cloned().unwrap_or_default());
    match c.call_tool(params).await {
        Err(rmcp::ServiceError::McpError(e)) => assert_eq!(e.code.0, -32602, "{e:?}"),
        other => panic!("{name:?} is no tool: {other:?}"),
    }
}

static LOGS: OnceLock<Arc<Mutex<Vec<u8>>>> = OnceLock::new();

#[derive(Clone)]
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

fn capture_logs() {
    LOGS.get_or_init(|| {
        let buf = Arc::new(Mutex::new(Vec::new()));
        let sink = Sink(buf.clone());
        let _ = tracing_subscriber::fmt()
            .with_env_filter("debug")
            .with_ansi(false)
            .with_writer(move || sink.clone())
            .try_init();
        buf
    });
}

/// Everything logged by the server in this test binary so far.
pub fn captured_logs() -> String {
    LOGS.get()
        .map(|b| String::from_utf8_lossy(&b.lock().unwrap()).into_owned())
        .unwrap_or_default()
}

/// The paths of the fields of `v` that are unset all the same: null, an
/// empty string, an empty array or an empty object. A result has none
/// (absent means unset), but for its own list at the top, which may be
/// empty.
pub fn unset_fields(v: &Value) -> Vec<String> {
    fn walk(v: &Value, path: &str, top: bool, out: &mut Vec<String>) {
        match v {
            Value::Object(fields) => {
                for (name, child) in fields {
                    let path = format!("{path}/{name}");
                    let unset = match child {
                        Value::Null => true,
                        Value::String(s) => s.is_empty(),
                        Value::Array(a) => a.is_empty() && !top,
                        Value::Object(o) => o.is_empty(),
                        _ => false,
                    };
                    if unset {
                        out.push(path.clone());
                    }
                    walk(child, &path, false, out);
                }
            }
            Value::Array(items) => {
                for (i, child) in items.iter().enumerate() {
                    walk(child, &format!("{path}/{i}"), false, out);
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(v, "", true, &mut out);
    out
}

/// A stand-in for Stalwart's JMAP, for what the real one does not do on
/// demand: `answer` gives the response to each method call. Returns its URL.
pub async fn jmap_stand_in(
    answer: impl Fn(&str, &Value) -> Value + Send + Sync + 'static,
) -> String {
    let answer = std::sync::Arc::new(answer);
    let app = axum::Router::new().fallback(move |body: String| {
        let answer = answer.clone();
        async move {
            let Ok(request) = serde_json::from_str::<Value>(&body) else {
                let session = json!({
                    "primaryAccounts": {"urn:ietf:params:jmap:mail": "acct"}, "apiUrl": "/jmap/"
                });
                return session.to_string();
            };
            let calls = request["methodCalls"].as_array().unwrap().iter();
            let responses: Vec<Value> = calls
                .map(|call| {
                    json!([
                        call[0],
                        answer(call[0].as_str().unwrap(), &call[1]),
                        call[2]
                    ])
                })
                .collect();
            json!({"methodResponses": responses}).to_string()
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}
