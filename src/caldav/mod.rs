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

pub struct CalDav {
    http: reqwest::Client,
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

    async fn propfind(
        &self,
        path: &str,
        depth: &str,
        body: &str,
    ) -> Result<Vec<DavResponse>, ToolError> {
        let (status, text) = self
            .send(
                Method::from_bytes(b"PROPFIND").unwrap(),
                path,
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
    /// transport errors to `Upstream`. Response bodies are never logged.
    async fn send(
        &self,
        method: Method,
        path: &str,
        headers: &[(&str, &str)],
        body: Option<&str>,
    ) -> Result<(StatusCode, String), ToolError> {
        let url = self.base.join(path).map_err(|_| ToolError::InvalidId)?;
        let mut req = self
            .http
            .request(method, url)
            .basic_auth(&self.user, Some(self.password.expose()))
            .header("Content-Type", "application/xml; charset=utf-8");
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
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
                tracing::warn!(%status, "Stalwart refused the app password");
                Err(ToolError::UpstreamAuth)
            }
            StatusCode::NOT_FOUND => Err(ToolError::NotFound),
            _ => Ok((status, resp.text().await.map_err(|_| ToolError::Upstream)?)),
        }
    }
}
