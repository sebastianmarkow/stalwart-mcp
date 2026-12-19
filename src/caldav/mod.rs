//! Thin CalDAV client for one account (Basic auth with an app password).

pub mod xml;

use std::time::Duration;

use reqwest::{Method, StatusCode};

use crate::config::{Secret, StalwartConfig};
use crate::error::ToolError;
use xml::{APPLE, CALDAV, DAV, DavResponse};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Comp {
    Event,
    Task,
}

#[derive(Debug, Clone)]
pub struct RawCollection {
    pub href: String,
    pub name: Option<String>,
    pub color: Option<String>,
    pub components: Vec<Comp>,
}

#[derive(Debug, Clone)]
pub struct RawItem {
    pub href: String,
    pub etag: String,
    pub ical: String,
}

/// Requests this server sends to Stalwart at once. Stalwart allows 4
/// concurrent requests per account by default (`maxConcurrentRequests`),
/// shared with the account's other clients.
const MAX_IN_FLIGHT: usize = 2;

/// Waits before retrying a request Stalwart refused for exceeding its
/// concurrency limit (another client of the account may hold the slots).
const LIMIT_BACKOFF_MS: [u64; 6] = [50, 100, 200, 400, 800, 1600];

/// Condition a write is made under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Precondition {
    /// Only if the stored object still has this ETag.
    IfMatch(String),
    /// Only if no object exists at the href yet.
    IfNoneMatch,
}

/// How a request's errors are read: a 403 on a read means the app password
/// lacks permissions; on a write it means Stalwart refused this change.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Read,
    Write,
}

const XML: &str = "application/xml; charset=utf-8";
const ICALENDAR: &str = "text/calendar; charset=utf-8";

pub struct CalDav {
    http: reqwest::Client,
    in_flight: tokio::sync::Semaphore,
    base: url::Url,
    user: String,
    password: Secret,
    home: String,
}

const PROPFIND_PRINCIPAL: &str = r#"<?xml version="1.0" encoding="utf-8"?><D:propfind xmlns:D="DAV:"><D:prop><D:current-user-principal/></D:prop></D:propfind>"#;
const PROPFIND_HOME_SET: &str = r#"<?xml version="1.0" encoding="utf-8"?><D:propfind xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav"><D:prop><C:calendar-home-set/></D:prop></D:propfind>"#;
const PROPFIND_COLLECTIONS: &str = r#"<?xml version="1.0" encoding="utf-8"?><D:propfind xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav" xmlns:A="http://apple.com/ns/ical/"><D:prop><D:resourcetype/><D:displayname/><A:calendar-color/><C:supported-calendar-component-set/></D:prop></D:propfind>"#;

/// The path part of an href, which may be an absolute URL.
fn href_path(href: &str) -> String {
    match url::Url::parse(href) {
        Ok(u) => u.path().to_string(),
        Err(_) => href.to_string(),
    }
}

impl CalDav {
    /// Discovers the account's calendar home.
    pub async fn connect(cfg: &StalwartConfig) -> Result<CalDav, ToolError> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|_| ToolError::Upstream)?;
        let mut dav = CalDav {
            http,
            in_flight: tokio::sync::Semaphore::new(MAX_IN_FLIGHT),
            base: cfg.url.clone(),
            user: cfg.username.clone(),
            password: cfg.password.clone(),
            home: String::new(),
        };
        let principal = dav
            .propfind("/.well-known/caldav", "0", PROPFIND_PRINCIPAL)
            .await?
            .iter()
            .find_map(|r| r.prop(DAV, "current-user-principal")?.child(DAV, "href"))
            .map(|h| href_path(h.text.trim()))
            .ok_or(ToolError::Upstream)?;
        let home = dav
            .propfind(&principal, "0", PROPFIND_HOME_SET)
            .await?
            .iter()
            .find_map(|r| r.prop(CALDAV, "calendar-home-set")?.child(DAV, "href"))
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

    /// Calendars in the home. A collection without a component set holds
    /// everything (RFC 4791, 5.2.3).
    pub async fn collections(&self) -> Result<Vec<RawCollection>, ToolError> {
        let home = self.home.clone();
        let mut out = Vec::new();
        for r in self.propfind(&home, "1", PROPFIND_COLLECTIONS).await? {
            let is_calendar = r
                .prop(DAV, "resourcetype")
                .is_some_and(|t| t.child(CALDAV, "calendar").is_some());
            if !is_calendar {
                continue;
            }
            let components = match r.prop(CALDAV, "supported-calendar-component-set") {
                Some(set) => {
                    let names: Vec<&str> = set
                        .children_named(CALDAV, "comp")
                        .filter_map(|c| c.attr("name"))
                        .collect();
                    let mut comps = Vec::new();
                    if names.iter().any(|n| n.eq_ignore_ascii_case("VEVENT")) {
                        comps.push(Comp::Event);
                    }
                    if names.iter().any(|n| n.eq_ignore_ascii_case("VTODO")) {
                        comps.push(Comp::Task);
                    }
                    comps
                }
                None => vec![Comp::Event, Comp::Task],
            };
            let text = |ns, name| {
                r.prop(ns, name)
                    .map(|e| e.text.trim().to_string())
                    .filter(|t| !t.is_empty())
            };
            out.push(RawCollection {
                href: href_path(&r.href),
                name: text(DAV, "displayname"),
                color: text(APPLE, "calendar-color"),
                components,
            });
        }
        Ok(out)
    }

    /// `calendar-query` REPORT on one collection for events or tasks, with an
    /// optional time range (UTC). Returns each matching resource in full.
    pub async fn query(
        &self,
        collection_href: &str,
        comp: Comp,
        range: Option<(chrono::DateTime<chrono::Utc>, chrono::DateTime<chrono::Utc>)>,
    ) -> Result<Vec<RawItem>, ToolError> {
        let filter = range
            .map(|(start, end)| {
                format!(
                    r#"<C:time-range start="{}" end="{}"/>"#,
                    start.format("%Y%m%dT%H%M%SZ"),
                    end.format("%Y%m%dT%H%M%SZ")
                )
            })
            .unwrap_or_default();
        self.report(collection_href, comp, &filter).await
    }

    /// Every recurring object (with an `RRULE`) in a collection. Stalwart's
    /// time-range filter only considers the first `maxRecurrenceExpansions`
    /// occurrences of a series (3000 by default), so long-running series
    /// are fetched this way and expanded here.
    pub async fn query_recurring(
        &self,
        collection_href: &str,
        comp: Comp,
    ) -> Result<Vec<RawItem>, ToolError> {
        self.report(collection_href, comp, r#"<C:prop-filter name="RRULE"/>"#)
            .await
    }

    async fn report(
        &self,
        collection_href: &str,
        comp: Comp,
        filter: &str,
    ) -> Result<Vec<RawItem>, ToolError> {
        let name = match comp {
            Comp::Event => "VEVENT",
            Comp::Task => "VTODO",
        };
        let time_range = filter;
        let body = format!(
            r#"<?xml version="1.0" encoding="utf-8"?><C:calendar-query xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav"><D:prop><D:getetag/><C:calendar-data/></D:prop><C:filter><C:comp-filter name="VCALENDAR"><C:comp-filter name="{name}">{time_range}</C:comp-filter></C:comp-filter></C:filter></C:calendar-query>"#
        );
        let (status, text, _) = self
            .send(
                Kind::Read,
                Method::from_bytes(b"REPORT").unwrap(),
                collection_href,
                XML,
                &[("Depth", "1")],
                Some(&body),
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
        Ok(responses
            .into_iter()
            .filter_map(|r| {
                let ical = r.prop(CALDAV, "calendar-data")?.text.clone();
                let etag = r
                    .prop(DAV, "getetag")
                    .map(|e| e.text.trim().to_string())
                    .unwrap_or_default();
                Some(RawItem {
                    href: href_path(&r.href),
                    etag,
                    ical,
                })
            })
            .collect())
    }

    /// One calendar object with its ETag.
    pub async fn get(&self, href: &str) -> Result<RawItem, ToolError> {
        let (status, ical, etag) = self
            .send(Kind::Read, Method::GET, href, XML, &[], None)
            .await?;
        if !status.is_success() {
            tracing::warn!(%status, "unexpected GET status from Stalwart");
            return Err(ToolError::Upstream);
        }
        Ok(RawItem {
            href: href.to_string(),
            etag: etag.unwrap_or_default(),
            ical,
        })
    }

    /// Stores a calendar object; returns its new ETag. A failed condition is
    /// `Conflict`.
    pub async fn put(
        &self,
        href: &str,
        ical: &str,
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
                ICALENDAR,
                &[condition],
                Some(ical),
            )
            .await?;
        match status {
            StatusCode::CREATED | StatusCode::NO_CONTENT | StatusCode::OK => match etag {
                Some(e) => Ok(e),
                None => Ok(self.get(href).await?.etag),
            },
            StatusCode::BAD_REQUEST | StatusCode::UNSUPPORTED_MEDIA_TYPE => Err(
                ToolError::InvalidArgument("Stalwart rejected the calendar data".into()),
            ),
            other => {
                tracing::warn!(status = %other, "unexpected PUT status from Stalwart");
                Err(ToolError::Upstream)
            }
        }
    }

    /// Deletes a calendar object if it still has `etag`.
    pub async fn delete(&self, href: &str, etag: &str) -> Result<(), ToolError> {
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

    async fn propfind(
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

    /// Sends a request; maps 401/403 to `UpstreamAuth`, 404 to `NotFound`,
    /// transport errors to `Upstream`. Retries when Stalwart refuses it for
    /// its per-account concurrency limit. Response bodies are never logged.
    #[allow(clippy::too_many_arguments)]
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
        let _permit = self
            .in_flight
            .acquire()
            .await
            .map_err(|_| ToolError::Upstream)?;
        let mut backoff = LIMIT_BACKOFF_MS.iter();
        loop {
            let mut req = self
                .http
                .request(method.clone(), url.clone())
                .basic_auth(&self.user, Some(self.password.expose()))
                .header("Content-Type", content_type);
            for (k, v) in headers {
                req = req.header(*k, *v);
            }
            if let Some(b) = body {
                req = req.body(b.to_string());
            }
            let resp = req.send().await.map_err(|e| {
                tracing::warn!(error = %e.without_url(), "Stalwart request failed");
                ToolError::Upstream
            })?;
            let status = resp.status();
            match status {
                StatusCode::FORBIDDEN if kind == Kind::Write => {
                    tracing::warn!(%status, "Stalwart refused a change");
                    return Err(ToolError::UpstreamForbidden);
                }
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                    tracing::warn!(%status, "Stalwart refused the app password");
                    return Err(ToolError::UpstreamAuth);
                }
                StatusCode::NOT_FOUND => return Err(ToolError::NotFound),
                StatusCode::PRECONDITION_FAILED if kind == Kind::Write => {
                    return Err(ToolError::Conflict);
                }
                _ => {}
            }
            let etag = resp
                .headers()
                .get(reqwest::header::ETAG)
                .and_then(|v| v.to_str().ok())
                .map(str::to_string);
            let text = resp.text().await.map_err(|_| ToolError::Upstream)?;
            if is_concurrency_limit(status, &text) {
                match backoff.next() {
                    Some(ms) => {
                        let jitter = rand::random::<u64>() % (ms / 2 + 1);
                        tokio::time::sleep(Duration::from_millis(ms + jitter)).await;
                        continue;
                    }
                    None => {
                        tracing::warn!("Stalwart concurrency limit still reached after retries");
                        return Err(ToolError::Upstream);
                    }
                }
            }
            return Ok((status, text, etag));
        }
    }
}

/// Stalwart's answer to a request over the account's concurrency limit:
/// 400 (or 429) with a JMAP `limit` problem naming `maxConcurrentRequests`.
fn is_concurrency_limit(status: StatusCode, body: &str) -> bool {
    (status == StatusCode::BAD_REQUEST || status == StatusCode::TOO_MANY_REQUESTS)
        && body.contains("maxConcurrentRequests")
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
