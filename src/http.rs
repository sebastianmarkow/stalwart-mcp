//! HTTP front: API key check, then rmcp's Streamable HTTP service on `/mcp`
//! (which validates `Host` and `Origin`).

use std::pin::pin;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::serve::Listener;
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper_util::rt::{TokioExecutor, TokioIo};
use hyper_util::server::conn::auto::Builder;
use tokio::sync::{Semaphore, watch};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

use crate::config::{Config, KeyConfig};

/// State of the key check: configuration and a throttle for logging
/// rejected requests.
struct Gate {
    cfg: Arc<Config>,
    rejected: std::sync::Mutex<(Option<std::time::Instant>, u64)>,
}

pub fn router(cfg: Arc<Config>) -> Router {
    router_with(crate::tools::Ctx::new(cfg))
}

/// As `router`, over a context made elsewhere (a test sets its clock).
pub fn router_with(ctx: crate::tools::Ctx) -> Router {
    let gate = Arc::new(Gate {
        cfg: ctx.cfg.clone(),
        rejected: Default::default(),
    });
    let mcp = Router::new()
        .nest_service("/mcp", crate::mcp::service_with(ctx))
        .layer(middleware::from_fn_with_state(gate, authenticate));
    Router::new()
        .route("/healthz", axum::routing::get(|| async { "ok" }))
        .merge(mcp)
}

/// Logs rejected requests at most every 10 seconds, with the count since.
fn log_rejected(gate: &Gate) {
    let Ok(mut r) = gate.rejected.lock() else {
        return;
    };
    r.1 += 1;
    let due =
        r.0.is_none_or(|t| t.elapsed() >= std::time::Duration::from_secs(10));
    if due {
        tracing::warn!(count = r.1, "rejected requests without a valid key");
        *r = (Some(std::time::Instant::now()), 0);
    }
}

/// How long a connection may be open without a request that has a valid key,
/// and how long it has after that to close.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(10);

/// How many requests with a valid key a connection is answering.
#[derive(Clone, Default)]
struct InUse(Arc<watch::Sender<usize>>);

/// One of them, until its answer is there: answers are sent in one piece.
struct Answering(InUse);

impl InUse {
    fn begin(&self) -> Answering {
        self.0.send_modify(|n| *n += 1);
        Answering(self.clone())
    }

    /// Completes when there has been none for `timeout`.
    async fn idle(&self, timeout: Duration) {
        let mut requests = self.0.subscribe();
        while tokio::time::timeout(timeout, requests.changed())
            .await
            .is_ok()
            || *requests.borrow() > 0
        {}
    }
}

impl Drop for Answering {
    fn drop(&mut self) {
        self.0.0.send_modify(|n| *n -= 1);
    }
}

/// Serves `app` over HTTP/1.1 and HTTP/2 until `shutdown` completes. Unlike
/// with `axum::serve`, at most `MAX_CONNECTIONS` connections are open at
/// once, and one that is not in use is closed (`IDLE_TIMEOUT`).
pub async fn serve(
    listener: tokio::net::TcpListener,
    app: Router,
    shutdown: impl Future<Output = ()>,
) -> std::io::Result<()> {
    serve_with(listener, app, shutdown, IDLE_TIMEOUT).await
}

/// As `serve`, with another `IDLE_TIMEOUT` (for tests).
pub async fn serve_with(
    mut listener: tokio::net::TcpListener,
    app: Router,
    shutdown: impl Future<Output = ()>,
    idle_timeout: Duration,
) -> std::io::Result<()> {
    const MAX_CONNECTIONS: u32 = 256;
    let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS as usize));
    let closing = CancellationToken::new();
    tokio::pin!(shutdown);
    loop {
        let slot = tokio::select! {
            slot = slots.clone().acquire_owned() => slot.map_err(std::io::Error::other)?,
            _ = &mut shutdown => break,
        };
        // axum's `accept` logs an error and waits a second before it tries
        // again, so running out of file descriptors does not spin.
        let (stream, _) = tokio::select! {
            conn = Listener::accept(&mut listener) => conn,
            _ = &mut shutdown => break,
        };
        let (app, closing) = (app.clone(), closing.clone());
        tokio::spawn(async move {
            let _slot = slot;
            let in_use = InUse::default();
            let service = service_fn(|mut req: hyper::Request<Incoming>| {
                req.extensions_mut().insert(in_use.clone());
                app.clone().oneshot(req)
            });
            let http = Builder::new(TokioExecutor::new());
            let mut conn = pin!(http.serve_connection(TokioIo::new(stream), service));
            tokio::select! {
                _ = conn.as_mut() => return,
                _ = in_use.idle(idle_timeout) => {}
                _ = closing.cancelled() => {}
            }
            // Lets open requests finish and, over HTTP/2, asks the client
            // to send no more. One that does not go along is cut off.
            conn.as_mut().graceful_shutdown();
            tokio::select! {
                _ = conn => {}
                _ = in_use.idle(idle_timeout) => {}
            }
        });
    }
    // Give open requests up to 10 s to finish.
    closing.cancel();
    let _ =
        tokio::time::timeout(Duration::from_secs(10), slots.acquire_many(MAX_CONNECTIONS)).await;
    Ok(())
}

/// Every value a client may have put its key in: `Authorization` (with or
/// without `Bearer`), `X-Api-Key` and `X-Auth-Token`.
fn presented_keys(headers: &HeaderMap) -> Vec<&str> {
    let mut out = Vec::new();
    if let Some(v) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
    {
        let v = v.trim();
        match v.split_once(' ') {
            Some((scheme, rest)) if scheme.eq_ignore_ascii_case("bearer") => out.push(rest.trim()),
            Some(_) => {}
            None => out.push(v),
        }
    }
    for name in ["x-api-key", "x-auth-token"] {
        if let Some(v) = headers.get(name).and_then(|v| v.to_str().ok()) {
            out.push(v.trim());
        }
    }
    out
}

/// Compares the key's digest with every configured digest without stopping
/// at the first match.
fn match_key<'a>(keys: &'a [KeyConfig], presented: &str) -> Option<&'a KeyConfig> {
    let digest = crate::keys::hash(presented);
    let mut found = None;
    for k in keys {
        let diff = k
            .sha256
            .iter()
            .zip(digest.iter())
            .fold(0u8, |acc, (a, b)| acc | (a ^ b));
        if diff == 0 {
            found = Some(k);
        }
    }
    found
}

async fn authenticate(State(gate): State<Arc<Gate>>, mut req: Request, next: Next) -> Response {
    let cfg = &gate.cfg;
    let client = presented_keys(req.headers())
        .into_iter()
        .find_map(|k| match_key(&cfg.keys, k));
    match client {
        Some(key) => {
            tracing::info!(client = key.name, method = %req.method(), "request");
            let _answering = req.extensions().get::<InUse>().map(InUse::begin);
            // The key that authenticated the request, for the MCP handler.
            req.extensions_mut().insert(key.clone());
            next.run(req).await
        }
        None => {
            log_rejected(&gate);
            (
                StatusCode::UNAUTHORIZED,
                [(header::WWW_AUTHENTICATE, "Bearer")],
            )
                .into_response()
        }
    }
}
