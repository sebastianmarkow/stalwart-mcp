//! The WebDAV client calendars and contacts share, for one account (Basic
//! auth with an app password). What differs between them is a `Service`.

pub mod xml;

use std::sync::Arc;

use reqwest::{Method, StatusCode};
use tokio::sync::Semaphore;

use crate::config::StalwartConfig;
use crate::error::ToolError;
use crate::ids;
use crate::upstream::{AuthLatch, Forbidden, Rules, Upstream};
use xml::{DAV, DavResponse};

/// The items a REPORT returned, and whether Stalwart cut the result at its
/// `maxResults` limit (a response-level 507).
#[derive(Debug, Clone, Default)]
pub struct Query {
    pub items: Vec<RawItem>,
    pub truncated: bool,
}

/// A stored object: iCalendar or vCard text.
#[derive(Debug, Clone)]
pub struct RawItem {
    pub href: String,
    pub etag: String,
    pub text: String,
}

/// DAV requests this server sends to Stalwart at once, for calendars and
/// contacts together. Stalwart allows 4 concurrent requests per account by
/// default (`maxConcurrentRequests`), shared with the account's other
/// clients.
const MAX_IN_FLIGHT: usize = 2;

/// The slots the DAV clients of a server share.
pub fn slots() -> Arc<Semaphore> {
    Arc::new(Semaphore::new(MAX_IN_FLIGHT))
}

/// Condition a write is made under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Precondition {
    /// Only if the stored object still has this ETag.
    IfMatch(String),
    /// Only if no object exists at the href yet.
    IfNoneMatch,
}

/// How a request's errors are read: a 403 on a read is about the app
/// password (`Service::forbidden`); on a write it means Stalwart refused
/// this change.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Read,
    Write,
}

const XML: &str = "application/xml; charset=utf-8";

/// What a DAV client serves.
pub(crate) struct Service {
    /// The namespace of its extension of WebDAV.
    pub(crate) ns: &'static str,
    /// Where its discovery starts.
    pub(crate) well_known: &'static str,
    /// The property that holds the account's home.
    pub(crate) home_set: &'static str,
    /// The property a REPORT returns the text of an object in.
    pub(crate) data: &'static str,
    /// The media type of an object, and the ending of its name.
    pub(crate) media_type: &'static str,
    pub(crate) ending: &'static str,
    /// What an object is called in an error.
    pub(crate) noun: &'static str,
    /// What a 403 to a read says.
    pub(crate) forbidden: Forbidden,
}

pub struct Dav {
    upstream: Upstream,
    base: url::Url,
    home: String,
    service: &'static Service,
}

const PROPFIND_PRINCIPAL: &str = r#"<?xml version="1.0" encoding="utf-8"?><D:propfind xmlns:D="DAV:"><D:prop><D:current-user-principal/></D:prop></D:propfind>"#;

/// The path part of an href, which may be an absolute URL.
pub(crate) fn href_path(href: &str) -> String {
    match url::Url::parse(href) {
        Ok(u) => u.path().to_string(),
        Err(_) => href.to_string(),
    }
}

impl Dav {
    /// Discovers the account's home. The latch and the slots are shared
    /// with the caller: while the latch is tripped no request is sent.
    pub(crate) async fn connect(
        service: &'static Service,
        cfg: &StalwartConfig,
        latch: Arc<AuthLatch>,
        slots: Arc<Semaphore>,
    ) -> Result<Dav, ToolError> {
        // Follow redirects only within Stalwart's own origin: a redirect
        // elsewhere would carry request bodies (calendar data) with it.
        let origin = cfg.url.origin();
        let redirects = reqwest::redirect::Policy::custom(move |attempt| {
            if attempt.previous().len() >= 5 || attempt.url().origin() != origin {
                attempt.stop()
            } else {
                attempt.follow()
            }
        });
        let mut dav = Dav {
            upstream: Upstream::new(cfg, latch, slots, redirects)?,
            base: cfg.url.clone(),
            home: String::new(),
            service,
        };
        let principal = dav
            .propfind(service.well_known, "0", PROPFIND_PRINCIPAL)
            .await?
            .iter()
            .find_map(|r| r.prop(DAV, "current-user-principal")?.child(DAV, "href"))
            .map(|h| href_path(h.text.trim()))
            .ok_or(ToolError::Upstream)?;
        let home_set = format!(
            r#"<?xml version="1.0" encoding="utf-8"?><D:propfind xmlns:D="DAV:" xmlns:C="{}"><D:prop><C:{}/></D:prop></D:propfind>"#,
            service.ns, service.home_set
        );
        let home = dav
            .propfind(&principal, "0", &home_set)
            .await?
            .iter()
            .find_map(|r| r.prop(service.ns, service.home_set)?.child(DAV, "href"))
            .map(|h| href_path(h.text.trim()))
            .ok_or(ToolError::Upstream)?;
        dav.home = if home.ends_with('/') {
            home
        } else {
            format!("{home}/")
        };
        Ok(dav)
    }

    pub fn home(&self) -> &str {
        &self.home
    }

    /// The id of an object, and the href of an id.
    pub(crate) fn id(&self, href: &str) -> Result<String, ToolError> {
        ids::encode_as(&self.home, href, self.service.ending)
    }

    pub(crate) fn href(&self, id: &str) -> Result<String, ToolError> {
        ids::decode_as(&self.home, id, self.service.ending)
    }

    /// A REPORT on one collection: each matching object in full, or as much
    /// of it as `body` asks for.
    pub(crate) async fn report(
        &self,
        collection_href: &str,
        body: &str,
    ) -> Result<Query, ToolError> {
        let (status, text, _) = self
            .send(
                Kind::Read,
                Method::from_bytes(b"REPORT").unwrap(),
                collection_href,
                XML,
                &[("Depth", "1")],
                Some(body),
            )
            .await?;
        if status != StatusCode::MULTI_STATUS {
            tracing::warn!(%status, "unexpected REPORT status from Stalwart");
            return Err(ToolError::Upstream);
        }
        let responses = xml::multistatus(&text).map_err(|e| {
            tracing::warn!(error = %e, "unreadable REPORT response from Stalwart");
            ToolError::Upstream
        })?;
        let truncated = responses.iter().any(|r| r.status == Some(507));
        if truncated {
            tracing::warn!("Stalwart cut a query at its maxResults limit");
        }
        let items = responses
            .into_iter()
            .filter_map(|r| {
                let text = r.prop(self.service.ns, self.service.data)?.text.clone();
                let etag = r
                    .prop(DAV, "getetag")
                    .map(|e| e.text.trim().to_string())
                    .unwrap_or_default();
                Some(RawItem {
                    href: href_path(&r.href),
                    etag,
                    text,
                })
            })
            .collect();
        Ok(Query { items, truncated })
    }

    /// One object with its ETag.
    pub async fn get(&self, href: &str) -> Result<RawItem, ToolError> {
        let (status, text, etag) = self
            .send(Kind::Read, Method::GET, href, XML, &[], None)
            .await?;
        if !status.is_success() {
            tracing::warn!(%status, "unexpected GET status from Stalwart");
            return Err(ToolError::Upstream);
        }
        Ok(RawItem {
            href: href.to_string(),
            etag: etag.unwrap_or_default(),
            text,
        })
    }

    /// Stores an object; returns its new ETag. A failed condition is
    /// `Conflict`.
    pub async fn put(
        &self,
        href: &str,
        text: &str,
        pre: Precondition,
    ) -> Result<String, ToolError> {
        let condition = match &pre {
            Precondition::IfMatch(etag) => ("If-Match", etag.as_str()),
            Precondition::IfNoneMatch => ("If-None-Match", "*"),
        };
        let (status, _, etag) = self
            .send(
                Kind::Write,
                Method::PUT,
                href,
                self.service.media_type,
                &[condition],
                Some(text),
            )
            .await?;
        match status {
            StatusCode::CREATED | StatusCode::NO_CONTENT | StatusCode::OK => match etag {
                Some(e) => Ok(e),
                None => Ok(self.get(href).await?.etag),
            },
            StatusCode::BAD_REQUEST | StatusCode::UNSUPPORTED_MEDIA_TYPE => Err(
                ToolError::invalid(format!("Stalwart rejected the {}", self.service.noun)),
            ),
            other => {
                tracing::warn!(status = %other, "unexpected PUT status from Stalwart");
                Err(ToolError::Upstream)
            }
        }
    }

    /// Stores `text` as a new object in a collection, under a name from
    /// `names`; returns its id. `uid` reads the UID of an object.
    ///
    /// Never over an object that is there (`If-None-Match: *`): a name that
    /// is taken (one chance in 2^71 per object stored) gets another, once.
    pub(crate) async fn create(
        &self,
        collection_href: &str,
        text: &str,
        names: &(dyn Fn() -> String + Send + Sync),
        uid: fn(&str) -> Option<String>,
    ) -> Result<String, ToolError> {
        for _ in 0..2 {
            let href = format!("{collection_href}{}{}", names(), self.service.ending);
            let id = self.id(&href)?;
            match self.put(&href, text, Precondition::IfNoneMatch).await {
                Ok(_) => return Ok(id),
                Err(ToolError::Conflict) => {
                    // The name may be taken by this very create: Stalwart
                    // stored it, its answer was lost, and the request was
                    // sent again. The UID is random and made for this call,
                    // so an object that has it is the one just written, and
                    // a second name would make a second copy.
                    match self.get(&href).await {
                        Ok(there) if uid(&there.text).is_some_and(|u| Some(u) == uid(text)) => {
                            return Ok(id);
                        }
                        Ok(_) | Err(ToolError::NotFound) => continue,
                        Err(other) => return Err(other),
                    }
                }
                Err(other) => return Err(other),
            }
        }
        tracing::warn!("two names for a new item were taken");
        Err(ToolError::Upstream)
    }

    /// Deletes an object if it still has `etag`.
    pub async fn delete(&self, href: &str, etag: &str) -> Result<(), ToolError> {
        // DELETE on a collection would remove all it holds.
        if href.ends_with('/') {
            return Err(ToolError::InvalidId);
        }
        let (status, _, _) = self
            .send(
                Kind::Write,
                Method::DELETE,
                href,
                XML,
                &[("If-Match", etag)],
                None,
            )
            .await?;
        if status.is_success() {
            Ok(())
        } else {
            tracing::warn!(%status, "unexpected DELETE status from Stalwart");
            Err(ToolError::Upstream)
        }
    }

    pub(crate) async fn propfind(
        &self,
        path: &str,
        depth: &str,
        body: &str,
    ) -> Result<Vec<DavResponse>, ToolError> {
        let (status, text, _) = self
            .send(
                Kind::Read,
                Method::from_bytes(b"PROPFIND").unwrap(),
                path,
                XML,
                &[("Depth", depth)],
                Some(body),
            )
            .await?;
        if status != StatusCode::MULTI_STATUS {
            tracing::warn!(%status, "unexpected PROPFIND status from Stalwart");
            return Err(ToolError::Upstream);
        }
        xml::multistatus(&text).map_err(|e| {
            tracing::warn!(error = %e, "unreadable multistatus from Stalwart");
            ToolError::Upstream
        })
    }

    /// Sends a request. A rejected app password is `UpstreamAuth`, 404 is
    /// `NotFound`, a write Stalwart refuses says why; every other answer
    /// is returned with its status. Response bodies are never logged.
    async fn send(
        &self,
        kind: Kind,
        method: Method,
        path: &str,
        content_type: &str,
        headers: &[(&str, &str)],
        body: Option<&str>,
    ) -> Result<(StatusCode, String, Option<String>), ToolError> {
        let url = self.base.join(path).map_err(|_| ToolError::InvalidId)?;
        // The joined URL must be exactly the path asked for, on Stalwart's
        // origin: no dot segments resolved, no trimmed characters, no host
        // taken from a path.
        if url.origin() != self.base.origin() || (path.starts_with('/') && url.path() != path) {
            tracing::warn!("refused a request path that the URL parser would rewrite");
            return Err(ToolError::InvalidId);
        }
        let rules = Rules {
            forbidden: match kind {
                Kind::Read => self.service.forbidden,
                Kind::Write => Forbidden::Answer,
            },
            retry_unavailable: true,
            changes: kind == Kind::Write,
        };
        let answer = self
            .upstream
            .send(rules, |http| {
                let mut req = http
                    .request(method.clone(), url.clone())
                    .header("Content-Type", content_type);
                for (k, v) in headers {
                    req = req.header(*k, *v);
                }
                match body {
                    Some(b) => req.body(b.to_string()),
                    None => req,
                }
            })
            .await?;
        let status = answer.status;
        match status {
            StatusCode::FORBIDDEN | StatusCode::PRECONDITION_FAILED if kind == Kind::Write => {
                match xml::error_condition(&answer.body) {
                    Some(condition) => Err(ToolError::invalid(format!(
                        "Stalwart rejected the item ({condition})"
                    ))),
                    None if status == StatusCode::PRECONDITION_FAILED => Err(ToolError::Conflict),
                    None => {
                        tracing::warn!(%status, "Stalwart refused a change");
                        Err(ToolError::UpstreamForbidden)
                    }
                }
            }
            // No rejected login (`Service::forbidden`), or it would not have
            // come this far.
            StatusCode::FORBIDDEN => {
                tracing::warn!(%status, "the app password lacks a permission for this");
                Err(ToolError::UpstreamAuth)
            }
            StatusCode::NOT_FOUND | StatusCode::CONFLICT => Err(ToolError::NotFound),
            StatusCode::INSUFFICIENT_STORAGE if kind == Kind::Write => {
                Err(ToolError::invalid("the account is over its storage quota"))
            }
            _ => Ok((status, answer.body, answer.etag)),
        }
    }
}
