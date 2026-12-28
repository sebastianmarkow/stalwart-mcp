use calcard::icalendar::{
    ICalendarComponent, ICalendarComponentType, ICalendarProperty, ICalendarValue,
};
use serde_json::{Map, Value, json};

use super::{Caller, Ctx, Stored, ToolSpec, parse};
use crate::caldav::Comp;
use crate::error::ToolError;
use crate::{ical, ids};

#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Args {
    /// Id of an event or task from list_events or list_tasks.
    id: String,
    /// Also return the iCalendar text as stored.
    #[serde(default)]
    raw: bool,
}

pub fn spec() -> ToolSpec {
    ToolSpec::new::<Args>(
        "get_item",
        "Get an event or task",
        "Get one event or task in full, with the etag a change or a deletion needs. A \
            recurring event comes as the whole series: start and end are its first occurrence, \
            and list_events gives the dates of later ones. All-day end dates are exclusive.",
        super::Scope::Either(crate::config::Level::Read),
        super::Hints::READ_CONTENT,
    )
}

/// Characters of a description returned by get_item.
const ITEM_DESCRIPTION_CHARS: usize = 20_000;

/// The stored iCalendar text, unless it would not fit in a tool result
/// (large inline attachments).
fn raw_field(text: &str) -> Option<&str> {
    (text.len() <= super::RESULT_BUDGET_BYTES).then_some(text)
}

/// The fields of a JSON object, in the order they were written.
fn fields(object: Value) -> Map<String, Value> {
    match object {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

fn lower(s: &str) -> String {
    s.to_ascii_lowercase()
}

fn person(entry: &calcard::icalendar::ICalendarEntry, with_status: bool) -> Value {
    let (params, value) = ical::content_line(entry);
    let email = value
        .strip_prefix("mailto:")
        .or_else(|| value.strip_prefix("MAILTO:"))
        .unwrap_or(&value)
        .to_string();
    let mut v = json!({"email": email, "name": ical::param(&params, "CN")});
    if with_status {
        v["partstat"] = json!(ical::param(&params, "PARTSTAT").map(lower));
        v["role"] = json!(ical::param(&params, "ROLE").map(lower));
    }
    v
}

pub async fn call(ctx: &Ctx, caller: Caller<'_>, args: Value) -> Result<Value, ToolError> {
    let args: Args = parse(args)?;
    item_json(ctx, caller, &args.id, args.raw).await
}

/// A stored item `caller` may read, and the collection it is in.
pub(crate) struct Loaded {
    pub(crate) item: crate::caldav::RawItem,
    pub(crate) collection_id: String,
}

/// The item stored under `id`, if `caller` may read it: an event needs the
/// calendar level, a task the tasks level. The check comes before anything
/// of the item is looked at for an answer.
pub(crate) async fn load(ctx: &Ctx, caller: Caller<'_>, id: &str) -> Result<Loaded, ToolError> {
    let dav = ctx.dav().await?;
    let href = ids::decode(dav.home(), id)?;
    let Some((collection_href, _)) = href.rsplit_once('/').filter(|(_, name)| !name.is_empty())
    else {
        return Err(ToolError::InvalidId);
    };
    let collection_id = ids::encode(dav.home(), &format!("{collection_href}/"))?;
    let item = dav.get(&href).await?;
    Stored::of(&item.text).check(caller, crate::config::Level::Read)?;
    Ok(Loaded {
        item,
        collection_id,
    })
}

/// What an event or task says, as the tools return it.
pub(crate) struct Content {
    pub(crate) kind: Comp,
    /// Whether the description was longer than asked for.
    pub(crate) description_cut: bool,
    /// The fields of `get_item` after the ids, in their order.
    pub(crate) fields: Map<String, Value>,
}

impl Content {
    /// The fields named, as far as they are set, in the order named.
    pub(crate) fn pick(&self, names: &[&str]) -> Map<String, Value> {
        names
            .iter()
            .filter_map(|name| Some((name.to_string(), self.fields.get(*name)?.clone())))
            .collect()
    }

    /// What a write result says of the item as stored.
    pub(crate) fn core(&self) -> Map<String, Value> {
        self.pick(match self.kind {
            Comp::Event => &["summary", "start", "end", "all_day", "time_zone"],
            Comp::Task => &["summary", "due", "status"],
        })
    }
}

/// The content of the event or task in `text` (of a series: its master),
/// with a description of at most `description_chars` characters. All-day
/// and floating times are read in `tz`. None for text that holds neither.
pub(crate) fn content(text: &str, tz: chrono_tz::Tz, description_chars: usize) -> Option<Content> {
    let cal = ical::parse(text)?;
    let is_item = |c: &&ICalendarComponent| {
        matches!(
            c.component_type,
            ICalendarComponentType::VEvent | ICalendarComponentType::VTodo
        )
    };
    let main_idx = cal
        .components
        .iter()
        .position(|c| is_item(&c) && !c.is_recurrence_override())
        .or_else(|| cal.components.iter().position(|c| is_item(&c)))?;
    let comp = &cal.components[main_idx];
    let is_task = comp.component_type == ICalendarComponentType::VTodo;

    let fmt = |c: &ICalendarComponent, p| {
        ical::prop_time(&cal, c, p, tz).map(|(t, a)| ical::format_time(&t, &a))
    };
    let start_anchor = ical::anchor(comp, ICalendarProperty::Dtstart);

    let exdates: Vec<String> = comp
        .properties(&ICalendarProperty::Exdate)
        .flat_map(|e| {
            let tzid = ical::param(&ical::content_line(e).0, "TZID").map(str::to_string);
            let resolver = cal.build_tz_resolver().with_default(tz);
            e.values
                .iter()
                .filter_map(|v| match v {
                    ICalendarValue::PartialDateTime(p) => {
                        let anchor = ical::Anchor::of(tzid.as_deref(), p);
                        let zone = resolver.resolve_or_default(tzid.as_deref());
                        p.to_date_time_with_tz(zone)
                            .map(|t| ical::format_time(&t, &anchor))
                    }
                    _ => None,
                })
                .collect::<Vec<_>>()
        })
        .collect();

    let uid = comp.uid();
    let overrides: Vec<Value> = cal
        .components
        .iter()
        .filter(|c| is_item(c) && c.is_recurrence_override() && c.uid() == uid)
        .map(|c| {
            json!({
                "recurrence_id": fmt(c, ICalendarProperty::RecurrenceId),
                "start": fmt(c, ICalendarProperty::Dtstart),
                "end": fmt(c, ICalendarProperty::Dtend),
                "summary": ical::text(c, ICalendarProperty::Summary),
            })
        })
        .collect();

    let alarms: Vec<Value> = cal
        .alarms_for_id(main_idx as u32)
        .map(|a| {
            let raw = |p| a.property(&p).map(|e| ical::content_line(e).1);
            json!({
                "action": raw(ICalendarProperty::Action).map(|s| lower(&s)),
                "trigger": raw(ICalendarProperty::Trigger),
            })
        })
        .collect();

    let line = |p| comp.property(&p).map(|e| ical::content_line(e).1);
    let description = ical::text(comp, ICalendarProperty::Description);
    let description_cut = description
        .as_ref()
        .is_some_and(|d| d.chars().count() > description_chars);
    let mut out = fields(json!({
        "summary": ical::text(comp, ICalendarProperty::Summary),
        "description": description.map(|d| crate::text::cut(&d, description_chars)),
        "location": ical::text(comp, ICalendarProperty::Location),
        "start": fmt(comp, ICalendarProperty::Dtstart),
    }));
    out.extend(fields(if is_task {
        json!({
            "due": fmt(comp, ICalendarProperty::Due),
            "completed": fmt(comp, ICalendarProperty::Completed),
            "priority": ical::integer(comp, ICalendarProperty::Priority).filter(|p| *p != 0),
        })
    } else {
        // An event stored with a length has its end worked out.
        let end = fmt(comp, ICalendarProperty::Dtend).or_else(|| {
            let (start, anchor) = ical::prop_time(&cal, comp, ICalendarProperty::Dtstart, tz)?;
            let end = start.checked_add_signed(ical::duration(comp)?)?;
            Some(ical::format_time(&end, &anchor))
        });
        json!({"end": end})
    }));
    out.extend(fields(json!({
        // Only when it is one: a date says so already, and absent means
        // unset.
        "all_day": if is_task {
            ical::task_is_all_day(comp)
        } else {
            start_anchor == Some(ical::Anchor::AllDay)
        }
        .then_some(true),
        "time_zone": start_anchor.as_ref().and_then(ical::time_zone_name),
        "status": ical::status(comp),
        "recurrence_rule": line(ICalendarProperty::Rrule),
        "exdates": exdates,
        "overrides": overrides,
        "alarms": alarms,
        "organizer": comp
            .property(&ICalendarProperty::Organizer)
            .map(|e| person(e, false)),
        "attendees": comp
            .properties(&ICalendarProperty::Attendee)
            .map(|e| person(e, true))
            .collect::<Vec<_>>(),
    })));
    Some(Content {
        kind: if is_task { Comp::Task } else { Comp::Event },
        description_cut,
        fields: out,
    })
}

/// One item as `get_item` returns it, if `caller` may read what is stored
/// under the id (`load`). All-day and floating times are read in the
/// server's default zone.
pub async fn item_json(
    ctx: &Ctx,
    caller: Caller<'_>,
    id: &str,
    raw: bool,
) -> Result<Value, ToolError> {
    let Loaded {
        item,
        collection_id,
    } = load(ctx, caller, id).await?;
    if ical::parse(&item.text).is_none() {
        return Err(ToolError::Upstream);
    }
    let content = content(&item.text, ctx.cfg.default_timezone, ITEM_DESCRIPTION_CHARS)
        .ok_or(ToolError::NotFound)?;
    // The warning first: it has to be read before the content.
    let mut out = fields(json!({
        "content_warning": super::CALENDAR_CONTENT_WARNING,
        "kind": content.kind.name(),
        "id": id,
        "collection_id": collection_id,
        "etag": item.etag,
    }));
    // The one sign of completeness, always there: whether the description
    // was cut, or the raw text asked for was too large to return.
    let mut truncated = content.description_cut;
    out.extend(content.fields);
    if raw {
        let raw = raw_field(&item.text);
        out.insert("raw".into(), json!(raw));
        truncated |= raw.is_none();
    }
    out.insert("truncated".into(), json!(truncated));
    Ok(Value::Object(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn oversized_raw_is_withheld() {
        let large = "x".repeat(super::super::RESULT_BUDGET_BYTES + 1);
        assert_eq!(raw_field(&large), None);
        assert_eq!(raw_field("BEGIN:VCALENDAR"), Some("BEGIN:VCALENDAR"));
    }
}
