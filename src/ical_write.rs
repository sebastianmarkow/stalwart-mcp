//! Writing iCalendar: new events and tasks, and in-place patches of stored
//! objects that keep everything the tools do not change.

use calcard::icalendar::{
    ICalendar, ICalendarComponent, ICalendarComponentType, ICalendarProperty, ICalendarValue,
};
use chrono::{DateTime, NaiveDate, NaiveDateTime, TimeDelta, Utc};

use crate::error::ToolError;
use crate::ical;

/// Product id written into objects this server creates.
const PRODID: &str = "-//stalwart-mcp//EN";
/// Longest `duration_minutes` accepted (366 days).
const MAX_DURATION_MINUTES: u32 = 366 * 24 * 60;
/// Most alarms per event, and the earliest one (28 days before).
const MAX_ALARMS: usize = 10;
const MAX_ALARM_MINUTES: u32 = 28 * 24 * 60;

fn checked_duration(m: Option<u32>) -> Result<Option<u32>, ToolError> {
    match m {
        Some(m) if m == 0 || m > MAX_DURATION_MINUTES => Err(ToolError::invalid(
            "duration_minutes is 1 to 527040 (366 days)",
        )),
        other => Ok(other),
    }
}

fn checked_alarms(a: &Option<Vec<u32>>) -> Result<(), ToolError> {
    match a {
        Some(v) if v.len() > MAX_ALARMS || v.iter().any(|m| *m > MAX_ALARM_MINUTES) => {
            Err(ToolError::invalid(
                "at most 10 alarms, each up to 40320 minutes (28 days) before the start",
            ))
        }
        _ => Ok(()),
    }
}

/// Length of a timed event given only a start.
const DEFAULT_EVENT_MINUTES: i64 = 60;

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
    use chrono::Datelike;
    if let Ok(d) = NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        if !(1..=9999).contains(&d.year()) {
            return Err(ToolError::invalid("years 1 to 9999 only"));
        }
        return Ok(When::Date(d));
    }
    let instant = crate::time::parse_bound(s, tz)?;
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

/// A content line for a TEXT property.
fn text_line(name: &str, value: &str) -> String {
    format!("{name}:{}", escape(value))
}

fn new_uid() -> String {
    let bytes: [u8; 16] = rand::random();
    format!("{}@stalwart-mcp", crate::keys::hex(&bytes))
}

/// Checks a recurrence rule by letting `calcard` parse it; returns it as
/// `calcard` writes it.
fn checked_rrule(rule: &str) -> Result<String, ToolError> {
    let bad = || {
        ToolError::invalid(format!(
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

/// A display alarm. Its description is fixed: Stalwart treats an alarm whose
/// text contains `@email` as an email alarm.
fn valarm(minutes: u32) -> String {
    format!(
        "BEGIN:VALARM\r\nACTION:DISPLAY\r\nTRIGGER:-PT{minutes}M\r\nDESCRIPTION:Reminder\r\nEND:VALARM\r\n"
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
        .ok_or_else(|| ToolError::invalid("summary is required"))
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

/// A new event as iCalendar text.
pub fn new_event(
    input: &EventInput,
    default_tz: chrono_tz::Tz,
    now: DateTime<Utc>,
) -> Result<String, ToolError> {
    let summary = required_summary(&input.summary)?;
    let tz = crate::time::parse_tz(input.time_zone.as_deref(), default_tz)?;
    checked_alarms(&input.alarms)?;
    checked_duration(input.duration_minutes)?;
    let start = parse_when(
        input
            .start
            .as_deref()
            .ok_or_else(|| ToolError::invalid("start is required"))?,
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
        body.push_str(&valarm(*m));
    }
    let text = format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:{PRODID}\r\nBEGIN:VEVENT\r\n{body}END:VEVENT\r\nEND:VCALENDAR\r\n"
    );
    finish(&text)
}

/// The end an input names for an event that starts at `start`: an explicit
/// end, or a length in minutes. None when it names neither.
fn given_end(
    start: When,
    end: Option<&str>,
    duration_minutes: Option<u32>,
    tz: chrono_tz::Tz,
) -> Result<Option<When>, ToolError> {
    match (end, duration_minutes, start) {
        (Some(_), Some(_), _) => Err(ToolError::invalid("give end or duration_minutes, not both")),
        (Some(e), None, _) => parse_when(e, tz).map(Some),
        (None, Some(m), When::Local(t)) => {
            Ok(Some(When::Local(t + TimeDelta::minutes(i64::from(m)))))
        }
        (None, Some(_), When::Date(_)) => Err(ToolError::invalid(
            "duration_minutes is for timed events; give an end date",
        )),
        (None, None, _) => Ok(None),
    }
}

/// The end of an event from an explicit end, a duration, or the default.
fn event_end(
    start: When,
    end: Option<&str>,
    duration_minutes: Option<u32>,
    tz: chrono_tz::Tz,
) -> Result<When, ToolError> {
    let end = match (given_end(start, end, duration_minutes, tz)?, start) {
        (Some(end), _) => end,
        (None, When::Date(d)) => When::Date(d + TimeDelta::days(1)),
        (None, When::Local(t)) => When::Local(t + TimeDelta::minutes(DEFAULT_EVENT_MINUTES)),
    };
    match (start, end) {
        (When::Date(s), When::Date(e)) if e > s => Ok(end),
        (When::Local(s), When::Local(e)) if e > s => Ok(end),
        (When::Date(_), When::Local(_)) | (When::Local(_), When::Date(_)) => Err(
            ToolError::invalid("start and end must both be dates (all-day) or both date-times"),
        ),
        _ => Err(ToolError::invalid("end must be after start")),
    }
}

/// A new task as iCalendar text.
pub fn new_task(
    input: &TaskInput,
    default_tz: chrono_tz::Tz,
    now: DateTime<Utc>,
) -> Result<String, ToolError> {
    let summary = required_summary(&input.summary)?;
    let tz = crate::time::parse_tz(input.time_zone.as_deref(), default_tz)?;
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
    finish(&text)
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
        Err(ToolError::invalid("priority is 1 (highest) to 9 (lowest)"))
    }
}

fn checked_percent(p: u8) -> Result<u8, ToolError> {
    if p <= 100 {
        Ok(p)
    } else {
        Err(ToolError::invalid("percent_complete is 0 to 100"))
    }
}

/// A stored calendar object as logical lines. Edits replace, remove or insert
/// whole content lines; every other line keeps its stored bytes, including
/// folding. `calcard` is used to read the object, never to rewrite it: its
/// writer differs from Stalwart's (it escapes URI values and decodes inline
/// attachments).
struct Doc {
    lines: Vec<Line>,
    /// Unfolded text of every stored line an edit removed or replaced.
    removed: Vec<String>,
    kind: &'static str,
}

#[derive(Clone)]
struct Line {
    raw: String,
    text: String,
}

/// Folds a content line at 75 octets (RFC 5545, 3.1).
fn fold(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    let mut width = 0;
    for ch in text.chars() {
        let len = ch.len_utf8();
        if width + len > 75 {
            out.push_str("\r\n ");
            width = 1;
        }
        out.push(ch);
        width += len;
    }
    out
}

fn line_name(text: &str) -> String {
    text.split([':', ';'])
        .next()
        .unwrap_or("")
        .to_ascii_uppercase()
}

fn is_begin(text: &str) -> bool {
    text.get(..6)
        .is_some_and(|p| p.eq_ignore_ascii_case("BEGIN:"))
}

fn is_end(text: &str) -> bool {
    text.get(..4)
        .is_some_and(|p| p.eq_ignore_ascii_case("END:"))
}

impl Doc {
    fn new(ics: &str, kind: &'static str) -> Doc {
        let mut lines: Vec<Line> = Vec::new();
        for phys in ics.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)) {
            if phys.is_empty() {
                continue;
            }
            match (phys.starts_with([' ', '\t']), lines.last_mut()) {
                (true, Some(last)) => {
                    last.raw.push_str("\r\n");
                    last.raw.push_str(phys);
                    last.text.push_str(&phys[1..]);
                }
                _ => lines.push(Line {
                    raw: phys.to_string(),
                    text: phys.to_string(),
                }),
            }
        }
        Doc {
            lines,
            removed: Vec::new(),
            kind,
        }
    }

    fn render(&self) -> String {
        let mut out = String::new();
        for l in &self.lines {
            out.push_str(&l.raw);
            out.push_str("\r\n");
        }
        out
    }

    /// Nesting depth of each line; a BEGIN/END line has the depth of the
    /// component it opens or closes (VCALENDAR = 0).
    fn depths(&self) -> Vec<usize> {
        let mut depth = 0usize;
        self.lines
            .iter()
            .map(|l| {
                if is_begin(&l.text) {
                    depth += 1;
                    depth - 1
                } else if is_end(&l.text) {
                    depth = depth.saturating_sub(1);
                    depth
                } else {
                    depth
                }
            })
            .collect()
    }

    /// BEGIN and END line indices of the main (non-override) component.
    fn master(&self) -> Option<(usize, usize)> {
        let depths = self.depths();
        let begin = format!("BEGIN:{}", self.kind);
        let end = format!("END:{}", self.kind);
        let mut i = 0;
        while i < self.lines.len() {
            if depths[i] == 1 && self.lines[i].text.eq_ignore_ascii_case(&begin) {
                let e = (i + 1..self.lines.len())
                    .find(|j| depths[*j] == 1 && self.lines[*j].text.eq_ignore_ascii_case(&end))?;
                let is_override = (i + 1..e)
                    .any(|j| depths[j] == 2 && line_name(&self.lines[j].text) == "RECURRENCE-ID");
                if !is_override {
                    return Some((i, e));
                }
                i = e;
            }
            i += 1;
        }
        None
    }

    /// The main component's own property lines, and where a new property
    /// goes: before its first sub-component (RFC 5545 order).
    fn own_props(&self) -> Result<(Vec<usize>, usize), ToolError> {
        let (begin, end) = self.master().ok_or(ToolError::Upstream)?;
        let depths = self.depths();
        let props = (begin + 1..end)
            .filter(|j| {
                depths[*j] == 2 && !is_begin(&self.lines[*j].text) && !is_end(&self.lines[*j].text)
            })
            .collect();
        let insert_at = (begin + 1..end)
            .find(|j| depths[*j] == 2 && is_begin(&self.lines[*j].text))
            .unwrap_or(end);
        Ok((props, insert_at))
    }

    /// Sets property `name` of the main component to the content line `text`.
    fn set(&mut self, name: &str, text: String) -> Result<(), ToolError> {
        let (props, insert_at) = self.own_props()?;
        let same: Vec<usize> = props
            .into_iter()
            .filter(|i| line_name(&self.lines[*i].text) == name)
            .collect();
        let new = Line {
            raw: fold(&text),
            text,
        };
        match same.split_first() {
            Some((first, rest)) => {
                self.removed.push(self.lines[*first].text.clone());
                self.lines[*first] = new;
                for i in rest.iter().rev() {
                    self.removed.push(self.lines.remove(*i).text);
                }
            }
            None => self.lines.insert(insert_at, new),
        }
        Ok(())
    }

    fn set_text(&mut self, name: &str, value: &str) -> Result<(), ToolError> {
        self.set(name, text_line(name, value))
    }

    /// Sets property `name` to the content line `line` when there is one,
    /// and removes it when there is none and `clear` says so. Else it
    /// stays as it is.
    fn apply(&mut self, name: &str, line: Option<String>, clear: bool) -> Result<(), ToolError> {
        match line {
            Some(line) => self.set(name, line),
            None if clear => self.remove(name),
            None => Ok(()),
        }
    }

    /// As `apply` for the description. HTML copies of the old one go with
    /// any change: clients that prefer them would still show them.
    fn apply_description(&mut self, text: Option<&str>, clear: bool) -> Result<(), ToolError> {
        if text.is_some() || clear {
            self.remove("X-ALT-DESC")?;
            self.remove("STYLED-DESCRIPTION")?;
        }
        self.apply(
            "DESCRIPTION",
            text.map(|d| text_line("DESCRIPTION", d)),
            clear,
        )
    }

    fn remove(&mut self, name: &str) -> Result<(), ToolError> {
        let (props, _) = self.own_props()?;
        for i in props.into_iter().rev() {
            if line_name(&self.lines[i].text) == name {
                self.removed.push(self.lines.remove(i).text);
            }
        }
        Ok(())
    }

    /// Replaces the main component's VALARMs with minutes-before alarms.
    fn replace_alarms(&mut self, minutes: &[u32]) -> Result<(), ToolError> {
        loop {
            let (begin, end) = self.master().ok_or(ToolError::Upstream)?;
            let depths = self.depths();
            let Some(a) = (begin + 1..end).find(|j| {
                depths[*j] == 2 && self.lines[*j].text.eq_ignore_ascii_case("BEGIN:VALARM")
            }) else {
                break;
            };
            let b = (a + 1..end)
                .find(|j| depths[*j] == 2 && self.lines[*j].text.eq_ignore_ascii_case("END:VALARM"))
                .ok_or(ToolError::Upstream)?;
            let gone: Vec<Line> = self.lines.drain(a..=b).collect();
            self.removed.extend(gone.into_iter().map(|l| l.text));
        }
        let (_, end) = self.master().ok_or(ToolError::Upstream)?;
        let new: Vec<Line> = minutes
            .iter()
            .flat_map(|m| {
                valarm(*m)
                    .split("\r\n")
                    .filter(|l| !l.is_empty())
                    .map(|l| Line {
                        raw: l.to_string(),
                        text: l.to_string(),
                    })
                    .collect::<Vec<_>>()
            })
            .collect();
        self.lines.splice(end..end, new);
        Ok(())
    }

    /// Adds a VTIMEZONE for an IANA zone the object does not define yet,
    /// generated by `calcard` (zone definitions carry no URI values).
    fn ensure_timezone(&mut self, tz: chrono_tz::Tz) -> Result<(), ToolError> {
        if tz == chrono_tz::UTC {
            return Ok(());
        }
        let tzid = format!("TZID:{}", tz.name());
        if self.lines.iter().any(|l| l.text == tzid) {
            return Ok(());
        }
        let probe = format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:x\r\nBEGIN:VEVENT\r\nUID:x\r\nDTSTAMP:20260101T000000Z\r\nDTSTART;TZID={}:20260101T000000\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
            tz.name()
        );
        let generated = Doc::new(&finish(&probe)?, "VTIMEZONE");
        let depths = generated.depths();
        let a = (0..generated.lines.len())
            .find(|i| {
                depths[*i] == 1
                    && generated.lines[*i]
                        .text
                        .eq_ignore_ascii_case("BEGIN:VTIMEZONE")
            })
            .ok_or(ToolError::Upstream)?;
        let b = (a..generated.lines.len())
            .find(|i| {
                depths[*i] == 1
                    && generated.lines[*i]
                        .text
                        .eq_ignore_ascii_case("END:VTIMEZONE")
            })
            .ok_or(ToolError::Upstream)?;
        let block = generated.lines[a..=b].to_vec();
        let depths = self.depths();
        let at = (0..self.lines.len())
            .find(|i| depths[*i] == 1 && is_begin(&self.lines[*i].text))
            .ok_or(ToolError::Upstream)?;
        self.lines.splice(at..at, block);
        Ok(())
    }

    fn touch(&mut self, now: DateTime<Utc>, sequence: Option<i64>) -> Result<(), ToolError> {
        self.set("DTSTAMP", format!("DTSTAMP:{}", stamp(now)))?;
        self.set("LAST-MODIFIED", format!("LAST-MODIFIED:{}", stamp(now)))?;
        if let Some(seq) = sequence {
            self.set("SEQUENCE", format!("SEQUENCE:{seq}"))?;
        }
        Ok(())
    }

    /// The edited text, after checking that every stored line no edit
    /// removed or replaced is still there byte for byte.
    fn finish(self, original: &str) -> Result<String, ToolError> {
        let before = Doc::new(original, self.kind);
        let mut kept: Vec<&str> = self.lines.iter().map(|l| l.raw.as_str()).collect();
        let mut removed = self.removed.clone();
        for line in &before.lines {
            if let Some(i) = removed.iter().position(|r| *r == line.text) {
                removed.swap_remove(i);
            } else if let Some(i) = kept.iter().position(|k| *k == line.raw) {
                kept.swap_remove(i);
            } else {
                tracing::error!("preservation check failed; write refused");
                return Err(ToolError::Upstream);
            }
        }
        Ok(self.render())
    }
}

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
        None if cal.components.iter().any(is_item) => Err(ToolError::invalid(match kind {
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

/// The zone of a stored date-time property: UTC, an IANA name, or a name the
/// calendar's own definitions resolve (e.g. Windows names).
fn stored_zone(
    cal: &ICalendar,
    comp: &ICalendarComponent,
    prop: ICalendarProperty,
) -> Option<chrono_tz::Tz> {
    match ical::anchor(comp, prop)? {
        ical::Anchor::Utc => Some(chrono_tz::UTC),
        ical::Anchor::Zoned(t) => {
            t.parse()
                .ok()
                .or_else(|| match cal.build_tz_resolver().resolve(&t)? {
                    calcard::common::timezone::Tz::Tz(z) => Some(z),
                    _ => None,
                })
        }
        _ => None,
    }
}

/// True when the stored property is written in exactly `tz` (same TZID).
fn written_in(comp: &ICalendarComponent, prop: ICalendarProperty, tz: chrono_tz::Tz) -> bool {
    match ical::anchor(comp, prop) {
        Some(ical::Anchor::Utc) => tz == chrono_tz::UTC,
        Some(ical::Anchor::Zoned(t)) => t == tz.name(),
        _ => false,
    }
}

fn is_recurring(comp: &ICalendarComponent) -> bool {
    comp.has_property(&ICalendarProperty::Rrule) || comp.has_property(&ICalendarProperty::Rdate)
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

/// True when every alarm of the main component is a relative DISPLAY or
/// AUDIO alarm, i.e. one the `alarms: [minutes]` input can express.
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

/// The times a patch gives an event: the zone they are written in, and the
/// start and the end where they change.
struct NewTimes {
    tz: chrono_tz::Tz,
    start: Option<When>,
    end: Option<When>,
}

/// Works out the new times of the event `comp` of `cal`, and checks that
/// the event still ends after it starts.
fn new_times(
    cal: &ICalendar,
    comp: &ICalendarComponent,
    patch: &EventInput,
    default_tz: chrono_tz::Tz,
) -> Result<NewTimes, ToolError> {
    let tz = match &patch.time_zone {
        Some(_) => crate::time::parse_tz(patch.time_zone.as_deref(), default_tz)?,
        None => stored_zone(cal, comp, ICalendarProperty::Dtstart).unwrap_or(default_tz),
    };
    let old_start = stored_when(comp, ICalendarProperty::Dtstart).ok_or(ToolError::Upstream)?;
    let old_end = stored_when(comp, ICalendarProperty::Dtend);
    let mut new_start = patch
        .start
        .as_deref()
        .map(|s| parse_when(s, tz))
        .transpose()?;
    // Start and end are written in one zone. When only the end changes and
    // the stored start is in another zone, the start is rewritten too, at the
    // same instant; a start without a known zone cannot be converted.
    let end_change = patch.end.is_some() || patch.duration_minutes.is_some();
    if new_start.is_none()
        && end_change
        && let When::Local(local) = old_start
        && !written_in(comp, ICalendarProperty::Dtstart, tz)
    {
        let zone = stored_zone(cal, comp, ICalendarProperty::Dtstart).ok_or_else(|| {
            ToolError::invalid(
                "this event's start has no known time zone; give start and end together",
            )
        })?;
        let instant = crate::time::resolve_local(calcard::common::timezone::Tz::from(zone), local)
            .ok_or(ToolError::Upstream)?;
        new_start = Some(When::Local(instant.with_timezone(&tz).naive_local()));
    }
    // The stored length, measured between instants (start and end may be in
    // different zones).
    let old_length = match (old_start, old_end) {
        (When::Date(_), Some(When::Date(_))) => old_end.and_then(|e| span(old_start, e)),
        (When::Local(_), Some(When::Local(_))) => {
            let at = |p| ical::prop_time(cal, comp, p, tz).map(|(t, _)| t.with_timezone(&Utc));
            match (at(ICalendarProperty::Dtstart), at(ICalendarProperty::Dtend)) {
                (Some(s), Some(e)) => Some(e - s),
                _ => None,
            }
        }
        _ => None,
    };
    // The end the patch names; else a moved start keeps the length.
    let given = given_end(
        new_start.unwrap_or(old_start),
        patch.end.as_deref(),
        patch.duration_minutes,
        tz,
    )?;
    let new_end = given.or_else(|| new_start.and_then(|s| old_length.map(|d| shift(s, d))));
    if let Some(e) = new_end.or(old_end) {
        let start = new_start.unwrap_or(old_start);
        // Both written in `tz` now when either changed: compare instants.
        let ordered = match (start, e) {
            (When::Local(a), When::Local(b)) if new_start.is_some() || new_end.is_some() => {
                let zone = calcard::common::timezone::Tz::from(tz);
                match (
                    crate::time::resolve_local(zone, a),
                    crate::time::resolve_local(zone, b),
                ) {
                    (Some(a), Some(b)) => Some(b - a),
                    _ => span(start, e),
                }
            }
            _ => span(start, e),
        };
        match ordered {
            Some(d) if d > TimeDelta::zero() => {}
            Some(_) => return Err(ToolError::invalid("end must be after start")),
            None => {
                return Err(ToolError::invalid(
                    "start and end must both be dates (all-day) or both date-times",
                ));
            }
        }
    }
    Ok(NewTimes {
        tz,
        start: new_start,
        end: new_end,
    })
}

/// Applies `patch` to the event in `ics` (the text Stalwart stores) in
/// place. `whole_series` must be set to change the timing of a recurring
/// event.
pub fn patch_event(
    ics: &str,
    patch: &EventInput,
    whole_series: bool,
    default_tz: chrono_tz::Tz,
    now: DateTime<Utc>,
) -> Result<String, ToolError> {
    checked_alarms(&patch.alarms)?;
    checked_duration(patch.duration_minutes)?;
    let cal = ICalendar::parse(ics).map_err(|_| ToolError::Upstream)?;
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
        if is_recurring(&cal.components[m]) && !whole_series {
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
    let NewTimes {
        tz,
        start: new_start,
        end: new_end,
    } = new_times(&cal, comp, patch, default_tz)?;
    let rrule = patch
        .recurrence_rule
        .as_deref()
        .map(checked_rrule)
        .transpose()?;
    let sequence =
        timing.then(|| ical::integer(comp, ICalendarProperty::Sequence).unwrap_or(0) + 1);

    let mut doc = Doc::new(ics, "VEVENT");
    if let Some(s) = &patch.summary {
        doc.set_text("SUMMARY", s)?;
    }
    if let Some(s) = new_start {
        doc.set("DTSTART", when_line("DTSTART", s, tz))?;
    }
    if let Some(e) = new_end {
        doc.remove("DURATION")?;
        doc.set("DTEND", when_line("DTEND", e, tz))?;
    }
    if new_start.is_some() || new_end.is_some() {
        doc.ensure_timezone(tz)?;
    }
    doc.apply(
        "LOCATION",
        patch.location.as_deref().map(|l| text_line("LOCATION", l)),
        clears(EventField::Location),
    )?;
    doc.apply_description(
        patch.description.as_deref(),
        clears(EventField::Description),
    )?;
    doc.apply(
        "RRULE",
        rrule.map(|r| format!("RRULE:{r}")),
        clears(EventField::RecurrenceRule),
    )?;
    doc.touch(now, sequence)?;
    if alarms_change {
        doc.replace_alarms(&patch.alarms.clone().unwrap_or_default())?;
    }
    doc.finish(ics)
}

/// Applies `patch` to the task in `ics` (the text Stalwart stores) in place.
pub fn patch_task(
    ics: &str,
    patch: &TaskInput,
    default_tz: chrono_tz::Tz,
    now: DateTime<Utc>,
) -> Result<String, ToolError> {
    let cal = ICalendar::parse(ics).map_err(|_| ToolError::Upstream)?;
    let m = master(&cal, ICalendarComponentType::VTodo)?;
    refuse_attendees(&cal)?;
    if patch.status == Some(TaskStatus::Completed) && is_recurring(&cal.components[m]) {
        return Err(ToolError::refused(
            "recurring_task",
            "this is a recurring task; complete it in a task app so the next occurrence is created",
        ));
    }
    let clears = |f| patch.clear.contains(&f);
    let comp = &cal.components[m];
    let tz = match &patch.time_zone {
        Some(_) => crate::time::parse_tz(patch.time_zone.as_deref(), default_tz)?,
        None => stored_zone(&cal, comp, ICalendarProperty::Due)
            .or_else(|| stored_zone(&cal, comp, ICalendarProperty::Dtstart))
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
    let was_completed = ical::status(comp) == Some("completed");
    let sequence =
        significant.then(|| ical::integer(comp, ICalendarProperty::Sequence).unwrap_or(0) + 1);

    let mut doc = Doc::new(ics, "VTODO");
    if let Some(s) = &patch.summary {
        doc.set_text("SUMMARY", s)?;
    }
    doc.apply(
        "DUE",
        due.map(|d| when_line("DUE", d, tz)),
        clears(TaskField::Due),
    )?;
    doc.apply(
        "DTSTART",
        start.map(|d| when_line("DTSTART", d, tz)),
        clears(TaskField::Start),
    )?;
    if due.is_some() || start.is_some() {
        doc.ensure_timezone(tz)?;
    }
    doc.apply(
        "PRIORITY",
        priority.map(|p| format!("PRIORITY:{p}")),
        clears(TaskField::Priority),
    )?;
    doc.apply_description(patch.description.as_deref(), clears(TaskField::Description))?;
    match patch.status {
        Some(TaskStatus::Completed) => {
            doc.set("STATUS", "STATUS:COMPLETED".into())?;
            doc.set("COMPLETED", format!("COMPLETED:{}", stamp(now)))?;
            doc.set("PERCENT-COMPLETE", "PERCENT-COMPLETE:100".into())?;
        }
        Some(other) => {
            doc.set("STATUS", format!("STATUS:{}", status_text(other)))?;
            doc.remove("COMPLETED")?;
            // Reopening: a stored 100 % would still mark it done.
            if was_completed && percent.is_none() {
                doc.remove("PERCENT-COMPLETE")?;
            }
        }
        None => {}
    }
    if let (Some(p), false) = (percent, patch.status == Some(TaskStatus::Completed)) {
        doc.set("PERCENT-COMPLETE", format!("PERCENT-COMPLETE:{p}"))?;
    }
    doc.touch(now, sequence)?;
    doc.finish(ics)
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
        let ics = new_event(&event("2026-06-01T09:00"), BERLIN, now()).unwrap();
        assert!(
            lines(&ics)
                .iter()
                .any(|l| l.starts_with("UID:") && l.ends_with("@stalwart-mcp")),
            "{ics}"
        );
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
        let ics = new_event(&event("2026-06-01T07:00:00Z"), BERLIN, now()).unwrap();
        assert!(
            has(&ics, "DTSTART;TZID=Europe/Berlin:20260601T090000"),
            "{ics}"
        );
    }

    #[test]
    fn explicit_time_zone_wins() {
        let mut e = event("2026-06-01T09:00");
        e.time_zone = Some("America/New_York".into());
        let ics = new_event(&e, BERLIN, now()).unwrap();
        assert!(
            has(&ics, "DTSTART;TZID=America/New_York:20260601T090000"),
            "{ics}"
        );
    }

    #[test]
    fn all_day_event_from_date() {
        let ics = new_event(&event("2026-06-01"), BERLIN, now()).unwrap();
        assert!(has(&ics, "DTSTART;VALUE=DATE:20260601"), "{ics}");
        assert!(has(&ics, "DTEND;VALUE=DATE:20260602"), "{ics}");
        let mut multi = event("2026-06-01");
        multi.end = Some("2026-06-04".into());
        let ics = new_event(&multi, BERLIN, now()).unwrap();
        assert!(has(&ics, "DTEND;VALUE=DATE:20260604"), "{ics}");
    }

    #[test]
    fn duration_minutes_sets_end() {
        let mut e = event("2026-06-01T09:00");
        e.duration_minutes = Some(30);
        let ics = new_event(&e, BERLIN, now()).unwrap();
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
        let ics = new_event(&e, BERLIN, now()).unwrap();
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
        let ics = new_event(&e, BERLIN, now()).unwrap();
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
        let ics = new_event(&e, BERLIN, now()).unwrap();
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
        let ics = new_task(&t, BERLIN, now()).unwrap();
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
        let ics = new_event(&event("2026-06-01T09:00"), BERLIN, now()).unwrap();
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
    const URIS: &str = include_str!("../tests/fixtures/write/uris.ics");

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

    /// Every unfolded line of `before` other than the `changed` properties
    /// appears verbatim in `after`.
    fn assert_untouched_lines_kept(before: &str, after: &str, changed: &[&str]) {
        let kept = lines(after);
        for line in lines(before) {
            let name = line.split([':', ';']).next().unwrap_or("");
            if changed.contains(&name) {
                continue;
            }
            assert!(
                kept.contains(&line),
                "lost or rewrote {line:?}\n--- after:\n{after}"
            );
        }
    }

    const STAMPS: [&str; 4] = ["SUMMARY", "DTSTAMP", "LAST-MODIFIED", "SEQUENCE"];

    #[test]
    fn patch_preserves_unknown_data() {
        for fixture in [THUNDERBIRD, APPLE, URIS] {
            let out = patch_event(fixture, &rename("Renamed"), false, BERLIN, now()).unwrap();
            assert_untouched_lines_kept(fixture, &out, &STAMPS);
            assert!(lines(&out).contains(&"SUMMARY:Renamed".to_string()));
        }
    }

    #[test]
    fn patch_keeps_uri_values_and_inline_attachments_byte_identical() {
        let out = patch_event(URIS, &rename("Renamed"), false, BERLIN, now()).unwrap();
        for line in [
            "X-APPLE-STRUCTURED-LOCATION;VALUE=URI;X-TITLE=\"Corner Café\":geo:52.520008,13.404954",
            "URL:https://example.com/a,b;c?d=e,f",
            "CONFERENCE;VALUE=URI:tel:+1-412-555-0123,,,654321",
            "ATTACH;ENCODING=BASE64;FMTTYPE=text/plain;VALUE=BINARY:SGVsbG8gd29ybGQ=",
        ] {
            assert!(out.contains(line), "{line} changed:\n{out}");
        }
        assert!(out.contains("DESCRIPTION:A long description that is folded over more than one physical l\r\n ine"), "folding kept");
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
    #[test]
    fn preservation_guard_refuses_a_silent_change() {
        let mut doc = Doc::new(URIS, "VEVENT");
        let i = doc
            .lines
            .iter()
            .position(|l| l.text.starts_with("URL:"))
            .unwrap();
        doc.lines[i].raw = "URL:https://example.com/a\\,b".into();
        assert_eq!(doc.finish(URIS), Err(ToolError::Upstream));
    }

    #[test]
    fn moving_into_a_new_zone_adds_its_vtimezone() {
        let p = EventInput {
            start: Some("2027-01-15T19:00".into()),
            time_zone: Some("America/New_York".into()),
            ..Default::default()
        };
        let out = patch_event(THUNDERBIRD, &p, false, BERLIN, now()).unwrap();
        assert!(
            has(&out, "DTSTART;TZID=America/New_York:20270115T190000"),
            "{out}"
        );
        assert!(has(&out, "TZID:America/New_York"), "VTIMEZONE added: {out}");
        assert!(has(&out, "TZID:Europe/Berlin"), "old zone kept: {out}");
        assert!(ical::parse(&out).is_some());
    }
    #[test]
    fn end_only_patch_in_another_zone_rewrites_start_and_compares_instants() {
        let ny = THUNDERBIRD
            .replace(
                "TZID=Europe/Berlin:20270115T190000",
                "TZID=America/New_York:20270115T090000",
            )
            .replace(
                "TZID=Europe/Berlin:20270115T210000",
                "TZID=America/New_York:20270115T100000",
            );
        // 14:00 Berlin is 08:00 New York: before the 09:00 start.
        let p = EventInput {
            end: Some("2027-01-15T14:00".into()),
            time_zone: Some("Europe/Berlin".into()),
            ..Default::default()
        };
        assert!(matches!(
            patch_event(&ny, &p, false, BERLIN, now()),
            Err(ToolError::InvalidArgument(_))
        ));
        // 17:00 Berlin is fine; both ends are then written in Berlin.
        let p = EventInput {
            end: Some("2027-01-15T17:00".into()),
            time_zone: Some("Europe/Berlin".into()),
            ..Default::default()
        };
        let out = patch_event(&ny, &p, false, BERLIN, now()).unwrap();
        assert!(
            has(&out, "DTSTART;TZID=Europe/Berlin:20270115T150000"),
            "{out}"
        );
        assert!(
            has(&out, "DTEND;TZID=Europe/Berlin:20270115T170000"),
            "{out}"
        );
    }

    #[test]
    fn end_only_patch_on_floating_start_is_refused() {
        let floating = URIS
            .replace("DTSTART:20270120T120000Z", "DTSTART:20270120T120000")
            .replace("DTEND:20270120T130000Z", "DTEND:20270120T130000");
        let p = EventInput {
            end: Some("2027-01-20T14:00".into()),
            ..Default::default()
        };
        assert!(matches!(
            patch_event(&floating, &p, false, BERLIN, now()),
            Err(ToolError::InvalidArgument(_))
        ));
    }

    #[test]
    fn end_only_patch_keeps_windows_zone_event_length() {
        let outlook = include_str!("../tests/fixtures/event-outlook.ics");
        let p = EventInput {
            end: Some("2026-05-20T15:30".into()),
            ..Default::default()
        };
        let out = patch_event(outlook, &p, false, chrono_tz::America::New_York, now()).unwrap();
        let cal = ical::parse(&out).unwrap();
        let comp = cal
            .components
            .iter()
            .find(|c| c.component_type == ICalendarComponentType::VEvent)
            .unwrap();
        let (s, _) =
            ical::prop_time(&cal, comp, ICalendarProperty::Dtstart, chrono_tz::UTC).unwrap();
        let (e, _) = ical::prop_time(&cal, comp, ICalendarProperty::Dtend, chrono_tz::UTC).unwrap();
        assert_eq!(
            (e - s).num_minutes(),
            90,
            "read in the event's own zone: {out}"
        );
    }

    #[test]
    fn reopening_task_clears_percent_complete() {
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
        assert!(
            !lines(&open)
                .iter()
                .any(|l| l.starts_with("PERCENT-COMPLETE")),
            "{open}"
        );
    }

    #[test]
    fn rdate_series_timing_needs_whole_series() {
        let rdate = THUNDERBIRD.replace(
            "SEQUENCE:2\r\n",
            "SEQUENCE:2\r\nRDATE;TZID=Europe/Berlin:20270122T190000\r\n",
        );
        let moved = EventInput {
            start: Some("2027-01-15T20:00".into()),
            ..Default::default()
        };
        assert!(matches!(
            patch_event(&rdate, &moved, false, BERLIN, now()),
            Err(ToolError::Refused { .. })
        ));
    }

    #[test]
    fn description_change_removes_stale_html_copies() {
        let styled = URIS.replace("X-CUSTOM-PROP", "X-ALT-DESC;FMTTYPE=text/html:<b>old</b>\r\nSTYLED-DESCRIPTION;VALUE=TEXT;FMTTYPE=text/html:<b>old</b>\r\nX-CUSTOM-PROP");
        let p = EventInput {
            description: Some("new".into()),
            ..Default::default()
        };
        let out = patch_event(&styled, &p, false, BERLIN, now()).unwrap();
        assert!(
            !out.contains("X-ALT-DESC") && !out.contains("STYLED-DESCRIPTION"),
            "{out}"
        );
        assert!(has(&out, "DESCRIPTION:new"));
    }
    #[test]
    fn non_ascii_line_start_does_not_panic() {
        let odd = URIS.replace("X-CUSTOM-PROP", "XÄÄÄ:1\r\nX-CUSTOM-PROP");
        let out = patch_event(&odd, &rename("Renamed"), false, BERLIN, now()).unwrap();
        assert!(out.contains("XÄÄÄ:1"), "{out}");
    }
    #[test]
    fn extreme_inputs_are_invalid_arguments() {
        let far = EventInput {
            summary: Some("x".into()),
            start: Some("+262142-12-31".into()),
            ..Default::default()
        };
        assert!(matches!(
            new_event(&far, BERLIN, now()),
            Err(ToolError::InvalidArgument(_))
        ));
        let long = EventInput {
            duration_minutes: Some(u32::MAX),
            ..event("2026-06-01T09:00")
        };
        assert!(matches!(
            new_event(&long, BERLIN, now()),
            Err(ToolError::InvalidArgument(_))
        ));
        let alarms = EventInput {
            alarms: Some(vec![5; 11]),
            ..event("2026-06-01T09:00")
        };
        assert!(matches!(
            new_event(&alarms, BERLIN, now()),
            Err(ToolError::InvalidArgument(_))
        ));
        let p = EventInput {
            duration_minutes: Some(u32::MAX),
            ..Default::default()
        };
        assert!(matches!(
            patch_event(THUNDERBIRD, &p, false, BERLIN, now()),
            Err(ToolError::InvalidArgument(_))
        ));
    }
}
