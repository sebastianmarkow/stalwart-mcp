//! iCalendar → compact JSON for tools: occurrences of events in a range, time
//! formatting, text properties.

use calcard::common::PartialDateTime;
use calcard::common::timezone::Tz;
use calcard::datecalc::error::{RRuleError, ValidationError};
use calcard::icalendar::dates::{CalendarErrorType, TimeOrDelta};
use calcard::icalendar::timezone::TzResolver;
use calcard::icalendar::{
    ICalendar, ICalendarComponent, ICalendarComponentType, ICalendarParameter,
    ICalendarParameterName, ICalendarParameterValue, ICalendarProperty, ICalendarStatus,
    ICalendarValue,
};
use chrono::{DateTime, Datelike, NaiveDate, NaiveDateTime, SecondsFormat, Timelike, Utc};
use std::borrow::Cow;

/// Upper bound of occurrences generated per calendar object. A rule is
/// expanded from its first occurrence, so an open-ended series far in the
/// past needs many; expansion starts small and grows until the range is
/// covered.
pub const MAX_OCCURRENCES: usize = 1 << 18;
const FIRST_EXPANSION: usize = 1024;

/// Characters of a description shown in lists.
pub const LIST_DESCRIPTION_CHARS: usize = 300;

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
    /// In UTC.
    Utc,
    /// With `TZID` (as written).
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
    let tzid = entry.params.iter().find_map(|p| match (&p.name, &p.value) {
        (ICalendarParameterName::Tzid, ICalendarParameterValue::Text(t)) => Some(t.as_str()),
        _ => None,
    });
    Some(Anchor::of(tzid, pdt))
}

impl Anchor {
    /// How a date-time value is anchored, given the `TZID` it is written
    /// with, if any.
    pub fn of(tzid: Option<&str>, value: &PartialDateTime) -> Anchor {
        match tzid {
            _ if value.hour.is_none() => Anchor::AllDay,
            Some("UTC") => Anchor::Utc,
            Some(t) => Anchor::Zoned(t.to_string()),
            None if value.tz_hour.is_some() => Anchor::Utc,
            None => Anchor::Floating,
        }
    }
}

/// Marks a `TZID` that the calendar's resolver cannot map to a zone.
fn classify(anchor: Anchor, resolver: &TzResolver<&str>) -> Anchor {
    match anchor {
        Anchor::Zoned(t) if resolver.resolve(&t).is_none() => Anchor::Unresolved(t),
        other => other,
    }
}

/// Formats an instant the way the anchor says: a date, a local time, or
/// RFC 3339 with the offset of the event's zone.
pub fn format_time(t: &DateTime<Tz>, anchor: &Anchor) -> String {
    match anchor {
        Anchor::AllDay => t.date_naive().format("%Y-%m-%d").to_string(),
        Anchor::Floating => t.naive_local().format("%Y-%m-%dT%H:%M:%S").to_string(),
        Anchor::Utc | Anchor::Zoned(_) => {
            t.fixed_offset().to_rfc3339_opts(SecondsFormat::Secs, true)
        }
        Anchor::Unresolved(_) => t.naive_local().format("%Y-%m-%dT%H:%M:%S").to_string(),
    }
}

pub fn time_zone_name(anchor: &Anchor) -> Option<String> {
    match anchor {
        Anchor::Utc => Some("UTC".to_string()),
        Anchor::Zoned(t) | Anchor::Unresolved(t) => Some(t.clone()),
        _ => None,
    }
}

/// The latest local time in `zone` at which a series with this `UNTIL` has an
/// occurrence. A date stands for its whole day.
pub fn until_local(until: &PartialDateTime, zone: Tz) -> Option<NaiveDateTime> {
    let t = until.to_date_time()?;
    if until.hour.is_none() {
        return t.date_time.date().and_hms_opt(23, 59, 59);
    }
    match t.offset {
        Some(_) => Some(
            t.to_date_time_with_tz(zone)?
                .with_timezone(&zone)
                .naive_local(),
        ),
        None => Some(t.date_time),
    }
}

/// A date-time without a zone, at most the last one iCalendar can write.
pub fn local_time(t: NaiveDateTime) -> PartialDateTime {
    let last = NaiveDate::from_ymd_opt(9999, 12, 31).and_then(|d| d.and_hms_opt(23, 59, 59));
    let t = last.map_or(t, |last| t.min(last));
    PartialDateTime {
        year: Some(t.year() as u16),
        month: Some(t.month() as u8),
        day: Some(t.day() as u8),
        hour: Some(t.hour() as u8),
        minute: Some(t.minute() as u8),
        second: Some(t.second() as u8),
        ..Default::default()
    }
}

/// `ical` the way calcard has to be given it. calcard expands a rule in
/// local time, but drops the `Z` of a date-time instead of converting it.
/// So an `UNTIL` in UTC is written here in the local time of its event, and
/// a start in UTC names UTC as its zone (else its occurrences would be read
/// in the default zone).
fn for_expansion<'a>(ical: &'a ICalendar, resolver: &TzResolver<&str>) -> Cow<'a, ICalendar> {
    let is_series = |c: &ICalendarComponent| {
        c.component_type == ICalendarComponentType::VEvent
            && c.has_property(&ICalendarProperty::Rrule)
    };
    if !ical.components.iter().any(is_series) {
        return Cow::Borrowed(ical);
    }
    let mut out = ical.clone();
    for comp in out.components.iter_mut().filter(|c| is_series(c)) {
        let start = anchor(comp, ICalendarProperty::Dtstart);
        let zone = match &start {
            Some(Anchor::Utc) => Tz::UTC,
            Some(Anchor::Zoned(t)) => resolver.resolve_or_default(Some(t)),
            _ => resolver.resolve_or_default(None),
        };
        for entry in &mut comp.entries {
            match (&entry.name, entry.values.first_mut()) {
                (ICalendarProperty::Dtstart, _) if start == Some(Anchor::Utc) => {
                    entry.params = vec![ICalendarParameter {
                        name: ICalendarParameterName::Tzid,
                        value: ICalendarParameterValue::Text("UTC".to_string()),
                    }];
                }
                // An all-day series ends on the date its UNTIL names.
                (ICalendarProperty::Rrule, Some(ICalendarValue::RecurrenceRule(rule)))
                    if start != Some(Anchor::AllDay) =>
                {
                    if let Some(until) = rule.until.as_ref().and_then(|u| until_local(u, zone)) {
                        rule.until = Some(local_time(until));
                    }
                }
                _ => {}
            }
        }
    }
    Cow::Owned(out)
}

/// One occurrence of an event.
pub struct Occurrence<'a> {
    pub comp: &'a ICalendarComponent,
    pub start: DateTime<Tz>,
    pub end: DateTime<Tz>,
    pub anchor: Anchor,
    pub recurrence_id: Option<String>,
}

/// Occurrences of the events in `ical` that overlap `[from, to)`, with a
/// cap on generated occurrences. Floating and all-day times are read in `tz`.
/// The flag is true when occurrences in the range may be missing: the cap cut
/// them, or a series could not be expanded.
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
    let source = for_expansion(ical, &resolver);
    let (expanded, mut incomplete) = loop {
        let e = source.expand_dates(tz, limit);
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
            && let Some(fixed) = crate::time::resolve_local(
                resolver.resolve_or_default(Some(t)),
                start.naive_local(),
            )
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
            Anchor::Utc => Some(Tz::UTC),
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
            // A series that ended before it began has no occurrences.
            if matches!(
                err.error,
                CalendarErrorType::RRule(RRuleError::ValidationError(
                    ValidationError::UntilBeforeStart { .. }
                ))
            ) {
                continue;
            }
            tracing::warn!(uid = ?comp.uid(), error = ?err.error, "recurring event could not be expanded");
            // A series is missing from its start on, a moved occurrence only
            // where it was moved to.
            incomplete |= prop_time(ical, comp, ICalendarProperty::Dtstart, tz)
                .is_none_or(|(start, _)| start < to && (comp.is_recurrent() || start >= from));
            continue;
        }
        let Some((start, anchor)) = prop_time(ical, comp, ICalendarProperty::Dtstart, tz) else {
            tracing::warn!(uid = ?comp.uid(), error = ?err.error, "event start could not be read");
            continue;
        };
        let end = prop_time(ical, comp, ICalendarProperty::Dtend, tz)
            .map(|(t, _)| t)
            .or_else(|| start.checked_add_signed(duration(comp)?))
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

/// The length an event is stored with (`DURATION`), if it has one in
/// place of an end.
pub fn duration(comp: &ICalendarComponent) -> Option<chrono::TimeDelta> {
    match comp
        .property(&ICalendarProperty::Duration)?
        .values
        .first()?
    {
        ICalendarValue::Duration(d) => d.to_time_delta(),
        _ => None,
    }
}

fn recurrence_id(
    comp: &ICalendarComponent,
    resolver: &TzResolver<&str>,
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
            Anchor::Zoned(t) => Some(t.as_str()),
            _ => None,
        };
        crate::time::resolve_local(resolver.resolve_or_default(tzid), dt.date_time)?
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
        crate::time::resolve_local(Tz::from(tz), full.to_date_time()?.date_time)?
    } else {
        let dt = pdt.to_date_time()?;
        if dt.offset.is_some() {
            dt.to_date_time_with_tz(Tz::from(tz))?
        } else {
            let tzid = match &anchor {
                Anchor::Zoned(t) => Some(t.as_str()),
                _ => None,
            };
            crate::time::resolve_local(resolver.resolve_or_default(tzid), dt.date_time)?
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

/// Whether a task is for a day and not for a time: its due date is a
/// date, or, where it has none, its start is.
pub fn task_is_all_day(comp: &ICalendarComponent) -> bool {
    anchor(comp, ICalendarProperty::Due).or_else(|| anchor(comp, ICalendarProperty::Dtstart))
        == Some(Anchor::AllDay)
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

    fn event_occurrences<'a>(
        ical: &'a ICalendar,
        from: DateTime<Utc>,
        to: DateTime<Utc>,
        tz: chrono_tz::Tz,
    ) -> (Vec<Occurrence<'a>>, bool) {
        event_occurrences_capped(ical, from, to, tz, MAX_OCCURRENCES)
    }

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

    /// A series with this `DTSTART` line and rule, and its starts from
    /// February to April 2027 with whether it was cut.
    fn series(dtstart: &str, rule: &str) -> (Vec<String>, bool) {
        let c = cal(&format!(
            "BEGIN:VEVENT\nUID:a\nDTSTAMP:20260101T000000Z\n{dtstart}\nRRULE:{rule}\nSUMMARY:x\nEND:VEVENT\n"
        ));
        let (occ, incomplete) = event_occurrences(
            &c,
            utc("2027-02-01T00:00:00Z"),
            utc("2027-04-01T00:00:00Z"),
            chrono_tz::Europe::Berlin,
        );
        let starts = occ
            .iter()
            .map(|o| format_time(&o.start, &o.anchor))
            .collect();
        (starts, incomplete)
    }

    /// `UNTIL` is an instant in UTC, and calcard compares it as if it were
    /// local time.
    #[test]
    fn a_series_ends_at_its_until_in_the_zone_of_the_event() {
        for (dtstart, rule, expected) in [
            // East of UTC the last occurrence was lost.
            (
                "DTSTART;TZID=Europe/Berlin:20270215T100000",
                "FREQ=WEEKLY;UNTIL=20270301T090000Z",
                &[
                    "2027-02-15T10:00:00+01:00",
                    "2027-02-22T10:00:00+01:00",
                    "2027-03-01T10:00:00+01:00",
                ][..],
            ),
            // Or all of them, where the end is on the first day.
            (
                "DTSTART;TZID=Asia/Tokyo:20270226T180000",
                "FREQ=DAILY;UNTIL=20270226T145959Z",
                &["2027-02-26T18:00:00+09:00"],
            ),
            // West of UTC there was one too many.
            (
                "DTSTART;TZID=America/Los_Angeles:20270228T060000",
                "FREQ=DAILY;UNTIL=20270302T075959Z",
                &["2027-02-28T06:00:00-08:00", "2027-03-01T06:00:00-08:00"],
            ),
            // A floating time is read in the server's zone, here Berlin.
            (
                "DTSTART:20270227T003000",
                "FREQ=DAILY;UNTIL=20270227T233000Z",
                &["2027-02-27T00:30:00", "2027-02-28T00:30:00"],
            ),
            (
                "DTSTART:20270227T100000Z",
                "FREQ=DAILY;UNTIL=20270228T100000Z",
                &["2027-02-27T10:00:00Z", "2027-02-28T10:00:00Z"],
            ),
        ] {
            let (starts, incomplete) = series(dtstart, rule);
            assert_eq!(starts, expected, "{dtstart} {rule}");
            assert!(!incomplete);
        }
    }

    /// calcard drops the `Z` of a start too: a series in UTC was read in the
    /// server's zone, an hour or more off, and its exceptions missed it.
    #[test]
    fn a_series_in_utc_keeps_its_time_whatever_the_servers_zone() {
        assert_eq!(
            series("DTSTART:20270227T100000Z", "FREQ=DAILY;COUNT=2").0,
            ["2027-02-27T10:00:00Z", "2027-02-28T10:00:00Z"]
        );
        assert_eq!(
            series(
                "DTSTART:20270227T100000Z\nEXDATE:20270228T100000Z",
                "FREQ=DAILY;COUNT=3"
            )
            .0,
            ["2027-02-27T10:00:00Z", "2027-03-01T10:00:00Z"]
        );
    }

    /// The two forms RFC 5545 does not allow, but apps write: a date counts
    /// until its day ends, and an all-day series ends on the date named.
    #[test]
    fn an_until_of_the_other_type_counts_by_its_day() {
        assert_eq!(
            series(
                "DTSTART;TZID=Europe/Berlin:20270227T100000",
                "FREQ=DAILY;UNTIL=20270228"
            )
            .0,
            ["2027-02-27T10:00:00+01:00", "2027-02-28T10:00:00+01:00"]
        );
        assert_eq!(
            series(
                "DTSTART;VALUE=DATE:20270227",
                "FREQ=DAILY;UNTIL=20270228T000000Z"
            )
            .0,
            ["2027-02-27", "2027-02-28"]
        );
    }

    #[test]
    fn a_series_that_ended_before_it_began_is_empty_and_complete() {
        assert_eq!(
            series(
                "DTSTART;TZID=Europe/Berlin:20270227T100000",
                "FREQ=DAILY;UNTIL=20270101T000000Z"
            ),
            (vec![], false)
        );
    }

    /// An occurrence moved into the hour a clock change repeats is one
    /// calcard cannot place. It is missing on that day only.
    #[test]
    fn a_moved_occurrence_that_cannot_be_placed_is_reported_for_its_day() {
        let c = cal(&format!(
            "{BERLIN_TZ}BEGIN:VEVENT\nUID:a\nDTSTAMP:20260101T000000Z\nDTSTART;TZID=Europe/Berlin:20261020T100000\nRRULE:FREQ=DAILY;COUNT=30\nSUMMARY:x\nEND:VEVENT\nBEGIN:VEVENT\nUID:a\nDTSTAMP:20260101T000000Z\nRECURRENCE-ID;TZID=Europe/Berlin:20261024T100000\nDTSTART;TZID=Europe/Berlin:20261025T023000\nSUMMARY:x\nEND:VEVENT\n"
        ));
        let incomplete =
            |from, to| event_occurrences(&c, utc(from), utc(to), chrono_tz::Europe::Berlin).1;
        assert!(incomplete("2026-10-24T22:00:00Z", "2026-10-25T23:00:00Z"));
        assert!(!incomplete("2026-10-26T00:00:00Z", "2026-10-28T00:00:00Z"));
    }

    /// A rule calcard cannot expand: the list has to say that something is
    /// missing, but not in a range before the series.
    #[test]
    fn a_series_that_cannot_be_expanded_is_reported() {
        let rule = "FREQ=MONTHLY;BYWEEKNO=9";
        assert_eq!(series("DTSTART:20270227T100000Z", rule), (vec![], true));
        assert_eq!(series("DTSTART:20270401T100000Z", rule), (vec![], false));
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
}
