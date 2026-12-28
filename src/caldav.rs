//! Calendars and task lists over CalDAV, for one account.

use std::sync::Arc;

use crate::config::StalwartConfig;
use crate::dav::xml::{CALDAV, DAV};
use crate::dav::{Dav, Service, href_path};
use crate::error::ToolError;
use crate::upstream::Forbidden;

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

// Named here by callers that build a client of their own, or use one.
pub use crate::dav::{Precondition, Query, RawItem, slots};
pub use crate::upstream::AuthLatch;

const CALENDARS: Service = Service {
    ns: CALDAV,
    well_known: "/.well-known/caldav",
    home_set: "calendar-home-set",
    data: "calendar-data",
    media_type: "text/calendar; charset=utf-8",
    ending: ".ics",
    noun: "calendar data",
    forbidden: Forbidden::RejectsLogin,
};

/// The calendars of an account. An event or a task is read and written as
/// any DAV object is (`Dav`).
pub struct CalDav {
    dav: Dav,
}

impl std::ops::Deref for CalDav {
    type Target = Dav;

    fn deref(&self) -> &Dav {
        &self.dav
    }
}

const PROPFIND_COLLECTIONS: &str = r#"<?xml version="1.0" encoding="utf-8"?><D:propfind xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav"><D:prop><D:resourcetype/><D:displayname/><C:supported-calendar-component-set/></D:prop></D:propfind>"#;

impl CalDav {
    /// Discovers the account's calendar home (`Dav::connect`).
    pub async fn connect_with(
        cfg: &StalwartConfig,
        latch: Arc<AuthLatch>,
        slots: Arc<tokio::sync::Semaphore>,
    ) -> Result<CalDav, ToolError> {
        let dav = Dav::connect(&CALENDARS, cfg, latch, slots).await?;
        Ok(CalDav { dav })
    }

    /// Calendars in the home. A collection without a component set holds
    /// everything (RFC 4791, 5.2.3).
    pub async fn collections(&self) -> Result<Vec<RawCollection>, ToolError> {
        let mut out = Vec::new();
        for r in self
            .propfind(self.home(), "1", PROPFIND_COLLECTIONS)
            .await?
        {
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
        self.matching(collection_href, comp, &filter).await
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
        self.matching(collection_href, comp, r#"<C:prop-filter name="RRULE"/>"#)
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
            let part = self.matching(collection_href, Comp::Task, filter).await?;
            all.truncated |= part.truncated;
            for item in part.items {
                if !all.items.iter().any(|i| i.href == item.href) {
                    all.items.push(item);
                }
            }
        }
        Ok(all)
    }

    async fn matching(
        &self,
        collection_href: &str,
        comp: Comp,
        filter: &str,
    ) -> Result<Query, ToolError> {
        let name = comp.ical_name();
        let body = format!(
            r#"<?xml version="1.0" encoding="utf-8"?><C:calendar-query xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav"><D:prop><D:getetag/><C:calendar-data/></D:prop><C:filter><C:comp-filter name="VCALENDAR"><C:comp-filter name="{name}">{filter}</C:comp-filter></C:comp-filter></C:filter></C:calendar-query>"#
        );
        self.report(collection_href, &body).await
    }
}
