//! Writing iCalendar: new events and tasks, and in-place patches of stored
//! objects that keep everything the tools do not change.

use calcard::icalendar::{
    ICalendar, ICalendarComponent, ICalendarComponentType, ICalendarEntry, ICalendarProperty,
    ICalendarValue,
};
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

/// One property parsed from a content line, as `calcard` would read it.
fn entry(line: &str) -> Result<ICalendarEntry, ToolError> {
    let text =
        format!("BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\n{line}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n");
    ICalendar::parse(&text)
        .ok()
        .and_then(|cal| {
            cal.components
                .into_iter()
                .find(|c| c.component_type == ICalendarComponentType::VEvent)
        })
        .and_then(|c| c.entries.into_iter().next())
        .ok_or(ToolError::Upstream)
}

/// Replaces every `prop` of `comp` with `new` (at the first one's position).
fn set(comp: &mut ICalendarComponent, new: ICalendarEntry) {
    match comp.entries.iter().position(|e| e.name == new.name) {
        Some(i) => {
            let name = new.name.clone();
            comp.entries[i] = new;
            let mut seen = false;
            comp.entries.retain(|e| {
                if e.name != name {
                    return true;
                }
                let keep = !seen;
                seen = true;
                keep
            });
        }
        None => comp.entries.push(new),
    }
}

fn remove(comp: &mut ICalendarComponent, prop: &ICalendarProperty) {
    comp.entries.retain(|e| &e.name != prop);
}

/// The main (non-override) component of `kind`, or an error naming the tool
/// that fits the object.
fn master(cal: &ICalendar, kind: ICalendarComponentType) -> Result<usize, ToolError> {
    let is_item = |c: &ICalendarComponent| {
        matches!(
            c.component_type,
            ICalendarComponentType::VEvent | ICalendarComponentType::VTodo
        )
    };
    match cal
        .components
        .iter()
        .position(|c| c.component_type == kind && !c.is_recurrence_override())
    {
        Some(i) => Ok(i),
        None if cal.components.iter().any(is_item) => Err(invalid(match kind {
            ICalendarComponentType::VEvent => "this id is a task; use update_task",
            _ => "this id is an event; use update_event",
        })),
        None => Err(ToolError::NotFound),
    }
}

fn refuse_attendees(cal: &ICalendar) -> Result<(), ToolError> {
    if cal.components.iter().any(ical::has_attendees) {
        return Err(ToolError::refused(
            "has_attendees",
            "this item has attendees; change it in a calendar app so they are told about it",
        ));
    }
    Ok(())
}

/// A stored date-time property as `When` (local wall time; the zone is
/// whatever it was written in).
fn stored_when(comp: &ICalendarComponent, prop: ICalendarProperty) -> Option<When> {
    let entry = comp.property(&prop)?;
    let ICalendarValue::PartialDateTime(p) = entry.values.first()? else {
        return None;
    };
    let date = NaiveDate::from_ymd_opt(i32::from(p.year?), u32::from(p.month?), u32::from(p.day?))?;
    match p.hour {
        None => Some(When::Date(date)),
        Some(h) => date
            .and_hms_opt(
                u32::from(h),
                u32::from(p.minute.unwrap_or(0)),
                u32::from(p.second.unwrap_or(0)),
            )
            .map(When::Local),
    }
}

/// The zone of a stored date-time property, if it names an IANA zone or is
/// UTC.
fn stored_zone(comp: &ICalendarComponent, prop: ICalendarProperty) -> Option<chrono_tz::Tz> {
    match ical::anchor(comp, prop)? {
        ical::Anchor::Zoned(t) if t == "UTC" => Some(chrono_tz::UTC),
        ical::Anchor::Zoned(t) => t.parse().ok(),
        _ => None,
    }
}

fn shift(when: When, by: TimeDelta) -> When {
    match when {
        When::Date(d) => When::Date(d + TimeDelta::days(by.num_days())),
        When::Local(t) => When::Local(t + by),
    }
}

fn span(start: When, end: When) -> Option<TimeDelta> {
    match (start, end) {
        (When::Date(s), When::Date(e)) => Some(TimeDelta::days((e - s).num_days())),
        (When::Local(s), When::Local(e)) => Some(e - s),
        _ => None,
    }
}

/// True when every alarm of `comp` is a relative DISPLAY or AUDIO alarm,
/// i.e. one the `alarms: [minutes]` input can express.
fn alarms_replaceable(cal: &ICalendar, master_idx: usize) -> bool {
    cal.components[master_idx]
        .component_ids
        .iter()
        .filter_map(|id| cal.components.get(*id as usize))
        .filter(|c| c.component_type == ICalendarComponentType::VAlarm)
        .all(|a| {
            let line = |p| a.property(&p).map(ical::content_line);
            let action_ok = line(ICalendarProperty::Action).is_some_and(|(_, v)| {
                v.eq_ignore_ascii_case("DISPLAY") || v.eq_ignore_ascii_case("AUDIO")
            });
            let trigger_ok = line(ICalendarProperty::Trigger).is_some_and(|(params, v)| {
                ical::param(&params, "VALUE").is_none_or(|t| t.eq_ignore_ascii_case("DURATION"))
                    && v.trim_start_matches(['+', '-']).starts_with('P')
            });
            action_ok && trigger_ok
        })
}

fn replace_alarms(
    cal: &mut ICalendar,
    master_idx: usize,
    minutes: &[u32],
    summary: &str,
) -> Result<(), ToolError> {
    let old: Vec<u32> = cal.components[master_idx]
        .component_ids
        .iter()
        .copied()
        .filter(|id| {
            cal.components
                .get(*id as usize)
                .is_some_and(|c| c.component_type == ICalendarComponentType::VAlarm)
        })
        .collect();
    cal.remove_component_ids(&old);
    for m in minutes {
        let text = format!(
            "BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nUID:x\r\n{}END:VEVENT\r\nEND:VCALENDAR\r\n",
            valarm(*m, summary)
        );
        let alarm = ICalendar::parse(&text)
            .ok()
            .and_then(|c| {
                c.components
                    .into_iter()
                    .find(|c| c.component_type == ICalendarComponentType::VAlarm)
            })
            .ok_or(ToolError::Upstream)?;
        let id = cal.components.len() as u32;
        cal.components.push(alarm);
        // `remove_component_ids` keeps component order, so the master's
        // index is unchanged: alarms sit after their parent.
        cal.components[master_idx].component_ids.push(id);
    }
    Ok(())
}

fn touch(
    comp: &mut ICalendarComponent,
    now: DateTime<Utc>,
    significant: bool,
) -> Result<(), ToolError> {
    set(comp, entry(&format!("DTSTAMP:{}", stamp(now)))?);
    set(comp, entry(&format!("LAST-MODIFIED:{}", stamp(now)))?);
    if significant {
        let seq = ical::integer(comp, ICalendarProperty::Sequence).unwrap_or(0);
        set(comp, entry(&format!("SEQUENCE:{}", seq + 1))?);
    }
    Ok(())
}

fn set_text(comp: &mut ICalendarComponent, name: &str, value: &str) -> Result<(), ToolError> {
    set(comp, entry(&format!("{name}:{}", escape(value)))?);
    Ok(())
}

fn serialise(mut cal: ICalendar) -> String {
    cal.add_missing_timezones();
    cal.to_string()
}

/// Applies `patch` to the event in `ics` in place. `whole_series` must be
/// set to change the timing of a recurring event.
pub fn patch_event(
    ics: &str,
    patch: &EventInput,
    whole_series: bool,
    default_tz: chrono_tz::Tz,
    now: DateTime<Utc>,
) -> Result<String, ToolError> {
    let mut cal = ICalendar::parse(ics).map_err(|_| ToolError::Upstream)?;
    let m = master(&cal, ICalendarComponentType::VEvent)?;
    refuse_attendees(&cal)?;
    let clears = |f| patch.clear.contains(&f);
    let timing = patch.start.is_some()
        || patch.end.is_some()
        || patch.duration_minutes.is_some()
        || patch.recurrence_rule.is_some()
        || clears(EventField::RecurrenceRule);
    if timing {
        let has_exceptions = cal.components[m].has_property(&ICalendarProperty::Exdate)
            || cal.components.iter().any(|c| {
                c.component_type == ICalendarComponentType::VEvent && c.is_recurrence_override()
            });
        if has_exceptions {
            return Err(ToolError::refused(
                "series_has_exceptions",
                "this series has moved or removed occurrences; change its time in a calendar app",
            ));
        }
        if cal.components[m].has_property(&ICalendarProperty::Rrule) && !whole_series {
            return Err(ToolError::refused(
                "recurring_series",
                "this is a recurring series: the change would apply to every occurrence; set whole_series: true to do that",
            ));
        }
    }
    let alarms_change = patch.alarms.is_some() || clears(EventField::Alarms);
    if alarms_change && !alarms_replaceable(&cal, m) {
        return Err(ToolError::refused(
            "alarms_not_replaceable",
            "this event has alarms that cannot be expressed as minutes before the start; change them in a calendar app",
        ));
    }

    let comp = &cal.components[m];
    let tz = match &patch.time_zone {
        Some(_) => ical::parse_tz(patch.time_zone.as_deref(), default_tz)?,
        None => stored_zone(comp, ICalendarProperty::Dtstart).unwrap_or(default_tz),
    };
    let old_start = stored_when(comp, ICalendarProperty::Dtstart).ok_or(ToolError::Upstream)?;
    let old_end = stored_when(comp, ICalendarProperty::Dtend);
    let summary = patch
        .summary
        .clone()
        .or_else(|| ical::text(comp, ICalendarProperty::Summary))
        .unwrap_or_default();

    let new_start = match &patch.start {
        Some(s) => Some(parse_when(s, tz)?),
        None => None,
    };
    let new_end = match (&patch.end, patch.duration_minutes, new_start) {
        (Some(_), Some(_), _) => return Err(invalid("give end or duration_minutes, not both")),
        (Some(e), None, _) => Some(parse_when(e, tz)?),
        (None, Some(mins), _) => match new_start.unwrap_or(old_start) {
            When::Local(t) => Some(When::Local(t + TimeDelta::minutes(i64::from(mins)))),
            When::Date(_) => {
                return Err(invalid(
                    "duration_minutes is for timed events; give an end date",
                ));
            }
        },
        (None, None, Some(s)) => old_end
            .and_then(|e| span(old_start, e))
            .map(|d| shift(s, d)),
        (None, None, None) => None,
    };
    let effective_start = new_start.unwrap_or(old_start);
    if let Some(e) = new_end.or(old_end) {
        match span(effective_start, e) {
            Some(d) if d > TimeDelta::zero() => {}
            Some(_) => return Err(invalid("end must be after start")),
            None => {
                return Err(invalid(
                    "start and end must both be dates (all-day) or both date-times",
                ));
            }
        }
    }

    let rrule = match &patch.recurrence_rule {
        Some(r) => Some(checked_rrule(r)?),
        None => None,
    };
    let comp = &mut cal.components[m];
    if let Some(s) = &patch.summary {
        set_text(comp, "SUMMARY", s)?;
    }
    if let Some(s) = new_start {
        set(comp, entry(&when_line("DTSTART", s, tz))?);
    }
    if let Some(e) = new_end {
        remove(comp, &ICalendarProperty::Duration);
        set(comp, entry(&when_line("DTEND", e, tz))?);
    }
    match (&patch.location, clears(EventField::Location)) {
        (Some(l), _) => set_text(comp, "LOCATION", l)?,
        (None, true) => remove(comp, &ICalendarProperty::Location),
        _ => {}
    }
    match (&patch.description, clears(EventField::Description)) {
        (Some(d), _) => set_text(comp, "DESCRIPTION", d)?,
        (None, true) => remove(comp, &ICalendarProperty::Description),
        _ => {}
    }
    match (rrule, clears(EventField::RecurrenceRule)) {
        (Some(r), _) => set(comp, entry(&format!("RRULE:{r}"))?),
        (None, true) => remove(comp, &ICalendarProperty::Rrule),
        _ => {}
    }
    touch(comp, now, timing)?;
    if alarms_change {
        let minutes = patch.alarms.clone().unwrap_or_default();
        replace_alarms(&mut cal, m, &minutes, &summary)?;
    }
    Ok(serialise(cal))
}

/// Applies `patch` to the task in `ics` in place.
pub fn patch_task(
    ics: &str,
    patch: &TaskInput,
    default_tz: chrono_tz::Tz,
    now: DateTime<Utc>,
) -> Result<String, ToolError> {
    let mut cal = ICalendar::parse(ics).map_err(|_| ToolError::Upstream)?;
    let m = master(&cal, ICalendarComponentType::VTodo)?;
    refuse_attendees(&cal)?;
    if patch.status == Some(TaskStatus::Completed)
        && cal.components[m].has_property(&ICalendarProperty::Rrule)
    {
        return Err(ToolError::refused(
            "recurring_task",
            "this is a recurring task; complete it in a task app so the next occurrence is created",
        ));
    }
    let clears = |f| patch.clear.contains(&f);
    let comp = &cal.components[m];
    let tz = match &patch.time_zone {
        Some(_) => ical::parse_tz(patch.time_zone.as_deref(), default_tz)?,
        None => stored_zone(comp, ICalendarProperty::Due)
            .or_else(|| stored_zone(comp, ICalendarProperty::Dtstart))
            .unwrap_or(default_tz),
    };
    let significant = patch.due.is_some()
        || patch.start.is_some()
        || patch.status.is_some()
        || clears(TaskField::Due)
        || clears(TaskField::Start);
    let due = patch
        .due
        .as_deref()
        .map(|d| parse_when(d, tz))
        .transpose()?;
    let start = patch
        .start
        .as_deref()
        .map(|d| parse_when(d, tz))
        .transpose()?;
    let priority = patch.priority.map(checked_priority).transpose()?;
    let percent = patch.percent_complete.map(checked_percent).transpose()?;

    let comp = &mut cal.components[m];
    if let Some(s) = &patch.summary {
        set_text(comp, "SUMMARY", s)?;
    }
    match (due, clears(TaskField::Due)) {
        (Some(d), _) => set(comp, entry(&when_line("DUE", d, tz))?),
        (None, true) => remove(comp, &ICalendarProperty::Due),
        _ => {}
    }
    match (start, clears(TaskField::Start)) {
        (Some(d), _) => set(comp, entry(&when_line("DTSTART", d, tz))?),
        (None, true) => remove(comp, &ICalendarProperty::Dtstart),
        _ => {}
    }
    match (priority, clears(TaskField::Priority)) {
        (Some(p), _) => set(comp, entry(&format!("PRIORITY:{p}"))?),
        (None, true) => remove(comp, &ICalendarProperty::Priority),
        _ => {}
    }
    match (&patch.description, clears(TaskField::Description)) {
        (Some(d), _) => set_text(comp, "DESCRIPTION", d)?,
        (None, true) => remove(comp, &ICalendarProperty::Description),
        _ => {}
    }
    match patch.status {
        Some(TaskStatus::Completed) => {
            set(comp, entry("STATUS:COMPLETED")?);
            set(comp, entry(&format!("COMPLETED:{}", stamp(now)))?);
            set(comp, entry("PERCENT-COMPLETE:100")?);
        }
        Some(other) => {
            set(comp, entry(&format!("STATUS:{}", status_text(other)))?);
            remove(comp, &ICalendarProperty::Completed);
        }
        None => {}
    }
    if let (Some(p), false) = (percent, patch.status == Some(TaskStatus::Completed)) {
        set(comp, entry(&format!("PERCENT-COMPLETE:{p}"))?);
    }
    touch(comp, now, significant)?;
    Ok(serialise(cal))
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
    const THUNDERBIRD: &str = include_str!("../tests/fixtures/write/thunderbird.ics");
    const APPLE: &str = include_str!("../tests/fixtures/event-apple.ics");
    const WEEKLY: &str = include_str!("../tests/fixtures/event-weekly.ics");
    const INVITE: &str = include_str!("../tests/fixtures/event-invite.ics");
    const TASK: &str = include_str!("../tests/fixtures/errands-inprocess.ics");

    fn rename(to: &str) -> EventInput {
        EventInput {
            summary: Some(to.into()),
            ..Default::default()
        }
    }

    fn refused_reason(r: Result<String, ToolError>) -> &'static str {
        match r {
            Err(ToolError::Refused { reason, .. }) => reason,
            other => panic!("expected refused, got {other:?}"),
        }
    }

    /// Content lines of `ics` after calcard's own normalisation.
    fn normalised(ics: &str) -> Vec<String> {
        lines(&ical::parse(ics).unwrap().to_string())
    }

    #[test]
    fn patch_preserves_unknown_data() {
        for fixture in [THUNDERBIRD, APPLE] {
            let out = patch_event(fixture, &rename("Renamed"), false, BERLIN, now()).unwrap();
            let after = lines(&out);
            let changed = ["SUMMARY", "DTSTAMP", "LAST-MODIFIED", "SEQUENCE"];
            for line in normalised(fixture) {
                let name = line.split([':', ';']).next().unwrap_or("");
                if changed.contains(&name) {
                    continue;
                }
                assert!(after.contains(&line), "lost {line:?}\n{out}");
            }
            assert!(after.contains(&"SUMMARY:Renamed".to_string()));
        }
    }

    #[test]
    fn patch_bumps_sequence_only_for_timing() {
        let renamed = patch_event(THUNDERBIRD, &rename("x"), false, BERLIN, now()).unwrap();
        assert!(has(&renamed, "SEQUENCE:2"), "{renamed}");
        let moved = EventInput {
            start: Some("2027-01-15T20:00".into()),
            ..Default::default()
        };
        let out = patch_event(THUNDERBIRD, &moved, false, BERLIN, now()).unwrap();
        assert!(has(&out, "SEQUENCE:3"), "{out}");
    }

    #[test]
    fn patch_sets_last_modified_and_dtstamp() {
        let out = patch_event(THUNDERBIRD, &rename("x"), false, BERLIN, now()).unwrap();
        assert!(
            has(&out, "LAST-MODIFIED:20261219T100000Z") && has(&out, "DTSTAMP:20261219T100000Z"),
            "{out}"
        );
    }

    #[test]
    fn absent_fields_are_unchanged_and_clear_removes() {
        let out = patch_event(THUNDERBIRD, &rename("x"), false, BERLIN, now()).unwrap();
        assert!(has(&out, "LOCATION:Library"), "absent location kept");
        let clear = EventInput {
            clear: vec![EventField::Location],
            ..Default::default()
        };
        let out = patch_event(THUNDERBIRD, &clear, false, BERLIN, now()).unwrap();
        assert!(
            !lines(&out).iter().any(|l| l.starts_with("LOCATION")),
            "{out}"
        );
    }

    #[test]
    fn alarms_patch_replaces_alarm_set() {
        let p = EventInput {
            alarms: Some(vec![10]),
            ..Default::default()
        };
        let out = patch_event(THUNDERBIRD, &p, false, BERLIN, now()).unwrap();
        assert_eq!(
            lines(&out).iter().filter(|l| *l == "BEGIN:VALARM").count(),
            1
        );
        assert!(has(&out, "TRIGGER:-PT10M"), "{out}");
        assert!(!out.contains("Default Mozilla Description"));
    }

    #[test]
    fn alarms_not_replaceable_when_absolute_alarm() {
        let absolute = THUNDERBIRD.replace(
            "TRIGGER;VALUE=DURATION:-PT30M",
            "TRIGGER;VALUE=DATE-TIME:20270115T170000Z",
        );
        let p = EventInput {
            alarms: Some(vec![10]),
            ..Default::default()
        };
        assert_eq!(
            refused_reason(patch_event(&absolute, &p, false, BERLIN, now())),
            "alarms_not_replaceable"
        );
    }

    #[test]
    fn recurring_series_timing_needs_whole_series() {
        let series = THUNDERBIRD.replace("SEQUENCE:2\r\n", "SEQUENCE:2\r\nRRULE:FREQ=WEEKLY\r\n");
        let moved = EventInput {
            start: Some("2027-01-15T20:00".into()),
            ..Default::default()
        };
        assert_eq!(
            refused_reason(patch_event(&series, &moved, false, BERLIN, now())),
            "recurring_series"
        );
        let out = patch_event(&series, &moved, true, BERLIN, now()).unwrap();
        assert!(
            has(&out, "DTSTART;TZID=Europe/Berlin:20270115T200000"),
            "{out}"
        );
        assert!(
            patch_event(&series, &rename("x"), false, BERLIN, now()).is_ok(),
            "title needs no flag"
        );
    }

    #[test]
    fn series_with_override_refuses_time_change() {
        let moved = EventInput {
            start: Some("2026-04-06T10:00".into()),
            ..Default::default()
        };
        assert_eq!(
            refused_reason(patch_event(WEEKLY, &moved, true, BERLIN, now())),
            "series_has_exceptions"
        );
    }

    #[test]
    fn series_with_override_title_changes_master_only() {
        let out = patch_event(WEEKLY, &rename("Daily sync"), false, BERLIN, now()).unwrap();
        assert!(has(&out, "SUMMARY:Daily sync"));
        assert!(
            has(&out, "SUMMARY:Standup (moved)"),
            "override keeps its title: {out}"
        );
    }

    #[test]
    fn event_with_attendees_refused() {
        assert_eq!(
            refused_reason(patch_event(INVITE, &rename("x"), false, BERLIN, now())),
            "has_attendees"
        );
    }

    #[test]
    fn start_change_keeps_duration() {
        let moved = EventInput {
            start: Some("2027-01-15T21:00".into()),
            ..Default::default()
        };
        let out = patch_event(THUNDERBIRD, &moved, false, BERLIN, now()).unwrap();
        assert!(
            has(&out, "DTEND;TZID=Europe/Berlin:20270115T230000"),
            "{out}"
        );
    }

    #[test]
    fn task_completion_sets_completed_and_percent() {
        let p = TaskInput {
            status: Some(TaskStatus::Completed),
            ..Default::default()
        };
        let out = patch_task(TASK, &p, BERLIN, now()).unwrap();
        assert!(
            has(&out, "STATUS:COMPLETED")
                && has(&out, "COMPLETED:20261219T100000Z")
                && has(&out, "PERCENT-COMPLETE:100"),
            "{out}"
        );
        assert!(
            has(&out, "SEQUENCE:1"),
            "status change bumps SEQUENCE: {out}"
        );
    }

    #[test]
    fn reopening_task_removes_completed() {
        let done = patch_task(
            TASK,
            &TaskInput {
                status: Some(TaskStatus::Completed),
                ..Default::default()
            },
            BERLIN,
            now(),
        )
        .unwrap();
        let open = patch_task(
            &done,
            &TaskInput {
                status: Some(TaskStatus::NeedsAction),
                ..Default::default()
            },
            BERLIN,
            now(),
        )
        .unwrap();
        assert!(has(&open, "STATUS:NEEDS-ACTION"));
        assert!(
            !lines(&open).iter().any(|l| l.starts_with("COMPLETED")),
            "{open}"
        );
    }

    #[test]
    fn completing_recurring_task_refused() {
        let recurring = TASK.replace(
            "STATUS:IN-PROCESS",
            "STATUS:IN-PROCESS\r\nRRULE:FREQ=WEEKLY",
        );
        let p = TaskInput {
            status: Some(TaskStatus::Completed),
            ..Default::default()
        };
        assert_eq!(
            refused_reason(patch_task(&recurring, &p, BERLIN, now())),
            "recurring_task"
        );
    }

    #[test]
    fn patch_event_on_task_is_invalid_argument() {
        assert!(matches!(
            patch_event(TASK, &rename("x"), false, BERLIN, now()),
            Err(ToolError::InvalidArgument(_))
        ));
        assert!(matches!(
            patch_task(THUNDERBIRD, &TaskInput::default(), BERLIN, now()),
            Err(ToolError::InvalidArgument(_))
        ));
    }
}
