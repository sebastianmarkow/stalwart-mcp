//! Thin CalDAV client for one account (Basic auth with an app password).

pub mod xml;

use reqwest::{Method, StatusCode};

use crate::config::StalwartConfig;
use crate::error::ToolError;
use crate::upstream::{Rules, Upstream};
use xml::{CALDAV, DAV, DavResponse};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Comp {
    Event,
    Task,
}

impl Comp {
    /// The iCalendar component: `VEVENT` or `VTODO`.
    pub fn ical_name(self) -> &'static str {
        match self {
            Comp::Event => "VEVENT",
            Comp::Task => "VTODO",
        }
    }

    /// `event` or `task`.
    pub fn name(self) -> &'static str {
        match self {
            Comp::Event => "event",
            Comp::Task => "task",
        }
    }

    /// `events` or `tasks`.
    pub fn plural(self) -> &'static str {
        match self {
            Comp::Event => "events",
            Comp::Task => "tasks",
        }
    }

    /// The other of the two.
    pub fn other(self) -> Comp {
        match self {
            Comp::Event => Comp::Task,
            Comp::Task => Comp::Event,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RawCollection {
    pub href: String,
    pub name: Option<String>,
    pub components: Vec<Comp>,
}

/// The items a REPORT returned, and whether Stalwart cut the result at its
/// `maxResults` limit (a response-level 507).
#[derive(Debug, Clone, Default)]
pub struct Query {
    pub items: Vec<RawItem>,
    pub truncated: bool,
}

/// Filters for `query_tasks`. Stalwart cuts what matches a query at its
/// `maxResults` limit, so tasks nobody asked for must not match: a list
/// with years of completed ones would fill the limit and hide the open
/// ones. A series matches by any of its components, so the caller still
/// checks the status of what comes back.
///
/// A text filter matches only a task that has the property, so open tasks
/// take two queries: no status at all, or one that is not an end.
pub const OPEN_TASKS: &[&str] = &[
    r#"<C:prop-filter name="STATUS"><C:is-not-defined/></C:prop-filter>"#,
    r#"<C:prop-filter name="STATUS"><C:text-match negate-condition="yes">COMPLETED</C:text-match></C:prop-filter><C:prop-filter name="STATUS"><C:text-match negate-condition="yes">CANCELLED</C:text-match></C:prop-filter>"#,
];
pub const COMPLETED_TASKS: &[&str] =
    &[r#"<C:prop-filter name="STATUS"><C:text-match>COMPLETED</C:text-match></C:prop-filter>"#];
pub const ALL_TASKS: &[&str] = &[""];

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

// Named here by callers that build a client with a latch of their own.
pub use crate::upstream::AuthLatch;

pub struct CalDav {
    upstream: Upstream,
    base: url::Url,
    home: String,
}

const PROPFIND_PRINCIPAL: &str = r#"<?xml version="1.0" encoding="utf-8"?><D:propfind xmlns:D="DAV:"><D:prop><D:current-user-principal/></D:prop></D:propfind>"#;
const PROPFIND_HOME_SET: &str = r#"<?xml version="1.0" encoding="utf-8"?><D:propfind xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav"><D:prop><C:calendar-home-set/></D:prop></D:propfind>"#;
const PROPFIND_COLLECTIONS: &str = r#"<?xml version="1.0" encoding="utf-8"?><D:propfind xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav"><D:prop><D:resourcetype/><D:displayname/><C:supported-calendar-component-set/></D:prop></D:propfind>"#;

/// The path part of an href, which may be an absolute URL.
fn href_path(href: &str) -> String {
    match url::Url::parse(href) {
        Ok(u) => u.path().to_string(),
        Err(_) => href.to_string(),
    }
}

impl CalDav {
    /// Discovers the account's calendar home. The latch is shared with
    /// the caller: while it is tripped no request is sent.
    pub async fn connect_with(
        cfg: &StalwartConfig,
        latch: std::sync::Arc<AuthLatch>,
    ) -> Result<CalDav, ToolError> {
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
        let slots = std::sync::Arc::new(tokio::sync::Semaphore::new(MAX_IN_FLIGHT));
        let mut dav = CalDav {
            upstream: Upstream::new(cfg, latch, slots, redirects)?,
            base: cfg.url.clone(),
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
                components,
            });
        }
        Ok(out)
    }

    /// `calendar-query` REPORT on one collection for the events or tasks in a
    /// time range (UTC). Returns each matching resource in full.
    pub async fn query(
        &self,
        collection_href: &str,
        comp: Comp,
        (start, end): (chrono::DateTime<chrono::Utc>, chrono::DateTime<chrono::Utc>),
    ) -> Result<Query, ToolError> {
        let filter = format!(
            r#"<C:time-range start="{}" end="{}"/>"#,
            start.format("%Y%m%dT%H%M%SZ"),
            end.format("%Y%m%dT%H%M%SZ")
        );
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
    ) -> Result<Query, ToolError> {
        self.report(collection_href, comp, r#"<C:prop-filter name="RRULE"/>"#)
            .await
    }

    /// The tasks of a collection that match one of `filters`
    /// (`OPEN_TASKS`, `COMPLETED_TASKS` or `ALL_TASKS`), each once.
    pub async fn query_tasks(
        &self,
        collection_href: &str,
        filters: &[&str],
    ) -> Result<Query, ToolError> {
        let mut all = Query::default();
        for filter in filters {
            let part = self.report(collection_href, Comp::Task, filter).await?;
            all.truncated |= part.truncated;
            for item in part.items {
                if !all.items.iter().any(|i| i.href == item.href) {
                    all.items.push(item);
                }
            }
        }
        Ok(all)
    }

    async fn report(
        &self,
        collection_href: &str,
        comp: Comp,
        filter: &str,
    ) -> Result<Query, ToolError> {
        let name = comp.ical_name();
        let body = format!(
            r#"<?xml version="1.0" encoding="utf-8"?><C:calendar-query xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav"><D:prop><D:getetag/><C:calendar-data/></D:prop><C:filter><C:comp-filter name="VCALENDAR"><C:comp-filter name="{name}">{filter}</C:comp-filter></C:comp-filter></C:filter></C:calendar-query>"#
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
        let truncated = responses.iter().any(|r| r.status == Some(507));
        if truncated {
            tracing::warn!("Stalwart cut a calendar query at its maxResults limit");
        }
        let items = responses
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
            .collect();
        Ok(Query { items, truncated })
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
            StatusCode::BAD_REQUEST | StatusCode::UNSUPPORTED_MEDIA_TYPE => {
                Err(ToolError::invalid("Stalwart rejected the calendar data"))
            }
            other => {
                tracing::warn!(status = %other, "unexpected PUT status from Stalwart");
                Err(ToolError::Upstream)
            }
        }
    }

    /// Deletes a calendar object if it still has `etag`.
    pub async fn delete(&self, href: &str, etag: &str) -> Result<(), ToolError> {
        // DELETE on a collection would remove a whole calendar.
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
            // On a read a 403 is about the app password; on a write it is
            // about the change.
            forbidden_rejects_login: kind == Kind::Read,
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
            StatusCode::NOT_FOUND | StatusCode::CONFLICT => Err(ToolError::NotFound),
            StatusCode::INSUFFICIENT_STORAGE if kind == Kind::Write => {
                Err(ToolError::invalid("the account is over its storage quota"))
            }
            _ => Ok((status, answer.body, answer.etag)),
        }
    }
}
