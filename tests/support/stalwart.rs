//! A throwaway Stalwart server in Docker for integration tests.
//!
//! Each `TestStalwart` is a fresh container of the pinned image (override with
//! `STALWART_IMAGE`), bootstrapped with one domain, one account and one
//! calendar-only app password. See `docs/stalwart-notes.md`.

use std::process::Command;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

pub const DEFAULT_IMAGE: &str = "stalwartlabs/stalwart:v1.3.2@sha256:387e8b7a1ff8b51356c67b7f9df2e4832d6f9015ed17237324a5d0207619028a";

/// Longest a test container may live, in case the test process dies without
/// cleaning up.
const MAX_LIFETIME_SECS: u32 = 900;

pub const DOMAIN: &str = "example.com";
pub const USER_NAME: &str = "alice";

/// Permissions of the app password the server uses: the minimum for reading
/// and writing calendar objects over CalDAV, nothing else (no scheduling, no
/// principal search, no sync).
pub const APP_PASSWORD_PERMISSIONS: &[&str] = &[
    "authenticate",
    "davCalPropFind",
    "davCalGet",
    "davCalQuery",
    "davCalPut",
    "davCalDelete",
];

/// Permissions the app password needs on top for the read-only mail tools.
pub const MAIL_READ_PERMISSIONS: &[&str] = &[
    "authenticate",
    "jmapMailboxGet",
    "jmapEmailGet",
    "jmapEmailQuery",
    "jmapThreadGet",
];

/// Permissions for the mail level `write`: reading, plus drafts and
/// organising mail.
pub const MAIL_WRITE_PERMISSIONS: &[&str] = &[
    "authenticate",
    "jmapMailboxGet",
    "jmapEmailGet",
    "jmapEmailQuery",
    "jmapThreadGet",
    "jmapEmailCreate",
    "jmapEmailUpdate",
    "jmapEmailDestroy",
    "jmapIdentityGet",
];

/// Permissions for the mail level `send`: the `write` set, plus sending.
pub const MAIL_SEND_PERMISSIONS: &[&str] = &[
    "authenticate",
    "jmapMailboxGet",
    "jmapEmailGet",
    "jmapEmailQuery",
    "jmapThreadGet",
    "jmapEmailCreate",
    "jmapEmailUpdate",
    "jmapEmailDestroy",
    "jmapIdentityGet",
    "emailSend",
    "jmapEmailSubmissionCreate",
];

/// Permissions for the contacts level `read`, and nothing else.
pub const CONTACTS_READ_PERMISSIONS: &[&str] =
    &["authenticate", "jmapContactCardGet", "jmapContactCardQuery"];

/// Permissions for the contacts level `write`: reading, creating, changing
/// and deleting contacts.
pub const CONTACTS_WRITE_PERMISSIONS: &[&str] = &[
    "authenticate",
    "jmapContactCardGet",
    "jmapContactCardQuery",
    "jmapAddressBookGet",
    "jmapContactCardCreate",
    "jmapContactCardUpdate",
    "jmapContactCardDestroy",
];

/// A message stored with `import_email`.
#[derive(Clone, Debug)]
pub struct Imported {
    pub id: String,
    pub thread_id: String,
    pub blob_id: String,
}

/// A second account, e.g. as an attendee.
pub const OTHER_USER_NAME: &str = "bob";

#[derive(Clone, Copy, Debug)]
pub enum Creds {
    Admin,
    Account,
    AppPassword,
    /// The second account (`bob@example.com`) with its password.
    Other,
}

pub struct TestStalwart {
    pub http_base: url::Url,
    pub user: String,
    pub app_password: String,
    container: String,
    admin_password: String,
    account_password: String,
    other_password: String,
    account_id: String,
}

static CONTAINERS: Mutex<Vec<String>> = Mutex::new(Vec::new());

extern "C" fn remove_containers() {
    if let Ok(ids) = CONTAINERS.lock() {
        for id in ids.iter() {
            let _ = Command::new("docker").args(["rm", "-f", "-v", id]).output();
        }
    }
}

fn random_secret() -> String {
    let bytes: [u8; 16] = rand::random();
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn docker(args: &[&str]) -> String {
    let out = Command::new("docker")
        .args(args)
        .output()
        .expect("Docker not reachable: is the docker CLI installed?");
    assert!(
        out.status.success(),
        "docker {} failed: {}",
        args.first().unwrap_or(&""),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

impl TestStalwart {
    pub async fn start() -> TestStalwart {
        let info = Command::new("docker").args(["info"]).output();
        assert!(
            matches!(&info, Ok(o) if o.status.success()),
            "Docker not reachable: start Docker (for example `colima start`) to run integration tests"
        );

        let image = std::env::var("STALWART_IMAGE").unwrap_or_else(|_| DEFAULT_IMAGE.to_string());
        let admin_password = random_secret();
        let recovery = format!("STALWART_RECOVERY_ADMIN=admin:{admin_password}");
        let entrypoint_cmd = format!(
            "exec timeout {MAX_LIFETIME_SECS} /usr/local/bin/stalwart --config /etc/stalwart/config.json"
        );
        let container = docker(&[
            "create",
            "--rm",
            "--label",
            "stalwart-mcp-test=1",
            "-p",
            "127.0.0.1::8080",
            "-e",
            &recovery,
            "--entrypoint",
            "/bin/sh",
            &image,
            "-c",
            &entrypoint_cmd,
        ]);
        {
            let mut ids = CONTAINERS.lock().unwrap();
            if ids.is_empty() {
                unsafe {
                    libc::atexit(remove_containers);
                }
            }
            ids.push(container.clone());
        }

        let dir = std::env::temp_dir().join(format!("stalwart-mcp-test-{}", random_secret()));
        std::fs::create_dir_all(&dir).unwrap();
        let config = dir.join("config.json");
        std::fs::write(
            &config,
            r#"{"@type":"RocksDb","path":"/var/lib/stalwart/"}"#,
        )
        .unwrap();
        docker(&[
            "cp",
            config.to_str().unwrap(),
            &format!("{container}:/etc/stalwart/config.json"),
        ]);
        let _ = std::fs::remove_dir_all(&dir);
        docker(&["start", &container]);

        let port = docker(&["port", &container, "8080"]);
        let port = port
            .lines()
            .next()
            .unwrap()
            .rsplit(':')
            .next()
            .unwrap()
            .to_string();
        let http_base = url::Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap();

        let mut s = TestStalwart {
            http_base,
            user: format!("{USER_NAME}@{DOMAIN}"),
            app_password: String::new(),
            container,
            admin_password,
            account_password: random_secret(),
            other_password: random_secret(),
            account_id: String::new(),
        };
        s.wait_for_admin().await;
        s.create_account().await;
        s.account_id = s.session(Creds::Account).await["primaryAccounts"]["urn:stalwart:jmap"]
            .as_str()
            .expect("account id in session")
            .to_string();
        s.app_password = s.create_app_password(APP_PASSWORD_PERMISSIONS).await;
        s.wait_for_dav().await;
        s
    }

    fn creds(&self, creds: Creds) -> (String, &str) {
        match creds {
            Creds::Admin => ("admin".to_string(), &self.admin_password),
            Creds::Account => (self.user.clone(), &self.account_password),
            Creds::Other => (format!("{OTHER_USER_NAME}@{DOMAIN}"), &self.other_password),
            Creds::AppPassword => (self.user.clone(), &self.app_password),
        }
    }

    /// The account's CalDAV calendar home, e.g. `/dav/cal/alice%40example.com/`.
    pub fn calendar_home(&self) -> String {
        format!("/dav/cal/{USER_NAME}%40{DOMAIN}/")
    }

    /// The second account's calendar home.
    pub fn other_calendar_home(&self) -> String {
        format!("/dav/cal/{OTHER_USER_NAME}%40{DOMAIN}/")
    }

    /// JMAP account id of the test account.
    pub fn account_id(&self) -> &str {
        &self.account_id
    }

    /// One JMAP request with the password of the account (`Creds::Account`)
    /// or of the second one (`Creds::Other`); `accountId` is added to each
    /// call. Returns each call's response arguments (of a call with
    /// implicit responses, the first).
    pub async fn jmap_calls(&self, creds: Creds, calls: &[(&str, Value)]) -> Vec<Value> {
        let session = self.session(creds).await;
        let account = session["primaryAccounts"]["urn:ietf:params:jmap:mail"]
            .as_str()
            .expect("mail account in the session")
            .to_string();
        let method_calls: Vec<Value> = calls
            .iter()
            .enumerate()
            .map(|(i, (name, args))| {
                let mut args = args.clone();
                args["accountId"] = json!(account);
                json!([name, args, i.to_string()])
            })
            .collect();
        let (status, resp) = self
            .jmap(
                creds,
                json!({
                    "using": [
                        "urn:ietf:params:jmap:core",
                        "urn:ietf:params:jmap:mail",
                        "urn:ietf:params:jmap:submission"
                    ],
                    "methodCalls": method_calls
                }),
            )
            .await;
        assert_eq!(status, 200, "JMAP request as {creds:?}");
        (0..calls.len())
            .map(|i| {
                let id = i.to_string();
                let r = resp["methodResponses"]
                    .as_array()
                    .and_then(|rs| rs.iter().find(|r| r[2] == id.as_str()))
                    .unwrap_or_else(|| panic!("no response to call {i}"));
                assert_ne!(r[0], "error", "{}", redact(r));
                r[1].clone()
            })
            .collect()
    }

    /// As `jmap_calls`, for the second account (`bob@example.com`).
    pub async fn other_jmap(&self, calls: &[(&str, Value)]) -> Vec<Value> {
        self.jmap_calls(Creds::Other, calls).await
    }

    /// The account's message `id` with these properties, read with the
    /// account password; `Null` when there is none.
    pub async fn email(&self, id: &str, properties: &[&str]) -> Value {
        let out = self
            .jmap_calls(
                Creds::Account,
                &[("Email/get", json!({"ids": [id], "properties": properties}))],
            )
            .await;
        out[0]["list"][0].clone()
    }

    /// The second account's messages whose subject is exactly `subject`,
    /// with the properties asked for, waiting up to `wait` for `count` of
    /// them (mail is delivered through Stalwart's queue).
    pub async fn other_inbox(
        &self,
        subject: &str,
        count: usize,
        wait: Duration,
        properties: &[&str],
    ) -> Vec<Value> {
        let deadline = Instant::now() + wait;
        let properties = [["subject"].as_slice(), properties].concat();
        loop {
            let out = self
                .other_jmap(&[
                    ("Email/query", json!({})),
                    (
                        "Email/get",
                        json!({
                            "#ids": {"resultOf": "0", "name": "Email/query", "path": "/ids"},
                            "properties": properties
                        }),
                    ),
                ])
                .await;
            let found: Vec<Value> = out[1]["list"]
                .as_array()
                .map(|l| {
                    l.iter()
                        .filter(|e| e["subject"] == subject)
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();
            if found.len() >= count || Instant::now() >= deadline {
                return found;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// One HTTP request to Stalwart with the given credentials. Returns status,
    /// body and the ETag header.
    pub async fn raw(
        &self,
        creds: Creds,
        method: &str,
        path: &str,
        body: Option<&str>,
        headers: &[(&str, &str)],
    ) -> (u16, String, Option<String>) {
        let (user, password) = self.creds(creds);
        self.raw_as(
            &user,
            password,
            method,
            path,
            body.map(str::as_bytes),
            headers,
        )
        .await
    }

    /// One HTTP request as the account with another password (e.g. a second
    /// app password created by a test).
    pub async fn raw_with_password(
        &self,
        password: &str,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
        headers: &[(&str, &str)],
    ) -> (u16, String, Option<String>) {
        let user = self.user.clone();
        self.raw_as(&user, password, method, path, body, headers)
            .await
    }

    async fn raw_as(
        &self,
        user: &str,
        password: &str,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
        headers: &[(&str, &str)],
    ) -> (u16, String, Option<String>) {
        let url = self.http_base.join(path).unwrap();
        // Parallel tests share one account; Stalwart allows 4 concurrent
        // requests per account and refuses more with a 400 naming the limit.
        for attempt in 0..20u64 {
            let mut req = reqwest::Client::new()
                .request(
                    reqwest::Method::from_bytes(method.as_bytes()).unwrap(),
                    url.clone(),
                )
                .basic_auth(user, Some(password));
            for (k, v) in headers {
                req = req.header(*k, *v);
            }
            if let Some(b) = body {
                req = req.body(b.to_vec());
            }
            let resp = req.send().await.expect("request to Stalwart");
            let status = resp.status().as_u16();
            let etag = resp
                .headers()
                .get("etag")
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            let text = resp.text().await.unwrap_or_default();
            if status == 400 && text.contains("maxConcurrentRequests") {
                tokio::time::sleep(Duration::from_millis(50 * (attempt + 1))).await;
                continue;
            }
            return (status, text, etag);
        }
        panic!("Stalwart concurrency limit still reached after retries");
    }

    /// One JMAP request (`/jmap/`) with the given credentials.
    pub async fn jmap(&self, creds: Creds, body: Value) -> (u16, Value) {
        let (user, password) = self.creds(creds);
        let password = password.to_string();
        self.jmap_as(&user, &password, body).await
    }

    /// JMAP request as the account with another password (e.g. a second app
    /// password created by a test).
    pub async fn jmap_with_password(&self, password: &str, body: Value) -> (u16, Value) {
        let user = self.user.clone();
        self.jmap_as(&user, password, body).await
    }

    async fn jmap_as(&self, user: &str, password: &str, body: Value) -> (u16, Value) {
        let (status, text, _) = self
            .raw_as(
                user,
                password,
                "POST",
                "/jmap/",
                Some(body.to_string().as_bytes()),
                &[("Content-Type", "application/json")],
            )
            .await;
        (status, serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    /// Id of the account's mailbox with this role (`inbox`, `drafts`, ...).
    pub async fn mailbox_id(&self, role: &str) -> String {
        let (status, resp) = self
            .jmap(
                Creds::Account,
                json!({
                    "using": ["urn:ietf:params:jmap:core", "urn:ietf:params:jmap:mail"],
                    "methodCalls": [["Mailbox/get", {
                        "accountId": self.account_id,
                        "properties": ["role"]
                    }, "0"]]
                }),
            )
            .await;
        assert_eq!(status, 200, "Mailbox/get");
        resp["methodResponses"][0][1]["list"]
            .as_array()
            .and_then(|l| l.iter().find(|m| m["role"] == role))
            .and_then(|m| m["id"].as_str())
            .unwrap_or_else(|| panic!("no mailbox with role {role}: {}", redact(&resp)))
            .to_string()
    }

    /// Stores a raw message (RFC 5322) in the mailbox with `mailbox_role`,
    /// with the account password: upload, then `Email/import`. `received_at`
    /// is RFC 3339 in UTC.
    pub async fn import_email(
        &self,
        raw: &[u8],
        mailbox_role: &str,
        keywords: &[&str],
        received_at: &str,
    ) -> Imported {
        let mailbox = self.mailbox_id(mailbox_role).await;
        let password = self.account_password.clone();
        let (status, text, _) = self
            .raw_with_password(
                &password,
                "POST",
                &format!("/jmap/upload/{}/", self.account_id),
                Some(raw),
                &[("Content-Type", "message/rfc822")],
            )
            .await;
        assert_eq!(status, 200, "blob upload");
        let upload: Value = serde_json::from_str(&text).expect("upload response");
        let blob = upload["blobId"].as_str().expect("blobId of the upload");
        let keywords: serde_json::Map<String, Value> = keywords
            .iter()
            .map(|k| (k.to_string(), Value::Bool(true)))
            .collect();
        let (status, resp) = self
            .jmap(
                Creds::Account,
                json!({
                    "using": ["urn:ietf:params:jmap:core", "urn:ietf:params:jmap:mail"],
                    "methodCalls": [["Email/import", {
                        "accountId": self.account_id,
                        "emails": {"m": {
                            "blobId": blob,
                            "mailboxIds": {mailbox: true},
                            "keywords": keywords,
                            "receivedAt": received_at
                        }}
                    }, "0"]]
                }),
            )
            .await;
        assert_eq!(status, 200, "Email/import");
        let created = &resp["methodResponses"][0][1]["created"]["m"];
        let field = |name: &str| {
            created[name]
                .as_str()
                .unwrap_or_else(|| panic!("message not imported: {}", redact(&resp)))
                .to_string()
        };
        Imported {
            id: field("id"),
            thread_id: field("threadId"),
            blob_id: field("blobId"),
        }
    }

    /// Waits until a search for `text` finds the message `id`. Stalwart
    /// indexes an imported message for search in the background, so a
    /// filter on text, sender, recipient or subject can miss it at first.
    pub async fn wait_until_searchable(&self, text: &str, id: &str) {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let (status, resp) = self
                .jmap(
                    Creds::Account,
                    json!({
                        "using": ["urn:ietf:params:jmap:core", "urn:ietf:params:jmap:mail"],
                        "methodCalls": [["Email/query", {
                            "accountId": self.account_id,
                            "filter": {"text": text}
                        }, "0"]]
                    }),
                )
                .await;
            assert_eq!(status, 200, "Email/query");
            let found = resp["methodResponses"][0][1]["ids"]
                .as_array()
                .is_some_and(|ids| ids.iter().any(|i| i == id));
            if found {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "message not searchable within 30 s"
            );
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    pub async fn session(&self, creds: Creds) -> Value {
        let (status, text, _) = self.raw(creds, "GET", "/jmap/session", None, &[]).await;
        assert_eq!(status, 200, "JMAP session for {creds:?}");
        serde_json::from_str(&text).unwrap()
    }

    /// Creates an app password for the account with `Replace` permissions and
    /// an expiry one day ahead; returns its secret.
    pub async fn create_app_password(&self, permissions: &[&str]) -> String {
        let perms: serde_json::Map<String, Value> = permissions
            .iter()
            .map(|p| (p.to_string(), Value::Bool(true)))
            .collect();
        self.create_app_password_with(json!({"@type": "Replace", "permissions": perms}))
            .await
    }

    /// Creates an app password with the given `permissions` object.
    pub async fn create_app_password_with(&self, permissions: Value) -> String {
        let expires = rfc3339_in_one_day();
        let (status, resp) = self
            .jmap(
                Creds::Account,
                json!({
                    "using": ["urn:ietf:params:jmap:core", "urn:stalwart:jmap"],
                    "methodCalls": [["x:AppPassword/set", {
                        "create": {"p": {
                            "description": "stalwart-mcp test",
                            "expiresAt": expires,
                            "permissions": permissions
                        }}
                    }, "0"]]
                }),
            )
            .await;
        assert_eq!(status, 200);
        resp["methodResponses"][0][1]["created"]["p"]["secret"]
            .as_str()
            .unwrap_or_else(|| panic!("app password not created: {}", redact(&resp)))
            .to_string()
    }

    async fn wait_for_admin(&self) {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let ok = reqwest::Client::new()
                .get(self.http_base.join("/jmap/session").unwrap())
                .basic_auth("admin", Some(&self.admin_password))
                .send()
                .await
                .map(|r| r.status().is_success())
                .unwrap_or(false);
            if ok {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "Stalwart did not come up within 60 s"
            );
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    async fn create_account(&self) {
        let (status, resp) = self
            .jmap(
                Creds::Admin,
                json!({
                    "using": ["urn:ietf:params:jmap:core", "urn:stalwart:jmap"],
                    "methodCalls": [
                        ["x:Domain/set", {"create": {"d": {"name": DOMAIN}}}, "0"],
                        ["x:Account/set", {"create": {"a": {
                            "@type": "User",
                            "name": USER_NAME,
                            "domainId": "#d",
                            "roles": {"@type": "User"},
                            "credentials": {"0": {"@type": "Password", "secret": self.account_password}}
                        }, "b": {
                            "@type": "User",
                            "name": OTHER_USER_NAME,
                            "domainId": "#d",
                            "roles": {"@type": "User"},
                            "credentials": {"0": {"@type": "Password", "secret": self.other_password}}
                        }}}, "1"]
                    ]
                }),
            )
            .await;
        assert_eq!(status, 200);
        for i in 0..2 {
            assert!(
                resp["methodResponses"][i][1]["created"].is_object(),
                "bootstrap step {i} failed: {}",
                redact(&resp)
            );
        }
    }

    async fn wait_for_dav(&self) {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let (status, _, _) = self
                .raw(
                    Creds::AppPassword,
                    "PROPFIND",
                    &self.calendar_home(),
                    None,
                    &[("Depth", "0")],
                )
                .await;
            if status == 207 {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "CalDAV not ready within 30 s (last status {status})"
            );
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }
}

impl Drop for TestStalwart {
    fn drop(&mut self) {
        let _ = Command::new("docker")
            .args(["rm", "-f", "-v", &self.container])
            .output();
        if let Ok(mut ids) = CONTAINERS.lock() {
            ids.retain(|id| id != &self.container);
        }
    }
}

/// Removes every `"secret"` value from a JSON value before it is printed.
pub fn redact(v: &Value) -> String {
    let mut v = v.clone();
    fn walk(v: &mut Value) {
        match v {
            Value::Object(m) => {
                for (k, val) in m.iter_mut() {
                    if k == "secret" {
                        *val = Value::String("<redacted>".into());
                    } else {
                        walk(val);
                    }
                }
            }
            Value::Array(a) => a.iter_mut().for_each(walk),
            _ => {}
        }
    }
    walk(&mut v);
    v.to_string()
}

fn rfc3339_in_one_day() -> String {
    (chrono::Utc::now() + chrono::TimeDelta::hours(24))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

static SHARED: tokio::sync::OnceCell<TestStalwart> = tokio::sync::OnceCell::const_new();

/// One container shared by all tests of a test binary.
pub async fn shared() -> &'static TestStalwart {
    SHARED.get_or_init(TestStalwart::start).await
}
