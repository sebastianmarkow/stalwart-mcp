//! iCalendar → compact JSON for tools: occurrences of events in a range, time
//! formatting, text properties.

use calcard::common::timezone::Tz;
use calcard::icalendar::dates::TimeOrDelta;
use calcard::icalendar::{
    ICalendar, ICalendarComponent, ICalendarComponentType, ICalendarParameterName,
    ICalendarParameterValue, ICalendarProperty, ICalendarStatus, ICalendarValue,
};
use chrono::{DateTime, NaiveDate, NaiveDateTime, SecondsFormat, TimeZone, Utc};

use crate::error::ToolError;

/// Upper bound of occurrences generated per calendar object (an unbounded
/// rule is expanded from its first occurrence).
const MAX_OCCURRENCES: usize = 50_000;

/// Characters of a description shown in lists.
pub const LIST_DESCRIPTION_CHARS: usize = 300;

/// A range bound: `YYYY-MM-DD`, local `YYYY-MM-DDTHH:MM[:SS]` (in `tz`), or
/// RFC 3339 with an offset.
pub fn parse_bound(s: &str, tz: chrono_tz::Tz) -> Result<DateTime<Utc>, ToolError> {
    let bad = || {
        ToolError::InvalidArgument(format!(
            "{s:?} is not a date (YYYY-MM-DD) or date-time (YYYY-MM-DDTHH:MM[:SS], optionally with an offset)"
        ))
    };
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Ok(dt.with_timezone(&Utc));
    }
    let naive = if let Ok(d) = NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        d.and_hms_opt(0, 0, 0).ok_or_else(bad)?
    } else {
        NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S")
            .or_else(|_| NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M"))
            .map_err(|_| bad())?
    };
    tz.from_local_datetime(&naive)
        .earliest()
        .map(|d| d.with_timezone(&Utc))
        .ok_or_else(bad)
}

pub fn parse_tz(name: Option<&str>, default: chrono_tz::Tz) -> Result<chrono_tz::Tz, ToolError> {
    match name {
        None => Ok(default),
        Some(n) => n
            .parse()
            .map_err(|_| ToolError::InvalidArgument(format!("{n:?} is not an IANA time zone"))),
    }
}

/// First `max` characters, with an ellipsis when cut.
pub fn cut(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", &text[..i]),
        None => text.to_string(),
    }
}

pub fn text(comp: &ICalendarComponent, prop: ICalendarProperty) -> Option<String> {
    comp.property(&prop)
        .and_then(|e| e.values.first())
        .and_then(|v| v.as_text())
        .map(str::to_string)
}

pub fn status(comp: &ICalendarComponent) -> Option<&'static str> {
    Some(match comp.status()? {
        ICalendarStatus::Tentative => "tentative",
        ICalendarStatus::Confirmed => "confirmed",
        ICalendarStatus::Cancelled => "cancelled",
        ICalendarStatus::NeedsAction => "needs-action",
        ICalendarStatus::Completed => "completed",
        ICalendarStatus::InProcess => "in-process",
        ICalendarStatus::Draft => "draft",
        ICalendarStatus::Final => "final",
        ICalendarStatus::Failed => "failed",
        ICalendarStatus::Pending => "pending",
    })
}

/// How a date-time property is anchored.
#[derive(Debug, Clone, PartialEq)]
pub enum Anchor {
    /// `VALUE=DATE`.
    AllDay,
    /// Local time without zone.
    Floating,
    /// With `TZID` (as written) or UTC (`"UTC"`).
    Zoned(String),
}

pub fn anchor(comp: &ICalendarComponent, prop: ICalendarProperty) -> Option<Anchor> {
    let entry = comp.property(&prop)?;
    let ICalendarValue::PartialDateTime(pdt) = entry.values.first()? else {
        return None;
    };
    if pdt.hour.is_none() {
        return Some(Anchor::AllDay);
    }
    let tzid = entry.params.iter().find_map(|p| match (&p.name, &p.value) {
        (ICalendarParameterName::Tzid, ICalendarParameterValue::Text(t)) => Some(t.clone()),
        _ => None,
    });
    Some(match tzid {
        Some(t) => Anchor::Zoned(t),
        None if pdt.tz_hour.is_some() => Anchor::Zoned("UTC".into()),
        None => Anchor::Floating,
    })
}

/// Formats an instant the way the anchor says: a date, a local time, or
/// RFC 3339 with the offset of the event's zone.
pub fn format_time(t: &DateTime<Tz>, anchor: &Anchor) -> String {
    match anchor {
        Anchor::AllDay => t.date_naive().format("%Y-%m-%d").to_string(),
        Anchor::Floating => t.naive_local().format("%Y-%m-%dT%H:%M:%S").to_string(),
        Anchor::Zoned(_) => t.fixed_offset().to_rfc3339_opts(SecondsFormat::Secs, true),
    }
}

pub fn time_zone_name(anchor: &Anchor) -> Option<String> {
    match anchor {
        Anchor::Zoned(t) => Some(t.clone()),
        _ => None,
    }
}

/// One occurrence of an event.
pub struct Occurrence<'a> {
    pub comp: &'a ICalendarComponent,
    pub start: DateTime<Tz>,
    pub end: DateTime<Tz>,
    pub anchor: Anchor,
    pub recurrence_id: Option<String>,
}

/// Occurrences of the events in `ical` that overlap `[from, to)`. Floating
/// and all-day times are read in `tz`.
pub fn event_occurrences<'a>(
    ical: &'a ICalendar,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    tz: chrono_tz::Tz,
) -> Vec<Occurrence<'a>> {
    let expanded = ical.expand_dates(tz, MAX_OCCURRENCES);
    let resolver = ical.build_tz_resolver().with_default(tz);
    let mut out = Vec::new();
    for ev in expanded.events {
        let Some(comp) = ical.component_by_id(ev.comp_id) else {
            continue;
        };
        if comp.component_type != ICalendarComponentType::VEvent {
            continue;
        }
        let start = ev.start;
        let end = match ev.end {
            TimeOrDelta::Time(t) => t,
            TimeOrDelta::Delta(d) => start + d,
        };
        let (s, e) = (start.with_timezone(&Utc), end.with_timezone(&Utc));
        let overlaps = if e > s {
            s < to && e > from
        } else {
            s >= from && s < to
        };
        if !overlaps {
            continue;
        }
        let anchor = anchor(comp, ICalendarProperty::Dtstart).unwrap_or(Anchor::Floating);
        let recurrence_id = if comp.is_recurrence_override() {
            recurrence_id(comp, &resolver)
        } else if comp.is_recurrent() {
            Some(format_time(&start, &anchor))
        } else {
            None
        };
        out.push(Occurrence {
            comp,
            start,
            end,
            anchor,
            recurrence_id,
        });
    }
    out
}

fn recurrence_id(
    comp: &ICalendarComponent,
    resolver: &calcard::icalendar::timezone::TzResolver<&str>,
) -> Option<String> {
    let entry = comp.property(&ICalendarProperty::RecurrenceId)?;
    let ICalendarValue::PartialDateTime(pdt) = entry.values.first()? else {
        return None;
    };
    let anchor = anchor(comp, ICalendarProperty::RecurrenceId)?;
    let tzid = match &anchor {
        Anchor::Zoned(t) if t != "UTC" => Some(t.as_str()),
        _ => None,
    };
    let t = pdt.to_date_time_with_tz(resolver.resolve_or_default(tzid))?;
    Some(format_time(&t, &anchor))
}

/// A date-time property of `comp` as an instant plus how it is anchored.
/// Floating and all-day values are read in `tz`.
pub fn prop_time(
    ical: &ICalendar,
    comp: &ICalendarComponent,
    prop: ICalendarProperty,
    tz: chrono_tz::Tz,
) -> Option<(DateTime<Tz>, Anchor)> {
    let entry = comp.property(&prop)?;
    let ICalendarValue::PartialDateTime(pdt) = entry.values.first()? else {
        return None;
    };
    let anchor = anchor(comp, prop)?;
    let resolver = ical.build_tz_resolver().with_default(tz);
    let tzid = match &anchor {
        Anchor::Zoned(t) if t != "UTC" => Some(t.as_str()),
        _ => None,
    };
    let t = if pdt.hour.is_none() {
        let mut full = (**pdt).clone();
        full.hour = Some(0);
        full.minute = Some(0);
        full.second = Some(0);
        full.to_date_time_with_tz(Tz::from(tz))?
    } else {
        pdt.to_date_time_with_tz(resolver.resolve_or_default(tzid))?
    };
    Some((t, anchor))
}

pub fn integer(comp: &ICalendarComponent, prop: ICalendarProperty) -> Option<i64> {
    comp.property(&prop)
        .and_then(|e| e.values.first())
        .and_then(|v| v.as_integer())
}

/// Parameters and value of a property as written in iCalendar (unfolded),
/// e.g. `RRULE` → `FREQ=WEEKLY;COUNT=5`, `ATTENDEE` → params `CN`,
/// `PARTSTAT` and value `mailto:...`.
pub fn content_line(entry: &calcard::icalendar::ICalendarEntry) -> (Vec<(String, String)>, String) {
    let mut line = String::new();
    let _ = entry.write_to(&mut line);
    let line = line.replace("\r\n ", "").replace("\r\n\t", "");
    let line = line.trim_end_matches(['\r', '\n']);
    // Split "NAME;P=V;P2=\"V:2\":value" at the first colon outside quotes.
    let mut in_quotes = false;
    let mut split = line.len();
    for (i, ch) in line.char_indices() {
        match ch {
            '"' => in_quotes = !in_quotes,
            ':' if !in_quotes => {
                split = i;
                break;
            }
            _ => {}
        }
    }
    let (head, value) = (&line[..split], line.get(split + 1..).unwrap_or(""));
    let mut params = Vec::new();
    let mut parts = Vec::new();
    let (mut start, mut quoted) = (0, false);
    for (i, ch) in head.char_indices() {
        match ch {
            '"' => quoted = !quoted,
            ';' if !quoted => {
                parts.push(&head[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&head[start..]);
    for p in parts.into_iter().skip(1) {
        if let Some((k, v)) = p.split_once('=') {
            params.push((k.to_ascii_uppercase(), v.trim_matches('"').to_string()));
        }
    }
    (params, value.to_string())
}

pub fn param<'a>(params: &'a [(String, String)], name: &str) -> Option<&'a str> {
    params
        .iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.as_str())
}

pub fn has_attendees(comp: &ICalendarComponent) -> bool {
    comp.has_property(&ICalendarProperty::Attendee)
}

pub fn parse(ical: &str) -> Option<ICalendar> {
    ICalendar::parse(ical).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_bound_forms() {
        let berlin = chrono_tz::Europe::Berlin;
        assert_eq!(
            parse_bound("2026-02-02", berlin).unwrap().to_rfc3339(),
            "2026-02-01T23:00:00+00:00"
        );
        assert_eq!(
            parse_bound("2026-07-01T10:00", berlin)
                .unwrap()
                .to_rfc3339(),
            "2026-07-01T08:00:00+00:00"
        );
        assert_eq!(
            parse_bound("2026-07-01T10:00:00Z", berlin)
                .unwrap()
                .to_rfc3339(),
            "2026-07-01T10:00:00+00:00"
        );
        assert!(parse_bound("tomorrow", berlin).is_err());
    }

    #[test]
    fn content_line_splits_params_and_value() {
        let cal = parse("BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:x\r\nATTENDEE;CN=\"Doe, Jane\";PARTSTAT=ACCEPTED:mailto:jane@example.com\r\nRRULE:FREQ=WEEKLY;COUNT=5\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n").unwrap();
        let comp = &cal.components[1];
        let (params, value) = content_line(comp.property(&ICalendarProperty::Attendee).unwrap());
        assert_eq!(param(&params, "CN"), Some("Doe, Jane"));
        assert_eq!(param(&params, "PARTSTAT"), Some("ACCEPTED"));
        assert_eq!(value, "mailto:jane@example.com");
        let (_, rrule) = content_line(comp.property(&ICalendarProperty::Rrule).unwrap());
        assert_eq!(rrule, "FREQ=WEEKLY;COUNT=5");
    }

    #[test]
    fn cut_adds_ellipsis_only_when_needed() {
        assert_eq!(cut("abc", 3), "abc");
        assert_eq!(cut("abcd", 3), "abc…");
        assert_eq!(cut("äöüß", 2), "äö…");
    }
}
