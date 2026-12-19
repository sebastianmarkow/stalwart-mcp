//! HTTP front: API key check, then rmcp's Streamable HTTP service on `/mcp`
//! (which validates `Host` and `Origin`).

use std::sync::Arc;

use axum::Router;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};

use crate::config::{Access, Config, KeyConfig, MailAccess};

/// The client whose key authenticated the request.
#[derive(Clone, Debug)]
pub struct Client {
    pub name: String,
    pub access: Access,
    pub mail: MailAccess,
}

pub fn router(cfg: Arc<Config>) -> Router {
    Router::new()
        .nest_service("/mcp", crate::mcp::service(cfg.clone()))
        .layer(middleware::from_fn_with_state(cfg, authenticate))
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

async fn authenticate(State(cfg): State<Arc<Config>>, mut req: Request, next: Next) -> Response {
    let client = presented_keys(req.headers())
        .into_iter()
        .find_map(|k| match_key(&cfg.keys, k));
    match client {
        Some(key) => {
            tracing::info!(client = key.name, method = %req.method(), "request");
            req.extensions_mut().insert(Client {
                name: key.name.clone(),
                access: key.access,
                mail: key.mail,
            });
            next.run(req).await
        }
        None => {
            tracing::warn!(method = %req.method(), "rejected request without a valid key");
            (
                StatusCode::UNAUTHORIZED,
                [(header::WWW_AUTHENTICATE, "Bearer")],
            )
                .into_response()
        }
    }
}
