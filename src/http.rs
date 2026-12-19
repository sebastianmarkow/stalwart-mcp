//! HTTP front: API key check, then rmcp's Streamable HTTP service on `/mcp`
//! (which validates `Host` and `Origin`).

use std::sync::Arc;

use axum::Router;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};

use crate::config::{Config, KeyConfig, Level, MailAccess};

/// The client whose key authenticated the request.
#[derive(Clone, Debug)]
pub struct Client {
    pub name: String,
    pub calendar: Level,
    pub tasks: Level,
    pub mail: MailAccess,
}

/// State of the key check: configuration, per-key call counts, and a
/// throttle for logging rejected requests.
struct Gate {
    cfg: Arc<Config>,
    calls: std::sync::Mutex<std::collections::HashMap<String, (std::time::Instant, u32)>>,
    rejected: std::sync::Mutex<(Option<std::time::Instant>, u64)>,
}

pub fn router(cfg: Arc<Config>) -> Router {
    let gate = Arc::new(Gate {
        cfg: cfg.clone(),
        calls: Default::default(),
        rejected: Default::default(),
    });
    let mcp = Router::new()
        .nest_service("/mcp", crate::mcp::service(cfg))
        .layer(middleware::from_fn_with_state(gate, authenticate));
    Router::new()
        .route("/healthz", axum::routing::get(|| async { "ok" }))
        .merge(mcp)
}

/// Counts a call of `key` in the current minute; false when over the limit.
fn within_rate(gate: &Gate, key: &str) -> bool {
    let now = std::time::Instant::now();
    let Ok(mut calls) = gate.calls.lock() else {
        return true;
    };
    let entry = calls.entry(key.to_string()).or_insert((now, 0));
    if now.duration_since(entry.0) >= std::time::Duration::from_secs(60) {
        *entry = (now, 0);
    }
    entry.1 += 1;
    entry.1 <= gate.cfg.limits.calls_per_minute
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

/// Serves `app` until `shutdown` completes. Unlike `axum::serve`, a client
/// gets `header_timeout` to send its request headers, and at most
/// `MAX_CONNECTIONS` connections are open at once.
pub async fn serve(
    listener: tokio::net::TcpListener,
    app: Router,
    header_timeout: std::time::Duration,
    shutdown: impl std::future::Future<Output = ()>,
) -> std::io::Result<()> {
    use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
    use hyper_util::server::conn::auto::Builder;
    const MAX_CONNECTIONS: usize = 256;
    let slots = Arc::new(tokio::sync::Semaphore::new(MAX_CONNECTIONS));
    let graceful = hyper_util::server::graceful::GracefulShutdown::new();
    let mut builder = Builder::new(TokioExecutor::new());
    builder
        .http1()
        .timer(TokioTimer::new())
        .header_read_timeout(header_timeout);
    builder.http2().timer(TokioTimer::new());
    tokio::pin!(shutdown);
    loop {
        let permit = tokio::select! {
            p = slots.clone().acquire_owned() => p.map_err(std::io::Error::other)?,
            _ = &mut shutdown => break,
        };
        let (stream, _) = tokio::select! {
            r = listener.accept() => match r {
                Ok(conn) => conn,
                Err(e) => {
                    tracing::warn!(error = %e, "accept failed");
                    continue;
                }
            },
            _ = &mut shutdown => break,
        };
        let service = hyper_util::service::TowerToHyperService::new(app.clone());
        let conn = builder
            .serve_connection_with_upgrades(TokioIo::new(stream), service)
            .into_owned();
        let conn = graceful.watch(conn);
        tokio::spawn(async move {
            let _ = conn.await;
            drop(permit);
        });
    }
    // Give open requests up to 10 s to finish.
    let _ = tokio::time::timeout(std::time::Duration::from_secs(10), graceful.shutdown()).await;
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
        Some(key) if !within_rate(&gate, &key.name) => {
            tracing::warn!(client = key.name, "rate limit reached");
            (StatusCode::TOO_MANY_REQUESTS, [(header::RETRY_AFTER, "60")]).into_response()
        }
        Some(key) => {
            tracing::info!(client = key.name, method = %req.method(), "request");
            req.extensions_mut().insert(Client {
                name: key.name.clone(),
                calendar: key.calendar,
                tasks: key.tasks,
                mail: key.mail,
            });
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
