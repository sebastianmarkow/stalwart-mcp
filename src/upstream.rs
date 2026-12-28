//! What the DAV and JMAP clients share: how a request is sent to
//! Stalwart with the app password, and when none is.

use std::cell::Cell;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use reqwest::StatusCode;
use tokio_util::sync::CancellationToken;

use crate::config::{Secret, StalwartConfig};
use crate::error::ToolError;

/// How long the server stops calling Stalwart after it rejected the app
/// password: repeated failures make Stalwart ban the server's address (at
/// 100 a day). With one probe per pause this is 48 failed logins a day.
pub const AUTH_FAILURE_PAUSE: Duration = Duration::from_secs(30 * 60);

/// Remembers a rejected app password, shared by the DAV and JMAP
/// clients. While the pause lasts no request is sent. After it, exactly one
/// request, the probe, is let through; the others are still refused until
/// the probe has been accepted. A probe that is rejected starts the pause
/// again, so a wrong password costs one failed login per pause, however
/// many calls arrive.
pub struct AuthLatch {
    pause: Duration,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    /// When the password was last rejected; none when it is believed good.
    rejected_at: Option<Instant>,
    /// A probe is on its way.
    probing: bool,
}

impl Default for AuthLatch {
    fn default() -> AuthLatch {
        AuthLatch::with_pause(AUTH_FAILURE_PAUSE)
    }
}

impl AuthLatch {
    /// A latch that pauses for `pause` after a rejection.
    pub fn with_pause(pause: Duration) -> AuthLatch {
        AuthLatch {
            pause,
            state: Mutex::new(State::default()),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        // The state is two plain values; a panic elsewhere cannot leave it
        // half-written.
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether a request made now would be refused: the pause lasts, or it
    /// is over and a probe is on its way.
    pub fn tripped(&self) -> bool {
        let state = self.state();
        state
            .rejected_at
            .is_some_and(|at| at.elapsed() < self.pause || state.probing)
    }

    /// Records a rejection: the pause starts (again).
    pub fn trip(&self) {
        let mut state = self.state();
        state.rejected_at = Some(Instant::now());
        state.probing = false;
    }

    /// Asks to send one request. None while the pause lasts or another
    /// request is probing. The pass has to be told how the request ended.
    pub(crate) fn enter(&self) -> Option<Pass<'_>> {
        let mut state = self.state();
        let probe = match state.rejected_at {
            None => false,
            Some(at) if at.elapsed() < self.pause => return None,
            Some(_) if state.probing => return None,
            Some(_) => {
                state.probing = true;
                true
            }
        };
        Some(Pass {
            latch: self,
            probe,
            settled: false,
        })
    }
}

/// Permission to send one request to Stalwart.
pub(crate) struct Pass<'a> {
    latch: &'a AuthLatch,
    probe: bool,
    settled: bool,
}

impl Pass<'_> {
    /// Stalwart rejected the password (401, or 403 where that means the
    /// credential).
    pub(crate) fn rejected(mut self) {
        self.settled = true;
        self.latch.trip();
    }

    /// Stalwart answered in a way that shows it took the password. Only a
    /// probe opens the latch: an ordinary request that was already on its
    /// way when another one was rejected says nothing new.
    pub(crate) fn accepted(mut self) {
        self.settled = true;
        if self.probe {
            let mut state = self.latch.state();
            state.rejected_at = None;
            state.probing = false;
        }
    }
}

impl Drop for Pass<'_> {
    /// A probe that ended without an answer about the password (no
    /// connection, a server error) gives the next request its turn.
    fn drop(&mut self) {
        if self.probe && !self.settled {
            self.latch.state().probing = false;
        }
    }
}

/// A tool call that ends when its client goes away.
struct Call {
    gone: CancellationToken,
    /// The call has begun a change and is finished whatever happens.
    changing: Cell<bool>,
}

tokio::task_local! {
    static CALL: Call;
}

/// Runs `call`. Once `gone` is cancelled it sends no further request to
/// Stalwart and fails with `Cancelled`, unless it has begun a change: a
/// sent message that stays in Drafts could be sent again.
///
/// A request on its way is not dropped. Its answer may be that the app
/// password is wrong, and the latch has to hear of it.
pub(crate) async fn until_gone<T>(gone: CancellationToken, call: impl Future<Output = T>) -> T {
    let changing = Cell::new(false);
    CALL.scope(Call { gone, changing }, call).await
}

/// Whether the running call may send one more request.
fn still_wanted() -> Result<(), ToolError> {
    let ended = CALL.try_with(|call| call.gone.is_cancelled() && !call.changing.get());
    if ended.unwrap_or(false) {
        return Err(ToolError::Cancelled);
    }
    Ok(())
}

/// The running call begins a change, unless its client has gone: from here
/// on it is finished. A request that changes something does this by itself;
/// a tool does it when it has to note the change before it is sent.
pub(crate) fn begin_change() -> Result<(), ToolError> {
    still_wanted()?;
    // Outside `until_gone` there is no client to go away.
    let _ = CALL.try_with(|call| call.changing.set(true));
    Ok(())
}

/// Waits before retrying a request Stalwart refused for exceeding its
/// concurrency limit (another client of the account may hold the slots).
const LIMIT_BACKOFF_MS: [u64; 6] = [50, 100, 200, 400, 800, 1600];

/// One client's way to Stalwart: every request it sends goes through
/// `send`, which holds what the clients must do alike. A request runs
/// only while it holds one of the slots of `in_flight`; none is sent while the
/// latch is closed; each carries the app password; the answer settles the
/// latch; a body is read up to `MAX_RESPONSE_BYTES`; a request refused for
/// Stalwart's concurrency limit is tried again.
pub(crate) struct Upstream {
    http: reqwest::Client,
    latch: Arc<AuthLatch>,
    in_flight: Arc<tokio::sync::Semaphore>,
    user: String,
    password: Secret,
}

/// What differs between requests.
#[derive(Clone, Copy)]
pub(crate) struct Rules {
    /// What a 403 says.
    pub(crate) forbidden: Forbidden,
    /// A 503 is tried again like a concurrency limit.
    pub(crate) retry_unavailable: bool,
    /// The request changes something at Stalwart.
    pub(crate) changes: bool,
}

/// What a 403 from Stalwart says.
#[derive(Clone, Copy)]
pub(crate) enum Forbidden {
    /// Stalwart refused the app password, as with a 401.
    RejectsLogin,
    /// The same, if it has a body. Without one the app password is good and
    /// lacks a permission: Stalwart does not count that as a failed login,
    /// and the account's other tools go on.
    RejectsLoginIfExplained,
    /// It is the answer to this request.
    Answer,
}

/// Stalwart's answer to a request, whatever its status.
pub(crate) struct Answer {
    pub(crate) status: StatusCode,
    pub(crate) body: String,
    pub(crate) etag: Option<String>,
    /// Seconds from a `Retry-After` header.
    retry_after: Option<u64>,
}

impl Upstream {
    /// A way to the Stalwart of `cfg`: 30 seconds per request, the
    /// redirects `redirects` allows, and https only when Stalwart's URL is
    /// https (plain http is for tests, `stalwart.allow_insecure_http`).
    pub(crate) fn new(
        cfg: &StalwartConfig,
        latch: Arc<AuthLatch>,
        in_flight: Arc<tokio::sync::Semaphore>,
        redirects: reqwest::redirect::Policy,
    ) -> Result<Upstream, ToolError> {
        Ok(Upstream {
            http: http_client(cfg, redirects)?,
            latch,
            in_flight,
            user: cfg.username.clone(),
            password: cfg.password.clone(),
        })
    }

    /// Sends the request `request` builds, again after a wait while
    /// Stalwart is too busy for it. A rejected app password is
    /// `UpstreamAuth` and closes the latch; any other answer is returned.
    pub(crate) async fn send(
        &self,
        rules: Rules,
        request: impl Fn(&reqwest::Client) -> reqwest::RequestBuilder,
    ) -> Result<Answer, ToolError> {
        let mut backoff = LIMIT_BACKOFF_MS.iter();
        loop {
            let answer = self.send_once(rules, &request).await?;
            let over_limit = is_concurrency_limit(answer.status, &answer.body);
            let unavailable =
                rules.retry_unavailable && answer.status == StatusCode::SERVICE_UNAVAILABLE;
            if !over_limit && !unavailable {
                return Ok(answer);
            }
            let Some(ms) = backoff.next() else {
                tracing::warn!(status = %answer.status, "Stalwart still busy after retries");
                return Err(ToolError::Upstream);
            };
            let wait = if over_limit {
                ms + rand::random::<u64>() % (ms / 2 + 1)
            } else {
                answer.retry_after.map_or(*ms, |s| s.min(5) * 1000)
            };
            tokio::time::sleep(Duration::from_millis(wait)).await;
        }
    }

    async fn send_once(
        &self,
        rules: Rules,
        request: &impl Fn(&reqwest::Client) -> reqwest::RequestBuilder,
    ) -> Result<Answer, ToolError> {
        // Hold a slot only while the request runs, not while backing off.
        let _permit = self
            .in_flight
            .acquire()
            .await
            .map_err(|_| ToolError::Upstream)?;
        // Asked only now: while this request waited for its slot the client
        // may have gone, or the password may have been rejected.
        if rules.changes {
            begin_change()?;
        } else {
            still_wanted()?;
        }
        let pass = self.latch.enter().ok_or(ToolError::UpstreamAuth)?;
        let mut resp = request(&self.http)
            .basic_auth(&self.user, Some(self.password.expose()))
            .send()
            .await
            .map_err(|e| {
                tracing::warn!(error = %e.without_url(), "Stalwart request failed");
                ToolError::Upstream
            })?;
        let status = resp.status();
        // A 403 for the credential counts toward Stalwart's ban like a 401
        // (e.g. an allowedIps mismatch): pause too.
        let rejected = match (status, rules.forbidden) {
            (StatusCode::UNAUTHORIZED, _) => true,
            (StatusCode::FORBIDDEN, Forbidden::RejectsLogin) => true,
            (StatusCode::FORBIDDEN, Forbidden::RejectsLoginIfExplained) => {
                let start = resp.chunk().await.map_err(|_| ToolError::Upstream)?;
                start.is_some_and(|bytes| !bytes.is_empty())
            }
            _ => false,
        };
        if rejected {
            tracing::warn!(%status, "Stalwart rejected the app password; pausing calls to it");
            pass.rejected();
            return Err(ToolError::UpstreamAuth);
        }
        if answers_login(status) {
            pass.accepted();
        }
        let header = |name| {
            resp.headers()
                .get(name)
                .and_then(|v: &reqwest::header::HeaderValue| v.to_str().ok())
                .map(str::to_string)
        };
        let etag = header(reqwest::header::ETAG);
        let retry_after =
            header(reqwest::header::RETRY_AFTER).and_then(|v| v.trim().parse::<u64>().ok());
        let body = read_capped(resp).await?;
        Ok(Answer {
            status,
            body,
            etag,
            retry_after,
        })
    }
}

/// The HTTP client of an `Upstream`.
fn http_client(
    cfg: &StalwartConfig,
    redirects: reqwest::redirect::Policy,
) -> Result<reqwest::Client, ToolError> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .redirect(redirects)
        .https_only(cfg.url.scheme() == "https")
        .build()
        .map_err(|_| ToolError::Upstream)
}

/// Stalwart's answer to a request over the account's concurrency limit: 400
/// (or 429) with a JMAP `limit` problem naming `maxConcurrentRequests`.
fn is_concurrency_limit(status: StatusCode, body: &str) -> bool {
    if status != StatusCode::BAD_REQUEST && status != StatusCode::TOO_MANY_REQUESTS {
        return false;
    }
    serde_json::from_str::<serde_json::Value>(body).is_ok_and(|problem| {
        problem["type"] == "urn:ietf:params:jmap:error:limit"
            && problem["limit"] == "maxConcurrentRequests"
    })
}

/// Whether a response with this status shows that Stalwart took the
/// password. Server errors and its "too many requests" answers do not.
fn answers_login(status: StatusCode) -> bool {
    !(status.is_server_error() || matches!(status.as_u16(), 400 | 401 | 403 | 429))
}

/// Largest response body read from Stalwart.
pub(crate) const MAX_RESPONSE_BYTES: usize = 32 * 1024 * 1024;

/// The response body as text, refused when it is larger than
/// `MAX_RESPONSE_BYTES` or not UTF-8.
async fn read_capped(mut resp: reqwest::Response) -> Result<String, ToolError> {
    let mut body: Vec<u8> = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|_| ToolError::Upstream)? {
        if body.len() + chunk.len() > MAX_RESPONSE_BYTES {
            tracing::warn!("Stalwart response larger than the limit; refused");
            return Err(ToolError::UpstreamTooLarge);
        }
        body.extend_from_slice(&chunk);
    }
    String::from_utf8(body).map_err(|_| ToolError::Upstream)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Stalwart bans an address after 100 failed logins in a day. One
    /// probe per pause, plus the three a wrong password costs when first
    /// met, must stay at about half of that.
    #[test]
    fn failed_logins_per_day_stay_far_below_the_ban() {
        let probes_per_day = 24 * 3600 / AUTH_FAILURE_PAUSE.as_secs();
        assert_eq!(probes_per_day, 48);
    }

    /// A client for an https Stalwart sends nothing over plain http,
    /// whatever URL it is given; one for an http Stalwart (tests,
    /// `allow_insecure_http`) does.
    #[tokio::test]
    async fn a_client_for_https_sends_nothing_over_plain_http() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let plain = format!("http://{}/", listener.local_addr().unwrap());
        let connections = Arc::new(AtomicUsize::new(0));
        let counter = connections.clone();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                counter.fetch_add(1, Ordering::SeqCst);
                let _ = stream
                    .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
                    .await;
            }
        });
        let cfg = |url: &str| StalwartConfig {
            url: url::Url::parse(url).unwrap(),
            username: "alice@example.com".into(),
            password: crate::config::Secret::new("app-password".into()),
        };
        let none = reqwest::redirect::Policy::none;
        let strict = http_client(&cfg("https://mail.example.com"), none()).unwrap();
        assert!(strict.get(&plain).send().await.is_err());
        assert_eq!(connections.load(Ordering::SeqCst), 0, "nothing was sent");
        let lax = http_client(&cfg(&plain), none()).unwrap();
        assert!(lax.get(&plain).send().await.is_ok());
        assert_eq!(connections.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn recognises_stalwart_concurrency_limit() {
        let body = r#"{"type":"urn:ietf:params:jmap:error:limit","status":400,"detail":"The request exceeds the maximum number of concurrent requests.","limit":"maxConcurrentRequests"}"#;
        assert!(is_concurrency_limit(StatusCode::BAD_REQUEST, body));
        assert!(!is_concurrency_limit(
            StatusCode::BAD_REQUEST,
            "malformed REPORT"
        ));
        assert!(!is_concurrency_limit(StatusCode::MULTI_STATUS, body));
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

    #[tokio::test]
    async fn response_bodies_are_capped() {
        let big = reqwest::Response::from(http::Response::new("x".repeat(MAX_RESPONSE_BYTES + 1)));
        assert_eq!(read_capped(big).await, Err(ToolError::UpstreamTooLarge));
        let small = reqwest::Response::from(http::Response::new("ok".to_string()));
        assert_eq!(read_capped(small).await.as_deref(), Ok("ok"));
    }
}
