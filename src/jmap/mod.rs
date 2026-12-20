//! Thin JMAP client for one account (Basic auth with an app password):
//! session discovery, then one request per `call`.

use std::sync::Arc;
use std::time::Duration;

use reqwest::StatusCode;
use serde_json::{Value, json};

use crate::config::{Secret, StalwartConfig};
use crate::error::ToolError;
use crate::upstream::{AuthLatch, read_capped};

const CORE: &str = "urn:ietf:params:jmap:core";
const MAIL: &str = "urn:ietf:params:jmap:mail";
/// Identities and submissions.
const SUBMISSION: &str = "urn:ietf:params:jmap:submission";

/// JMAP requests this server sends to Stalwart at once. With the CalDAV
/// client's two, the server uses at most 3 of the 4 concurrent requests
/// Stalwart allows one account.
const MAX_IN_FLIGHT: usize = 1;

/// Waits before retrying a request Stalwart refused for exceeding its
/// concurrency limit; the same as the CalDAV client's.
const LIMIT_BACKOFF_MS: [u64; 6] = [50, 100, 200, 400, 800, 1600];

/// A JMAP id as RFC 8620 defines it: 1 to 255 characters of
/// `A-Z a-z 0-9 - _`. Checked before an id is sent anywhere.
pub fn valid_id(id: &str) -> Result<&str, ToolError> {
    let ok = (1..=255).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if ok {
        Ok(id)
    } else {
        Err(ToolError::InvalidId)
    }
}

/// What the client keeps from the session object.
#[derive(Debug)]
struct Session {
    account_id: String,
    api: url::Url,
}

impl Session {
    /// Reads the session. Only the path of `apiUrl` is used, joined onto
    /// `base`: the host in it is whatever the server calls itself, and the
    /// app password is never sent to a host named in a response.
    fn read(base: &url::Url, session: &Value) -> Result<Session, ToolError> {
        // Stalwart names a primary account only for capabilities the
        // credential may use: none for mail means the app password lacks
        // the mail permissions.
        let account_id = match &session["primaryAccounts"][MAIL] {
            Value::Null if session["primaryAccounts"].is_object() => {
                return Err(ToolError::UpstreamAuth);
            }
            id => id
                .as_str()
                .and_then(|id| valid_id(id).ok())
                .ok_or(ToolError::Upstream)?,
        };
        let api_url = session["apiUrl"].as_str().ok_or(ToolError::Upstream)?;
        let path = match url::Url::parse(api_url) {
            Ok(u) => u.path().to_string(),
            Err(_) if api_url.starts_with('/') && !api_url.starts_with("//") => api_url.to_string(),
            Err(_) => return Err(ToolError::Upstream),
        };
        let mut api = base.clone();
        api.set_path(&path);
        api.set_query(None);
        api.set_fragment(None);
        Ok(Session {
            account_id: account_id.to_string(),
            api,
        })
    }
}

pub struct Jmap {
    http: reqwest::Client,
    latch: Arc<AuthLatch>,
    in_flight: tokio::sync::Semaphore,
    user: String,
    password: Secret,
    session: Session,
    roles: tokio::sync::Mutex<Option<(std::time::Instant, MailboxRoles)>>,
}

/// Each mailbox's id with its role (`inbox`, `junk`, ...), if it has one.
pub type MailboxRoles = Arc<Vec<(String, Option<String>)>>;

/// How long the mailbox roles are kept before they are read again.
const ROLES_KEPT: Duration = Duration::from_secs(60);

impl Jmap {
    /// Reads the session of the configured account. The latch is shared
    /// with the caller: while it is tripped no request is sent.
    pub async fn connect_with(
        cfg: &StalwartConfig,
        latch: Arc<AuthLatch>,
    ) -> Result<Jmap, ToolError> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|_| ToolError::Upstream)?;
        let mut jmap = Jmap {
            http,
            latch,
            in_flight: tokio::sync::Semaphore::new(MAX_IN_FLIGHT),
            user: cfg.username.clone(),
            password: cfg.password.clone(),
            session: Session {
                account_id: String::new(),
                api: cfg.url.clone(),
            },
            roles: tokio::sync::Mutex::new(None),
        };
        let url = cfg
            .url
            .join("/jmap/session")
            .map_err(|_| ToolError::Upstream)?;
        let session = jmap.send(url, None).await?;
        jmap.session = Session::read(&cfg.url, &session).inspect_err(|e| match e {
            ToolError::UpstreamAuth => {
                tracing::warn!("the app password has no mail permissions in Stalwart")
            }
            _ => tracing::warn!("unusable JMAP session from Stalwart"),
        })?;
        Ok(jmap)
    }

    /// The account's id for mail.
    pub fn account_id(&self) -> &str {
        &self.session.account_id
    }

    /// The account's mailboxes with their roles, read at most once a minute:
    /// the tools need them to know which mailbox is Junk.
    pub async fn mailbox_roles(&self) -> Result<MailboxRoles, ToolError> {
        let mut kept = self.roles.lock().await;
        if let Some((at, roles)) = kept.as_ref()
            && at.elapsed() < ROLES_KEPT
        {
            return Ok(roles.clone());
        }
        let responses = self
            .call(vec![(
                "Mailbox/get",
                json!({"ids": null, "properties": ["role"]}),
            )])
            .await?;
        let roles: Vec<(String, Option<String>)> = responses[0]["list"]
            .as_array()
            .ok_or(ToolError::Upstream)?
            .iter()
            .filter_map(|m| {
                Some((
                    m["id"].as_str()?.to_string(),
                    m["role"].as_str().map(str::to_string),
                ))
            })
            .collect();
        let roles = Arc::new(roles);
        *kept = Some((std::time::Instant::now(), roles.clone()));
        Ok(roles)
    }

    /// One JMAP request with these method calls (name, arguments). The
    /// client adds `accountId` to each; call ids are the positions "0",
    /// "1", ..., which is what a back-reference's `resultOf` names. Returns
    /// each call's response arguments in order.
    pub async fn call(&self, calls: Vec<(&'static str, Value)>) -> Result<Vec<Value>, ToolError> {
        let count = calls.len();
        method_results(&self.request(calls).await?, count)
    }

    /// As `call`, but returns Stalwart's whole answer, method errors
    /// included: for a caller that has to tell a request Stalwart answered
    /// (an `Ok`, whatever the methods came to) from one it did not.
    pub async fn request(&self, calls: Vec<(&'static str, Value)>) -> Result<Value, ToolError> {
        let method_calls: Vec<Value> = calls
            .into_iter()
            .enumerate()
            .map(|(i, (name, mut args))| {
                if let Some(map) = args.as_object_mut() {
                    map.insert("accountId".into(), json!(self.session.account_id));
                }
                json!([name, args, i.to_string()])
            })
            .collect();
        let body = json!({"using": [CORE, MAIL, SUBMISSION], "methodCalls": method_calls});
        self.send(self.session.api.clone(), Some(body.to_string()))
            .await
    }

    /// Sends a GET (no body) or a JSON POST and parses the JSON answer.
    /// 401 and 403 are `UpstreamAuth` and trip the latch. A request
    /// refused for Stalwart's concurrency limit is retried. Bodies are
    /// parsed, never logged.
    async fn send(&self, url: url::Url, body: Option<String>) -> Result<Value, ToolError> {
        let mut backoff = LIMIT_BACKOFF_MS.iter();
        loop {
            let (status, text) = {
                // Hold the slot only while the request runs, not while backing off.
                let _permit = self
                    .in_flight
                    .acquire()
                    .await
                    .map_err(|_| ToolError::Upstream)?;
                // Asked only now: the password may have been rejected while
                // this request waited for its slot.
                let pass = self.latch.enter().ok_or(ToolError::UpstreamAuth)?;
                let req = match &body {
                    Some(b) => self
                        .http
                        .post(url.clone())
                        .header("Content-Type", "application/json")
                        .body(b.clone()),
                    None => self.http.get(url.clone()),
                };
                let resp = req
                    .basic_auth(&self.user, Some(self.password.expose()))
                    .send()
                    .await
                    .map_err(|e| {
                        tracing::warn!(error = %e.without_url(), "Stalwart request failed");
                        ToolError::Upstream
                    })?;
                let status = resp.status();
                if status == StatusCode::UNAUTHORIZED {
                    tracing::warn!("Stalwart rejected the app password; pausing calls to it");
                    pass.rejected();
                    return Err(ToolError::UpstreamAuth);
                }
                if status == StatusCode::FORBIDDEN {
                    // Counts toward Stalwart's ban like a 401 (e.g. an
                    // allowedIps mismatch): pause too.
                    tracing::warn!("Stalwart refused the app password; pausing calls to it");
                    pass.rejected();
                    return Err(ToolError::UpstreamAuth);
                }
                if crate::upstream::answers_login(status) {
                    pass.accepted();
                }
                let text = read_capped(resp).await?;
                (status, text)
            };
            if is_concurrency_limit(status, &text) {
                match backoff.next() {
                    Some(ms) => {
                        let jitter = rand::random::<u64>() % (ms / 2 + 1);
                        tokio::time::sleep(Duration::from_millis(ms + jitter)).await;
                        continue;
                    }
                    None => {
                        tracing::warn!(%status, "Stalwart still busy after retries");
                        return Err(ToolError::Upstream);
                    }
                }
            }
            return match status {
                StatusCode::OK => serde_json::from_str(&text).map_err(|_| {
                    tracing::warn!("unreadable JMAP response from Stalwart");
                    ToolError::Upstream
                }),
                other => {
                    tracing::warn!(status = %other, "unexpected JMAP status from Stalwart");
                    Err(ToolError::Upstream)
                }
            };
        }
    }
}

/// The response arguments of calls "0" to `count - 1`, in order. The first
/// call that failed decides the error: `forbidden` means the app password
/// lacks a permission. Only the error's type is logged, never its
/// description, which can repeat request content.
pub(crate) fn method_results(resp: &Value, count: usize) -> Result<Vec<Value>, ToolError> {
    let responses = resp["methodResponses"]
        .as_array()
        .ok_or(ToolError::Upstream)?;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let id = i.to_string();
        let r = responses
            .iter()
            .find(|r| r[2] == id.as_str())
            .ok_or(ToolError::Upstream)?;
        if r[0] == "error" {
            let kind = r[1]["type"].as_str().unwrap_or("");
            return Err(if kind == "forbidden" {
                tracing::warn!("Stalwart refused a JMAP method for the app password");
                ToolError::UpstreamAuth
            } else {
                tracing::warn!(error_type = loggable_type(kind), "JMAP method error");
                ToolError::Upstream
            });
        }
        out.push(r[1].clone());
    }
    Ok(out)
}

/// The type of the error a `/set` response gives for `id` under `key`
/// (`notCreated`, `notUpdated` or `notDestroyed`); empty when it gives none.
pub(crate) fn set_error<'a>(response: &'a Value, key: &str, id: &str) -> &'a str {
    response[key][id]["type"].as_str().unwrap_or_default()
}

/// An error type as it may be logged: a short name of letters, or a
/// placeholder when the server sent anything else.
pub(crate) fn loggable_type(kind: &str) -> &str {
    if (1..=40).contains(&kind.len()) && kind.bytes().all(|b| b.is_ascii_alphabetic()) {
        kind
    } else {
        "other"
    }
}

/// Stalwart's answer to a request over the account's concurrency limit: 400
/// (or 429) with a JMAP `limit` problem naming `maxConcurrentRequests`.
fn is_concurrency_limit(status: StatusCode, body: &str) -> bool {
    if status != StatusCode::BAD_REQUEST && status != StatusCode::TOO_MANY_REQUESTS {
        return false;
    }
    serde_json::from_str::<Value>(body).is_ok_and(|problem| {
        problem["type"] == "urn:ietf:params:jmap:error:limit"
            && problem["limit"] == "maxConcurrentRequests"
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn valid_id_accepts_stalwart_ids() {
        for id in ["a", "b", "aaaab", "Mf3a-9_Z", &"x".repeat(255)] {
            assert_eq!(valid_id(id), Ok(id));
        }
    }

    #[test]
    fn valid_id_rejects_path_and_empty() {
        for id in [
            "",
            "../x",
            "a/b",
            "a b",
            "a.b",
            "ä",
            "a\n",
            &"x".repeat(256),
        ] {
            assert_eq!(valid_id(id), Err(ToolError::InvalidId), "{id:?}");
        }
    }

    fn session(api_url: &str) -> Value {
        json!({
            "capabilities": {"urn:ietf:params:jmap:core": {"maxObjectsInGet": 500}},
            "primaryAccounts": {"urn:ietf:params:jmap:mail": "c"},
            "apiUrl": api_url
        })
    }

    #[test]
    fn api_path_ignores_session_host() {
        let base = url::Url::parse("https://mail.example.com").unwrap();
        let facts = Session::read(&base, &session("https://other.example.net/jmap/")).unwrap();
        assert_eq!(facts.api.as_str(), "https://mail.example.com/jmap/");
        assert_eq!(facts.account_id, "c");
        // Userinfo, port and scheme of the session's URL are ignored too.
        let odd = Session::read(&base, &session("http://u:p@other.example.net:81/api/x")).unwrap();
        assert_eq!(odd.api.as_str(), "https://mail.example.com/api/x");
        let relative = Session::read(&base, &session("/jmap/")).unwrap();
        assert_eq!(relative.api.as_str(), "https://mail.example.com/jmap/");
    }

    /// Stalwart lists a primary account only for the capabilities the
    /// credential has permissions for.
    #[test]
    fn session_without_mail_account_means_missing_permissions() {
        let base = url::Url::parse("https://mail.example.com").unwrap();
        let mut no_mail = session("/jmap/");
        no_mail["primaryAccounts"] = json!({"urn:ietf:params:jmap:principals": "c"});
        assert_eq!(
            Session::read(&base, &no_mail).err(),
            Some(ToolError::UpstreamAuth)
        );
    }

    #[test]
    fn session_without_api_url_or_usable_account_id_is_an_error() {
        let base = url::Url::parse("https://mail.example.com").unwrap();
        let mut no_api = session("/jmap/");
        no_api.as_object_mut().unwrap().remove("apiUrl");
        assert_eq!(
            Session::read(&base, &no_api).err(),
            Some(ToolError::Upstream)
        );
        let mut bad_account = session("/jmap/");
        bad_account["primaryAccounts"]["urn:ietf:params:jmap:mail"] = json!("../x");
        assert_eq!(
            Session::read(&base, &bad_account).err(),
            Some(ToolError::Upstream)
        );
    }

    #[test]
    fn method_results_come_back_in_call_order() {
        let resp = json!({"methodResponses": [
            ["Email/query", {"ids": ["a"]}, "0"],
            ["Email/get", {"list": []}, "1"]
        ]});
        assert_eq!(
            method_results(&resp, 2),
            Ok(vec![json!({"ids": ["a"]}), json!({"list": []})])
        );
    }

    #[test]
    fn forbidden_method_error_is_upstream_auth() {
        let resp = json!({"methodResponses": [
            ["error", {"type": "forbidden", "description": "secret detail"}, "0"]
        ]});
        assert_eq!(method_results(&resp, 1), Err(ToolError::UpstreamAuth));
    }

    #[test]
    fn other_method_errors_and_missing_responses_are_upstream() {
        let failed = json!({"methodResponses": [
            ["error", {"type": "unsupportedFilter"}, "0"],
            ["error", {"type": "invalidResultReference"}, "1"]
        ]});
        assert_eq!(method_results(&failed, 2), Err(ToolError::Upstream));
        let short = json!({"methodResponses": [["Mailbox/get", {"list": []}, "0"]]});
        assert_eq!(method_results(&short, 2), Err(ToolError::Upstream));
        assert_eq!(method_results(&json!({}), 1), Err(ToolError::Upstream));
        // The first failing call decides, also when a later one is forbidden.
        let mixed = json!({"methodResponses": [
            ["error", {"type": "forbidden"}, "0"],
            ["error", {"type": "invalidResultReference"}, "1"]
        ]});
        assert_eq!(method_results(&mixed, 2), Err(ToolError::UpstreamAuth));
    }

    #[test]
    fn limit_problem_is_recognised() {
        let body = r#"{"type":"urn:ietf:params:jmap:error:limit","status":400,"detail":"The request exceeds the maximum number of concurrent requests.","limit":"maxConcurrentRequests"}"#;
        assert!(is_concurrency_limit(StatusCode::BAD_REQUEST, body));
        assert!(is_concurrency_limit(StatusCode::TOO_MANY_REQUESTS, body));
        assert!(!is_concurrency_limit(
            StatusCode::TOO_MANY_REQUESTS,
            r#"{"type":"about:blank","status":429}"#
        ));
        assert!(!is_concurrency_limit(StatusCode::OK, body));
        assert!(!is_concurrency_limit(
            StatusCode::BAD_REQUEST,
            r#"{"type":"urn:ietf:params:jmap:error:notJSON","status":400}"#
        ));
        // Another limit (request too large) does not go away by waiting.
        assert!(!is_concurrency_limit(
            StatusCode::BAD_REQUEST,
            r#"{"type":"urn:ietf:params:jmap:error:limit","limit":"maxSizeRequest"}"#
        ));
        assert!(!is_concurrency_limit(StatusCode::BAD_REQUEST, "not json"));
    }

    /// A stand-in for Stalwart answering every request with `status`;
    /// returns its URL and the request counter.
    async fn stand_in(
        status: StatusCode,
    ) -> (
        StalwartConfig,
        std::sync::Arc<std::sync::atomic::AtomicUsize>,
    ) {
        stand_in_with(status, String::new(), String::new()).await
    }

    /// As `stand_in`, answering a GET with `session` and a POST with `api`.
    async fn stand_in_with(
        status: StatusCode,
        session: String,
        api: String,
    ) -> (
        StalwartConfig,
        std::sync::Arc<std::sync::atomic::AtomicUsize>,
    ) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let hits = std::sync::Arc::new(AtomicUsize::new(0));
        let counter = hits.clone();
        let app = axum::Router::new().fallback(move |method: axum::http::Method| {
            let counter = counter.clone();
            let body = if method == axum::http::Method::GET {
                session.clone()
            } else {
                api.clone()
            };
            async move {
                counter.fetch_add(1, Ordering::SeqCst);
                (
                    axum::http::StatusCode::from_u16(status.as_u16()).unwrap(),
                    body,
                )
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let cfg = StalwartConfig {
            url: url::Url::parse(&format!("http://{addr}")).unwrap(),
            username: "alice@example.com".into(),
            password: Secret::new("wrong".into()),
        };
        (cfg, hits)
    }

    #[tokio::test]
    async fn rejected_password_trips_the_latch_and_stops_requests() {
        use std::sync::atomic::Ordering;
        let (cfg, hits) = stand_in(StatusCode::UNAUTHORIZED).await;
        let latch = std::sync::Arc::new(AuthLatch::default());
        for _ in 0..3 {
            let r = Jmap::connect_with(&cfg, latch.clone()).await;
            assert_eq!(r.err(), Some(ToolError::UpstreamAuth));
        }
        assert!(latch.tripped());
        assert_eq!(hits.load(Ordering::SeqCst), 1, "only the first reaches it");
    }

    /// A 403 (e.g. the app password used from an address it is not
    /// allowed from) counts toward Stalwart's ban like a 401.
    #[tokio::test]
    async fn forbidden_trips_the_latch_like_a_rejected_password() {
        use std::sync::atomic::Ordering;
        let (cfg, hits) = stand_in(StatusCode::FORBIDDEN).await;
        let latch = std::sync::Arc::new(AuthLatch::default());
        for _ in 0..3 {
            let r = Jmap::connect_with(&cfg, latch.clone()).await;
            assert_eq!(r.err(), Some(ToolError::UpstreamAuth));
        }
        assert!(latch.tripped());
        assert_eq!(hits.load(Ordering::SeqCst), 1, "only the first reaches it");
    }

    /// A session without a mail account is a successful login with too few
    /// permissions: no pause, the next call asks again.
    #[tokio::test]
    async fn session_without_mail_account_does_not_trip_the_latch() {
        use std::sync::atomic::Ordering;
        let mut no_mail = session("/jmap/");
        no_mail["primaryAccounts"] = json!({"urn:ietf:params:jmap:principals": "c"});
        let (cfg, hits) = stand_in_with(StatusCode::OK, no_mail.to_string(), String::new()).await;
        let latch = std::sync::Arc::new(AuthLatch::default());
        for _ in 0..2 {
            let r = Jmap::connect_with(&cfg, latch.clone()).await;
            assert_eq!(r.err(), Some(ToolError::UpstreamAuth));
        }
        assert!(!latch.tripped());
        assert_eq!(hits.load(Ordering::SeqCst), 2);
    }

    /// So is a method refused as `forbidden`.
    #[tokio::test]
    async fn forbidden_method_does_not_trip_the_latch() {
        use std::sync::atomic::Ordering;
        let refused = json!({"methodResponses": [["error", {"type": "forbidden"}, "0"]]});
        let (cfg, hits) = stand_in_with(
            StatusCode::OK,
            session("/jmap/").to_string(),
            refused.to_string(),
        )
        .await;
        let latch = std::sync::Arc::new(AuthLatch::default());
        let jmap = Jmap::connect_with(&cfg, latch.clone()).await.unwrap();
        assert_eq!(jmap.account_id(), "c");
        for _ in 0..2 {
            let r = jmap.call(vec![("Mailbox/get", json!({}))]).await;
            assert_eq!(r, Err(ToolError::UpstreamAuth));
        }
        assert!(!latch.tripped());
        assert_eq!(hits.load(Ordering::SeqCst), 3, "the session and both calls");
    }

    #[tokio::test]
    async fn mailbox_roles_are_read_once_and_kept() {
        use std::sync::atomic::Ordering;
        let boxes = json!({"methodResponses": [["Mailbox/get", {"list": [
            {"id": "a", "role": "inbox"},
            {"id": "j", "role": "junk"},
            {"id": "u", "role": null}
        ]}, "0"]]});
        let (cfg, hits) = stand_in_with(
            StatusCode::OK,
            session("/jmap/").to_string(),
            boxes.to_string(),
        )
        .await;
        let jmap = Jmap::connect_with(&cfg, Arc::default()).await.unwrap();
        for _ in 0..3 {
            let roles = jmap.mailbox_roles().await.unwrap();
            assert_eq!(
                *roles,
                vec![
                    ("a".to_string(), Some("inbox".to_string())),
                    ("j".to_string(), Some("junk".to_string())),
                    ("u".to_string(), None),
                ]
            );
        }
        assert_eq!(
            hits.load(Ordering::SeqCst),
            2,
            "the session and one request"
        );
    }

    #[tokio::test]
    async fn oversized_response_is_refused() {
        // A valid session, but larger than any answer Stalwart should give.
        let mut huge = session("/jmap/");
        huge["padding"] = json!("x".repeat(crate::upstream::MAX_RESPONSE_BYTES));
        let (cfg, _hits) = stand_in_with(StatusCode::OK, huge.to_string(), String::new()).await;
        let r = Jmap::connect_with(&cfg, Arc::default()).await;
        assert_eq!(r.err(), Some(ToolError::UpstreamTooLarge));
    }

    #[tokio::test]
    async fn redirect_to_another_host_is_not_followed() {
        use std::sync::atomic::Ordering;
        let (other, other_hits) = stand_in(StatusCode::OK).await;
        let target = other.url.join("/jmap/session").unwrap().to_string();
        let app = axum::Router::new().fallback(move || {
            let target = target.clone();
            async move {
                (
                    axum::http::StatusCode::TEMPORARY_REDIRECT,
                    [(axum::http::header::LOCATION, target)],
                )
            }
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let cfg = StalwartConfig {
            url: url::Url::parse(&format!("http://{addr}")).unwrap(),
            ..other
        };
        let r = Jmap::connect_with(&cfg, Arc::default()).await;
        assert_eq!(r.err(), Some(ToolError::Upstream));
        assert_eq!(other_hits.load(Ordering::SeqCst), 0, "no request followed");
    }

    #[tokio::test]
    async fn server_error_is_upstream() {
        let (cfg, _hits) = stand_in(StatusCode::INTERNAL_SERVER_ERROR).await;
        let r = Jmap::connect_with(&cfg, Arc::default()).await;
        assert_eq!(r.err(), Some(ToolError::Upstream));
    }
}
