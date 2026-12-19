//! Writing iCalendar: new events and tasks, and in-place patches of stored
//! objects that keep everything the tools do not change.

use calcard::icalendar::{ICalendar, ICalendarProperty, ICalendarValue};
use chrono::{DateTime, NaiveDate, NaiveDateTime, TimeDelta, Utc};

use crate::error::ToolError;
use crate::ical;

/// Product id written into objects this server creates.
const PRODID: &str = "-//stalwart-mcp//EN";
/// Length of a timed event given only a start.
const DEFAULT_EVENT_MINUTES: i64 = 60;

fn invalid(msg: impl Into<String>) -> ToolError {
    ToolError::InvalidArgument(msg.into())
}

/// A start, end or due value: a date (all-day) or a local time in the item's
/// zone.
#[derive(Debug, Clone, Copy, PartialEq)]
enum When {
    Date(NaiveDate),
    Local(NaiveDateTime),
}

/// `YYYY-MM-DD`, a local date-time read in `tz`, or RFC 3339 with an offset
/// converted into `tz`.
fn parse_when(s: &str, tz: chrono_tz::Tz) -> Result<When, ToolError> {
    if let Ok(d) = NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        return Ok(When::Date(d));
    }
    let instant = ical::parse_bound(s, tz)?;
    Ok(When::Local(instant.with_timezone(&tz).naive_local()))
}

/// A content line for a date-time property in `tz`.
fn when_line(name: &str, when: When, tz: chrono_tz::Tz) -> String {
    match when {
        When::Date(d) => format!("{name};VALUE=DATE:{}", d.format("%Y%m%d")),
        When::Local(t) if tz == chrono_tz::UTC => format!("{name}:{}Z", t.format("%Y%m%dT%H%M%S")),
        When::Local(t) => format!("{name};TZID={}:{}", tz.name(), t.format("%Y%m%dT%H%M%S")),
    }
}

fn stamp(t: DateTime<Utc>) -> String {
    t.format("%Y%m%dT%H%M%SZ").to_string()
}

/// TEXT value escaping (RFC 5545, 3.3.11).
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            ';' => out.push_str("\\;"),
            ',' => out.push_str("\\,"),
            '\n' => out.push_str("\\n"),
            '\r' => {}
            c => out.push(c),
        }
    }
    out
}

fn new_uid() -> String {
    let bytes: [u8; 16] = rand::random();
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("{hex}@stalwart-mcp")
}

/// Checks a recurrence rule by letting `calcard` parse it; returns it as
/// `calcard` writes it.
fn checked_rrule(rule: &str) -> Result<String, ToolError> {
    let bad = || {
        invalid(format!(
            "{rule:?} is not a valid RRULE (e.g. FREQ=WEEKLY;BYDAY=MO)"
        ))
    };
    if rule.contains(['\r', '\n']) || rule.trim().is_empty() {
        return Err(bad());
    }
    let text = format!(
        "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:x\r\nRRULE:{rule}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
    );
    let cal = ICalendar::parse(&text).map_err(|_| bad())?;
    let entry = cal
        .components
        .iter()
        .find_map(|c| c.property(&ICalendarProperty::Rrule))
        .ok_or_else(bad)?;
    match entry.values.first() {
        Some(ICalendarValue::RecurrenceRule(r)) => Ok(r.to_string()),
        _ => Err(bad()),
    }
}

fn valarm(minutes: u32, description: &str) -> String {
    format!(
        "BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT{minutes}M\r\nDESCRIPTION:{}\r\nEND:VALARM\r\n",
        escape(description)
    )
}

/// Parses generated text, adds a `VTIMEZONE` for every zone it names, and
/// serialises it as `calcard` does for stored objects.
fn finish(text: &str) -> Result<String, ToolError> {
    let mut cal = ICalendar::parse(text).map_err(|_| ToolError::Upstream)?;
    cal.add_missing_timezones();
    Ok(cal.to_string())
}

fn required_summary(summary: &Option<String>) -> Result<&str, ToolError> {
    summary
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| invalid("summary is required"))
}

/// Fields of an event. In a patch an absent (or null) field is left alone;
/// fields are removed only when named in `clear`.
#[derive(Debug, Default, Clone)]
pub struct EventInput {
    pub summary: Option<String>,
    pub start: Option<String>,
    pub end: Option<String>,
    pub duration_minutes: Option<u32>,
    pub time_zone: Option<String>,
    pub location: Option<String>,
    pub description: Option<String>,
    pub recurrence_rule: Option<String>,
    /// Minutes before the start; replaces all alarms.
    pub alarms: Option<Vec<u32>>,
    pub clear: Vec<EventField>,
}

/// Event fields a patch can remove.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EventField {
    Location,
    Description,
    RecurrenceRule,
    Alarms,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "kebab-case")]
pub enum TaskStatus {
    NeedsAction,
    InProcess,
    Completed,
    Cancelled,
}

/// Fields of a task, with the same patch convention as `EventInput`.
#[derive(Debug, Default, Clone)]
pub struct TaskInput {
    pub summary: Option<String>,
    pub due: Option<String>,
    pub start: Option<String>,
    pub time_zone: Option<String>,
    pub priority: Option<u8>,
    pub description: Option<String>,
    pub status: Option<TaskStatus>,
    pub percent_complete: Option<u8>,
    pub clear: Vec<TaskField>,
}

/// Task fields a patch can remove.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TaskField {
    Due,
    Start,
    Priority,
    Description,
}

/// A new event: its UID and iCalendar text.
pub fn new_event(
    input: &EventInput,
    default_tz: chrono_tz::Tz,
    now: DateTime<Utc>,
) -> Result<(String, String), ToolError> {
    let summary = required_summary(&input.summary)?;
    let tz = ical::parse_tz(input.time_zone.as_deref(), default_tz)?;
    let start = parse_when(
        input
            .start
            .as_deref()
            .ok_or_else(|| invalid("start is required"))?,
        tz,
    )?;
    let end = event_end(start, input.end.as_deref(), input.duration_minutes, tz)?;

    let uid = new_uid();
    let mut body = format!(
        "UID:{uid}\r\nDTSTAMP:{s}\r\nCREATED:{s}\r\nLAST-MODIFIED:{s}\r\nSEQUENCE:0\r\n{}\r\n{}\r\nSUMMARY:{}\r\n",
        when_line("DTSTART", start, tz),
        when_line("DTEND", end, tz),
        escape(summary),
        s = stamp(now),
    );
    if let Some(l) = &input.location {
        body.push_str(&format!("LOCATION:{}\r\n", escape(l)));
    }
    if let Some(d) = &input.description {
        body.push_str(&format!("DESCRIPTION:{}\r\n", escape(d)));
    }
    if let Some(r) = &input.recurrence_rule {
        body.push_str(&format!("RRULE:{}\r\n", checked_rrule(r)?));
    }
    for m in input.alarms.iter().flatten() {
        body.push_str(&valarm(*m, summary));
    }
    let text = format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:{PRODID}\r\nBEGIN:VEVENT\r\n{body}END:VEVENT\r\nEND:VCALENDAR\r\n"
    );
    Ok((uid, finish(&text)?))
}

/// The end of an event from an explicit end, a duration, or the default.
fn event_end(
    start: When,
    end: Option<&str>,
    duration_minutes: Option<u32>,
    tz: chrono_tz::Tz,
) -> Result<When, ToolError> {
    if end.is_some() && duration_minutes.is_some() {
        return Err(invalid("give end or duration_minutes, not both"));
    }
    let end = match (start, end, duration_minutes) {
        (When::Date(d), None, None) => When::Date(d + TimeDelta::days(1)),
        (When::Date(_), None, Some(_)) => {
            return Err(invalid(
                "duration_minutes is for timed events; give an end date",
            ));
        }
        (When::Local(t), None, None) => When::Local(t + TimeDelta::minutes(DEFAULT_EVENT_MINUTES)),
        (When::Local(t), None, Some(m)) => When::Local(t + TimeDelta::minutes(i64::from(m))),
        (_, Some(e), _) => parse_when(e, tz)?,
    };
    match (start, end) {
        (When::Date(s), When::Date(e)) if e > s => Ok(end),
        (When::Local(s), When::Local(e)) if e > s => Ok(end),
        (When::Date(_), When::Local(_)) | (When::Local(_), When::Date(_)) => Err(invalid(
            "start and end must both be dates (all-day) or both date-times",
        )),
        _ => Err(invalid("end must be after start")),
    }
}

/// A new task: its UID and iCalendar text.
pub fn new_task(
    input: &TaskInput,
    default_tz: chrono_tz::Tz,
    now: DateTime<Utc>,
) -> Result<(String, String), ToolError> {
    let summary = required_summary(&input.summary)?;
    let tz = ical::parse_tz(input.time_zone.as_deref(), default_tz)?;
    let uid = new_uid();
    let status = input.status.unwrap_or(TaskStatus::NeedsAction);
    let mut body = format!(
        "UID:{uid}\r\nDTSTAMP:{s}\r\nCREATED:{s}\r\nLAST-MODIFIED:{s}\r\nSEQUENCE:0\r\nSUMMARY:{}\r\nSTATUS:{}\r\n",
        escape(summary),
        status_text(status),
        s = stamp(now),
    );
    if let Some(due) = &input.due {
        body.push_str(&when_line("DUE", parse_when(due, tz)?, tz));
        body.push_str("\r\n");
    }
    if let Some(start) = &input.start {
        body.push_str(&when_line("DTSTART", parse_when(start, tz)?, tz));
        body.push_str("\r\n");
    }
    if let Some(p) = input.priority {
        body.push_str(&format!("PRIORITY:{}\r\n", checked_priority(p)?));
    }
    if let Some(d) = &input.description {
        body.push_str(&format!("DESCRIPTION:{}\r\n", escape(d)));
    }
    if status == TaskStatus::Completed {
        body.push_str(&format!(
            "COMPLETED:{}\r\nPERCENT-COMPLETE:100\r\n",
            stamp(now)
        ));
    } else if let Some(pc) = input.percent_complete {
        body.push_str(&format!("PERCENT-COMPLETE:{}\r\n", checked_percent(pc)?));
    }
    let text = format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:{PRODID}\r\nBEGIN:VTODO\r\n{body}END:VTODO\r\nEND:VCALENDAR\r\n"
    );
    Ok((uid, finish(&text)?))
}

fn status_text(s: TaskStatus) -> &'static str {
    match s {
        TaskStatus::NeedsAction => "NEEDS-ACTION",
        TaskStatus::InProcess => "IN-PROCESS",
        TaskStatus::Completed => "COMPLETED",
        TaskStatus::Cancelled => "CANCELLED",
    }
}

fn checked_priority(p: u8) -> Result<u8, ToolError> {
    if (1..=9).contains(&p) {
        Ok(p)
    } else {
        Err(invalid("priority is 1 (highest) to 9 (lowest)"))
    }
}

fn checked_percent(p: u8) -> Result<u8, ToolError> {
    if p <= 100 {
        Ok(p)
    } else {
        Err(invalid("percent_complete is 0 to 100"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ical;
    use calcard::icalendar::{ICalendarComponentType, ICalendarProperty};

    const BERLIN: chrono_tz::Tz = chrono_tz::Europe::Berlin;

    fn now() -> DateTime<Utc> {
        "2026-12-19T10:00:00Z".parse().unwrap()
    }

    fn event(start: &str) -> EventInput {
        EventInput {
            summary: Some("Dentist".into()),
            start: Some(start.into()),
            ..Default::default()
        }
    }

    fn lines(ics: &str) -> Vec<String> {
        ics.replace("\r\n ", "")
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn has(ics: &str, line: &str) -> bool {
        lines(ics).iter().any(|l| l == line)
    }

    #[test]
    fn timed_event_in_named_zone() {
        let (uid, ics) = new_event(&event("2026-06-01T09:00"), BERLIN, now()).unwrap();
        assert!(uid.ends_with("@stalwart-mcp"));
        assert!(has(&ics, &format!("UID:{uid}")));
        assert!(
            has(&ics, "DTSTART;TZID=Europe/Berlin:20260601T090000"),
            "{ics}"
        );
        assert!(
            has(&ics, "DTEND;TZID=Europe/Berlin:20260601T100000"),
            "60 minutes by default: {ics}"
        );
        assert!(has(&ics, "TZID:Europe/Berlin"), "VTIMEZONE added: {ics}");
        assert!(has(&ics, "SUMMARY:Dentist"));
        assert!(has(&ics, "DTSTAMP:20261219T100000Z"));
        assert!(has(&ics, "PRODID:-//stalwart-mcp//EN"));
    }

    #[test]
    fn offset_input_converted_into_zone() {
        let (_, ics) = new_event(&event("2026-06-01T07:00:00Z"), BERLIN, now()).unwrap();
        assert!(
            has(&ics, "DTSTART;TZID=Europe/Berlin:20260601T090000"),
            "{ics}"
        );
    }

    #[test]
    fn explicit_time_zone_wins() {
        let mut e = event("2026-06-01T09:00");
        e.time_zone = Some("America/New_York".into());
        let (_, ics) = new_event(&e, BERLIN, now()).unwrap();
        assert!(
            has(&ics, "DTSTART;TZID=America/New_York:20260601T090000"),
            "{ics}"
        );
    }

    #[test]
    fn all_day_event_from_date() {
        let (_, ics) = new_event(&event("2026-06-01"), BERLIN, now()).unwrap();
        assert!(has(&ics, "DTSTART;VALUE=DATE:20260601"), "{ics}");
        assert!(has(&ics, "DTEND;VALUE=DATE:20260602"), "{ics}");
        let mut multi = event("2026-06-01");
        multi.end = Some("2026-06-04".into());
        let (_, ics) = new_event(&multi, BERLIN, now()).unwrap();
        assert!(has(&ics, "DTEND;VALUE=DATE:20260604"), "{ics}");
    }

    #[test]
    fn duration_minutes_sets_end() {
        let mut e = event("2026-06-01T09:00");
        e.duration_minutes = Some(30);
        let (_, ics) = new_event(&e, BERLIN, now()).unwrap();
        assert!(
            has(&ics, "DTEND;TZID=Europe/Berlin:20260601T093000"),
            "{ics}"
        );
        e.end = Some("2026-06-01T11:00".into());
        assert!(
            matches!(
                new_event(&e, BERLIN, now()),
                Err(ToolError::InvalidArgument(_))
            ),
            "end and duration"
        );
    }

    #[test]
    fn alarms_become_valarms() {
        let mut e = event("2026-06-01T09:00");
        e.alarms = Some(vec![15, 60]);
        let (_, ics) = new_event(&e, BERLIN, now()).unwrap();
        assert_eq!(
            lines(&ics).iter().filter(|l| *l == "BEGIN:VALARM").count(),
            2
        );
        assert!(
            has(&ics, "TRIGGER:-PT15M") && has(&ics, "TRIGGER:-PT60M"),
            "{ics}"
        );
        assert!(has(&ics, "ACTION:DISPLAY"));
    }

    #[test]
    fn text_is_escaped() {
        let mut e = event("2026-06-01T09:00");
        e.summary = Some("Lunch, then; walk".into());
        e.description = Some("line one\nline two".into());
        let (_, ics) = new_event(&e, BERLIN, now()).unwrap();
        let cal = ical::parse(&ics).unwrap();
        let comp = cal
            .components
            .iter()
            .find(|c| c.component_type == ICalendarComponentType::VEvent)
            .unwrap();
        assert_eq!(
            ical::text(comp, ICalendarProperty::Summary).as_deref(),
            Some("Lunch, then; walk")
        );
        assert_eq!(
            ical::text(comp, ICalendarProperty::Description).as_deref(),
            Some("line one\nline two")
        );
    }

    #[test]
    fn invalid_rrule_rejected() {
        let mut e = event("2026-06-01T09:00");
        e.recurrence_rule = Some("FREQ=SOMETIMES".into());
        assert!(matches!(
            new_event(&e, BERLIN, now()),
            Err(ToolError::InvalidArgument(_))
        ));
        e.recurrence_rule = Some("FREQ=WEEKLY;BYDAY=MO".into());
        let (_, ics) = new_event(&e, BERLIN, now()).unwrap();
        assert!(
            lines(&ics)
                .iter()
                .any(|l| l.starts_with("RRULE:FREQ=WEEKLY")),
            "{ics}"
        );
    }

    #[test]
    fn summary_and_start_required() {
        let mut e = event("2026-06-01T09:00");
        e.summary = None;
        assert!(matches!(
            new_event(&e, BERLIN, now()),
            Err(ToolError::InvalidArgument(_))
        ));
        let mut e = event("2026-06-01T09:00");
        e.start = None;
        assert!(matches!(
            new_event(&e, BERLIN, now()),
            Err(ToolError::InvalidArgument(_))
        ));
    }

    #[test]
    fn end_before_start_rejected() {
        let mut e = event("2026-06-01T09:00");
        e.end = Some("2026-06-01T08:00".into());
        assert!(matches!(
            new_event(&e, BERLIN, now()),
            Err(ToolError::InvalidArgument(_))
        ));
        let mut mixed = event("2026-06-01");
        mixed.end = Some("2026-06-02T08:00".into());
        assert!(
            matches!(
                new_event(&mixed, BERLIN, now()),
                Err(ToolError::InvalidArgument(_))
            ),
            "date with date-time"
        );
    }

    #[test]
    fn task_with_due_date_and_priority() {
        let t = TaskInput {
            summary: Some("Buy milk".into()),
            due: Some("2026-12-20T17:00".into()),
            priority: Some(1),
            ..Default::default()
        };
        let (_, ics) = new_task(&t, BERLIN, now()).unwrap();
        assert!(has(&ics, "BEGIN:VTODO"));
        assert!(has(&ics, "DUE;TZID=Europe/Berlin:20261220T170000"), "{ics}");
        assert!(has(&ics, "PRIORITY:1"));
        assert!(has(&ics, "STATUS:NEEDS-ACTION"));
        let bad = TaskInput {
            priority: Some(10),
            ..t
        };
        assert!(matches!(
            new_task(&bad, BERLIN, now()),
            Err(ToolError::InvalidArgument(_))
        ));
    }

    #[test]
    fn new_items_parse_back() {
        let (_, ics) = new_event(&event("2026-06-01T09:00"), BERLIN, now()).unwrap();
        let cal = ical::parse(&ics).unwrap();
        let comp = cal
            .components
            .iter()
            .find(|c| c.component_type == ICalendarComponentType::VEvent)
            .unwrap();
        let (start, _) =
            ical::prop_time(&cal, comp, ICalendarProperty::Dtstart, chrono_tz::UTC).unwrap();
        assert_eq!(
            start.with_timezone(&Utc).to_rfc3339(),
            "2026-06-01T07:00:00+00:00"
        );
    }
}
