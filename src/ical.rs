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

/// Upper bound of occurrences generated per calendar object. A rule is
/// expanded from its first occurrence, so an open-ended series far in the
/// past needs many; expansion starts small and grows until the range is
/// covered.
pub const MAX_OCCURRENCES: usize = 1 << 18;
const FIRST_EXPANSION: usize = 1024;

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
    use chrono::Datelike;
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        if !(1..=9999).contains(&dt.year()) {
            return Err(bad());
        }
        return Ok(dt.with_timezone(&Utc));
    }
    let naive = if let Ok(d) = NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        if !(1..=9999).contains(&d.year()) {
            return Err(bad());
        }
        d.and_hms_opt(0, 0, 0).ok_or_else(bad)?
    } else {
        let t = NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S")
            .or_else(|_| NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M"))
            .map_err(|_| bad())?;
        if !(1..=9999).contains(&t.year()) {
            return Err(bad());
        }
        t
    };
    resolve_local(Tz::from(tz), naive)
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

/// The text of a property as the read tools show it: without invisible
/// characters (other people write invitations).
pub fn text(comp: &ICalendarComponent, prop: ICalendarProperty) -> Option<String> {
    comp.property(&prop)
        .and_then(|e| e.values.first())
        .and_then(|v| v.as_text())
        .map(crate::text::strip_invisible)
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
    /// With a `TZID` that neither names a known zone nor is recognised from
    /// its `VTIMEZONE`: only the local wall time is known.
    Unresolved(String),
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

/// A local time in `zone`: the earlier offset in a fold, shifted forward
/// across a gap (RFC 5545, 3.3.5).
pub fn resolve_local(zone: Tz, local: NaiveDateTime) -> Option<DateTime<Tz>> {
    use chrono::offset::LocalResult;
    match zone.from_local_datetime(&local) {
        LocalResult::Single(t) => Some(t),
        LocalResult::Ambiguous(earlier, _) => Some(earlier),
        // In a gap, use the offset in force before it: resolve an earlier
        // local time that exists and move forward by the same amount.
        LocalResult::None => (1..=4).find_map(|step| {
            let back = chrono::TimeDelta::minutes(30 * step);
            zone.from_local_datetime(&(local - back))
                .earliest()
                .map(|t| t + back)
        }),
    }
}

/// Marks a `TZID` that the calendar's resolver cannot map to a zone.
fn classify(anchor: Anchor, resolver: &calcard::icalendar::timezone::TzResolver<&str>) -> Anchor {
    match anchor {
        Anchor::Zoned(t) if t != "UTC" && resolver.resolve(&t).is_none() => Anchor::Unresolved(t),
        other => other,
    }
}

/// Formats an instant the way the anchor says: a date, a local time, or
/// RFC 3339 with the offset of the event's zone.
pub fn format_time(t: &DateTime<Tz>, anchor: &Anchor) -> String {
    match anchor {
        Anchor::AllDay => t.date_naive().format("%Y-%m-%d").to_string(),
        Anchor::Floating => t.naive_local().format("%Y-%m-%dT%H:%M:%S").to_string(),
        Anchor::Zoned(_) => t.fixed_offset().to_rfc3339_opts(SecondsFormat::Secs, true),
        Anchor::Unresolved(_) => t.naive_local().format("%Y-%m-%dT%H:%M:%S").to_string(),
    }
}

pub fn time_zone_name(anchor: &Anchor) -> Option<String> {
    match anchor {
        Anchor::Zoned(t) | Anchor::Unresolved(t) => Some(t.clone()),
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
) -> (Vec<Occurrence<'a>>, bool) {
    event_occurrences_capped(ical, from, to, tz, MAX_OCCURRENCES)
}

/// As `event_occurrences` with an explicit cap on generated occurrences.
/// The flag is true when the cap may have cut occurrences in the range.
pub fn event_occurrences_capped<'a>(
    ical: &'a ICalendar,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
    tz: chrono_tz::Tz,
    cap: usize,
) -> (Vec<Occurrence<'a>>, bool) {
    let resolver = ical.build_tz_resolver().with_default(tz);
    let is_event = |c: &ICalendarComponent| c.component_type == ICalendarComponentType::VEvent;

    // calcard's limit counts rule iterations, each of which yields an
    // occurrence or hits an EXDATE. Grow it until a recurring series has
    // passed `to` or every series ended below the limit.
    let exdates: usize = ical
        .components
        .iter()
        .flat_map(|c| c.properties(&ICalendarProperty::Exdate))
        .map(|e| e.values.len())
        .sum();
    let mut limit = FIRST_EXPANSION.min(cap);
    let (expanded, incomplete) = loop {
        let e = ical.expand_dates(tz, limit);
        let maybe_cut = e.events.len() + exdates >= limit;
        let passed_range = e.events.iter().any(|ev| {
            ical.component_by_id(ev.comp_id)
                .is_some_and(|c| c.is_recurrent())
                && ev.start.with_timezone(&Utc) >= to
        });
        if !maybe_cut || passed_range {
            break (e, false);
        }
        if limit >= cap {
            break (e, true);
        }
        limit = (limit * 4).min(cap);
    };
    if incomplete {
        tracing::warn!(uid = ?ical.uids().next(), "recurrence expansion cut at the occurrence cap");
    }

    let mut out = Vec::new();
    let mut push =
        |comp: &'a ICalendarComponent, start: DateTime<Tz>, end: DateTime<Tz>, anchor: Anchor| {
            let (s, e) = (start.with_timezone(&Utc), end.with_timezone(&Utc));
            let overlaps = if e > s {
                s < to && e > from
            } else {
                s >= from && s < to
            };
            if !overlaps {
                return;
            }
            let recurrence_id = if comp.is_recurrence_override() {
                recurrence_id(comp, &resolver, tz)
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
        };

    for ev in expanded.events {
        let Some(comp) = ical.component_by_id(ev.comp_id).filter(|c| is_event(c)) else {
            continue;
        };
        let anchor = classify(
            anchor(comp, ICalendarProperty::Dtstart).unwrap_or(Anchor::Floating),
            &resolver,
        );
        let mut start = ev.start;
        // An absurd DURATION must not overflow (it would abort the call).
        let Some(mut end) = (match ev.end {
            TimeOrDelta::Time(t) => Some(t),
            TimeOrDelta::Delta(d) => start.checked_add_signed(d),
        }) else {
            continue;
        };
        // A generated occurrence in a DST gap or fold comes back floating.
        if start.timezone().is_floating()
            && let Anchor::Zoned(t) = &anchor
            && t != "UTC"
            && let Some(fixed) =
                resolve_local(resolver.resolve_or_default(Some(t)), start.naive_local())
        {
            let length = end.naive_local() - start.naive_local();
            let Some(moved_end) = fixed.checked_add_signed(length) else {
                continue;
            };
            start = fixed;
            end = moved_end;
        }
        // RFC 5545: a timed event without DTEND or DURATION has no length.
        if anchor != Anchor::AllDay
            && !comp.has_property(&ICalendarProperty::Dtend)
            && !comp.has_property(&ICalendarProperty::Duration)
        {
            end = start;
        }
        // Present the instant in the event's own zone (calcard may hand back
        // generated occurrences in the default zone).
        let own_zone = match &anchor {
            Anchor::Zoned(t) if t == "UTC" => Some(Tz::UTC),
            Anchor::Zoned(t) => resolver.resolve(t),
            _ => None,
        };
        if let Some(zone) = own_zone {
            start = start.with_timezone(&zone);
            end = end.with_timezone(&zone);
        }
        push(comp, start, end, anchor);
    }

    // Single events calcard could not place (a DST gap or fold).
    for err in expanded.errors {
        let Some(comp) = ical.component_by_id(err.comp_id).filter(|c| is_event(c)) else {
            continue;
        };
        if comp.is_recurrent_or_override() {
            tracing::warn!(uid = ?comp.uid(), error = ?err.error, "recurring event could not be expanded");
            continue;
        }
        let Some((start, anchor)) = prop_time(ical, comp, ICalendarProperty::Dtstart, tz) else {
            tracing::warn!(uid = ?comp.uid(), error = ?err.error, "event start could not be read");
            continue;
        };
        let end = prop_time(ical, comp, ICalendarProperty::Dtend, tz)
            .map(|(t, _)| t)
            .or_else(|| {
                comp.property(&ICalendarProperty::Duration)
                    .and_then(|e| e.values.first())
                    .and_then(|v| match v {
                        ICalendarValue::Duration(d) => d.to_time_delta(),
                        _ => None,
                    })
                    .and_then(|d| start.checked_add_signed(d))
            })
            .or(if anchor == Anchor::AllDay {
                start.checked_add_signed(chrono::TimeDelta::days(1))
            } else {
                Some(start)
            });
        let Some(end) = end else {
            continue;
        };
        push(comp, start, end, anchor);
    }
    (out, incomplete)
}

fn recurrence_id(
    comp: &ICalendarComponent,
    resolver: &calcard::icalendar::timezone::TzResolver<&str>,
    tz: chrono_tz::Tz,
) -> Option<String> {
    let entry = comp.property(&ICalendarProperty::RecurrenceId)?;
    let ICalendarValue::PartialDateTime(pdt) = entry.values.first()? else {
        return None;
    };
    let anchor = classify(anchor(comp, ICalendarProperty::RecurrenceId)?, resolver);
    let dt = pdt.to_date_time()?;
    let t = if dt.offset.is_some() {
        dt.to_date_time_with_tz(Tz::from(tz))?
    } else {
        let tzid = match &anchor {
            Anchor::Zoned(t) if t != "UTC" => Some(t.as_str()),
            _ => None,
        };
        resolve_local(resolver.resolve_or_default(tzid), dt.date_time)?
    };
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
    let resolver = ical.build_tz_resolver().with_default(tz);
    let anchor = classify(anchor(comp, prop)?, &resolver);
    let t = if pdt.hour.is_none() {
        let mut full = (**pdt).clone();
        full.hour = Some(0);
        full.minute = Some(0);
        full.second = Some(0);
        resolve_local(Tz::from(tz), full.to_date_time()?.date_time)?
    } else {
        let dt = pdt.to_date_time()?;
        if dt.offset.is_some() {
            dt.to_date_time_with_tz(Tz::from(tz))?
        } else {
            let tzid = match &anchor {
                Anchor::Zoned(t) if t != "UTC" => Some(t.as_str()),
                _ => None,
            };
            resolve_local(resolver.resolve_or_default(tzid), dt.date_time)?
        }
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
    fn text_drops_invisible_characters() {
        let ics = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:x\r\n\
                   SUMMARY:Lun\u{200B}ch\u{E0049}\u{E0047}\r\nLOCATION:\u{FEFF}Cafe\r\n\
                   END:VEVENT\r\nEND:VCALENDAR\r\n";
        let cal = parse(ics).unwrap();
        let comp = cal
            .components
            .iter()
            .find(|c| c.component_type == ICalendarComponentType::VEvent)
            .unwrap();
        assert_eq!(
            text(comp, ICalendarProperty::Summary).as_deref(),
            Some("Lunch")
        );
        assert_eq!(
            text(comp, ICalendarProperty::Location).as_deref(),
            Some("Cafe")
        );
    }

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
        // 02:30 does not exist in Berlin on 2027-03-28: read as 03:30 CEST.
        assert_eq!(
            parse_bound("2027-03-28T02:30", berlin)
                .unwrap()
                .to_rfc3339(),
            "2027-03-28T01:30:00+00:00"
        );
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
    fn cal(body: &str) -> ICalendar {
        let text = format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//t//EN\r\n{}END:VCALENDAR\r\n",
            body.replace('\n', "\r\n")
        );
        parse(&text).expect("parse")
    }

    const BERLIN_TZ: &str = "BEGIN:VTIMEZONE\nTZID:Europe/Berlin\nBEGIN:STANDARD\nDTSTART:19701025T030000\nRRULE:FREQ=YEARLY;BYMONTH=10;BYDAY=-1SU\nTZOFFSETFROM:+0200\nTZOFFSETTO:+0100\nEND:STANDARD\nBEGIN:DAYLIGHT\nDTSTART:19700329T020000\nRRULE:FREQ=YEARLY;BYMONTH=3;BYDAY=-1SU\nTZOFFSETFROM:+0100\nTZOFFSETTO:+0200\nEND:DAYLIGHT\nEND:VTIMEZONE\n";

    fn utc(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    fn starts(ical: &ICalendar, from: &str, to: &str, tz: chrono_tz::Tz) -> Vec<String> {
        event_occurrences(ical, utc(from), utc(to), tz)
            .0
            .iter()
            .map(|o| format_time(&o.start, &o.anchor))
            .collect()
    }

    #[test]
    fn unresolved_tzid_is_not_read_in_caller_zone() {
        let c = cal(&format!(
            "{}BEGIN:VEVENT\nUID:a\nDTSTAMP:20260101T000000Z\nDTSTART;TZID=Customized Time Zone:20260520T140000\nDTEND;TZID=Customized Time Zone:20260520T150000\nSUMMARY:x\nEND:VEVENT\n",
            BERLIN_TZ.replace("Europe/Berlin", "Customized Time Zone")
        ));
        let occ = event_occurrences(
            &c,
            utc("2026-05-20T00:00:00Z"),
            utc("2026-05-21T00:00:00Z"),
            chrono_tz::America::New_York,
        )
        .0;
        assert_eq!(occ.len(), 1);
        assert_eq!(
            occ[0].anchor,
            Anchor::Unresolved("Customized Time Zone".into())
        );
        assert_eq!(
            format_time(&occ[0].start, &occ[0].anchor),
            "2026-05-20T14:00:00",
            "wall time without a claimed offset"
        );
        assert_eq!(
            time_zone_name(&occ[0].anchor).as_deref(),
            Some("Customized Time Zone")
        );
    }

    #[test]
    fn dst_fold_single_event_kept_at_earlier_offset() {
        let c = cal(&format!(
            "{BERLIN_TZ}BEGIN:VEVENT\nUID:a\nDTSTAMP:20260101T000000Z\nDTSTART;TZID=Europe/Berlin:20261025T023000\nDTEND;TZID=Europe/Berlin:20261025T040000\nSUMMARY:x\nEND:VEVENT\n"
        ));
        assert_eq!(
            starts(
                &c,
                "2026-10-24T00:00:00Z",
                "2026-10-26T00:00:00Z",
                chrono_tz::UTC
            ),
            ["2026-10-25T02:30:00+02:00"]
        );
    }

    #[test]
    fn dst_gap_single_event_shifted_forward() {
        let c = cal(&format!(
            "{BERLIN_TZ}BEGIN:VEVENT\nUID:a\nDTSTAMP:20260101T000000Z\nDTSTART;TZID=Europe/Berlin:20260329T023000\nDTEND;TZID=Europe/Berlin:20260329T040000\nSUMMARY:x\nEND:VEVENT\n"
        ));
        assert_eq!(
            starts(
                &c,
                "2026-03-28T00:00:00Z",
                "2026-03-30T00:00:00Z",
                chrono_tz::UTC
            ),
            ["2026-03-29T03:30:00+02:00"]
        );
    }

    #[test]
    fn daily_series_across_fold_keeps_zone_offset() {
        let c = cal(&format!(
            "{BERLIN_TZ}BEGIN:VEVENT\nUID:a\nDTSTAMP:20260101T000000Z\nDTSTART;TZID=Europe/Berlin:20261024T023000\nDTEND;TZID=Europe/Berlin:20261024T030000\nRRULE:FREQ=DAILY;COUNT=3\nSUMMARY:x\nEND:VEVENT\n"
        ));
        assert_eq!(
            starts(
                &c,
                "2026-10-23T00:00:00Z",
                "2026-10-28T00:00:00Z",
                chrono_tz::UTC
            ),
            [
                "2026-10-24T02:30:00+02:00",
                "2026-10-25T02:30:00+02:00",
                "2026-10-26T02:30:00+01:00"
            ]
        );
    }

    #[test]
    fn task_due_in_dst_gap_is_not_lost() {
        let c = cal(&format!(
            "{BERLIN_TZ}BEGIN:VTODO\nUID:t\nDTSTAMP:20260101T000000Z\nDUE;TZID=Europe/Berlin:20260329T023000\nSUMMARY:x\nEND:VTODO\n"
        ));
        let comp = c
            .components
            .iter()
            .find(|c| c.component_type == ICalendarComponentType::VTodo)
            .unwrap();
        let (t, a) = prop_time(&c, comp, ICalendarProperty::Due, chrono_tz::UTC).expect("due");
        assert_eq!(format_time(&t, &a), "2026-03-29T03:30:00+02:00");
    }

    #[test]
    fn timed_event_without_end_is_zero_length() {
        let c = cal(
            "BEGIN:VEVENT\nUID:a\nDTSTAMP:20260101T000000Z\nDTSTART:20260601T100000Z\nSUMMARY:x\nEND:VEVENT\n",
        );
        let occ = event_occurrences(
            &c,
            utc("2026-06-01T09:00:00Z"),
            utc("2026-06-01T11:00:00Z"),
            chrono_tz::UTC,
        )
        .0;
        assert_eq!(occ.len(), 1);
        assert_eq!(occ[0].end, occ[0].start);
        assert!(
            event_occurrences(
                &c,
                utc("2026-06-01T15:00:00Z"),
                utc("2026-06-01T16:00:00Z"),
                chrono_tz::UTC
            )
            .0
            .is_empty()
        );
    }

    #[test]
    fn hourly_series_from_2020_found_in_2026() {
        let c = cal(
            "BEGIN:VEVENT\nUID:a\nDTSTAMP:20200101T000000Z\nDTSTART:20200101T000000Z\nDTEND:20200101T001500Z\nRRULE:FREQ=HOURLY\nSUMMARY:x\nEND:VEVENT\n",
        );
        let (occ, incomplete) = event_occurrences(
            &c,
            utc("2026-06-01T00:00:00Z"),
            utc("2026-06-02T00:00:00Z"),
            chrono_tz::UTC,
        );
        assert_eq!(occ.len(), 24);
        assert!(!incomplete);
    }

    #[test]
    fn capped_expansion_is_reported() {
        let c = cal(
            "BEGIN:VEVENT\nUID:a\nDTSTAMP:20200101T000000Z\nDTSTART:20200101T000000Z\nDTEND:20200101T000100Z\nRRULE:FREQ=MINUTELY\nSUMMARY:x\nEND:VEVENT\n",
        );
        let (occ, incomplete) = event_occurrences_capped(
            &c,
            utc("2026-06-01T00:00:00Z"),
            utc("2026-06-01T00:10:00Z"),
            chrono_tz::UTC,
            4096,
        );
        assert!(occ.is_empty());
        assert!(incomplete, "a cut expansion must be reported");
    }
    #[test]
    fn absurd_duration_does_not_panic() {
        let c = cal(
            "BEGIN:VEVENT\nUID:a\nDTSTAMP:20260101T000000Z\nDTSTART:20260101T000000Z\nDURATION:P999999999W\nRRULE:FREQ=DAILY\nSUMMARY:x\nEND:VEVENT\n",
        );
        let _ = event_occurrences(
            &c,
            utc("2026-06-01T00:00:00Z"),
            utc("2026-06-02T00:00:00Z"),
            chrono_tz::UTC,
        );
    }

    #[test]
    fn parse_bound_rejects_years_outside_1_to_9999() {
        for s in [
            "-262143-01-01",
            "0000-01-01",
            "+262142-12-31",
            "10000-01-01",
        ] {
            assert!(
                parse_bound(s, chrono_tz::America::Los_Angeles).is_err(),
                "{s}"
            );
        }
    }
}
