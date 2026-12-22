//! Write tools: create, update and delete events and tasks.

use serde_json::Value;

use super::{Caller, Ctx, Hints, Scope, Stored, ToolSpec, parse};
use crate::caldav::{Comp, Precondition, RawCollection, RawItem};
use crate::config::Level;
use crate::error::ToolError;
use crate::ical_write::{self, EventInput, TaskInput, TaskStatus};
use crate::{ical, ids};

const CREATE: Hints = Hints {
    read_only: false,
    destructive: false,
    idempotent: false,
    open_world: false,
};
/// Updates and deletes are conditional on the etag, so repeating one is
/// harmless.
const CHANGE: Hints = Hints {
    read_only: false,
    destructive: true,
    idempotent: true,
    open_world: false,
};

#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct UpdateEventArgs {
    /// Id from list_events or get_item.
    id: String,
    /// The etag from the read the change is based on.
    etag: String,
    /// Required to change the time or rule of a recurring event: the change
    /// applies to every occurrence.
    #[serde(default)]
    whole_series: bool,
    summary: Option<String>,
    /// New start, same forms as in create_event. A time change gives start
    /// and end together.
    start: Option<String>,
    /// New end.
    end: Option<String>,
    /// IANA zone for the new start and end. Default: the event's own zone.
    time_zone: Option<String>,
    /// "" removes it.
    location: Option<String>,
    /// Replaces the description; "" removes it. An event that list_events
    /// shows without a description has none.
    description: Option<String>,
    /// iCalendar RRULE; "" removes it.
    recurrence_rule: Option<String>,
    /// Replaces all alarms: minutes before the start. [] removes them.
    alarms: Option<Vec<u32>>,
}

#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct DeleteArgs {
    /// Id of an event or task.
    id: String,
    /// The etag from the read the deletion is based on.
    etag: String,
    /// Required to delete a recurring event or task: it removes every
    /// occurrence.
    #[serde(default)]
    whole_series: bool,
}

#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct UpdateTaskArgs {
    /// Id from list_tasks or get_item.
    id: String,
    /// The etag from the read the change is based on.
    etag: String,
    summary: Option<String>,
    /// YYYY-MM-DD, a date-time in the server's time zone, or RFC 3339; ""
    /// removes it.
    due: Option<String>,
    /// Same forms as due; "" removes it.
    start: Option<String>,
    /// 1 (highest) to 9 (lowest); 0 removes it.
    priority: Option<u8>,
    /// Replaces the description; "" removes it. A task that list_tasks
    /// shows without a description has none.
    description: Option<String>,
    /// needs-action, in-process, completed or cancelled. Completing sets the
    /// completion time.
    status: Option<TaskStatus>,
}

/// An etag as Stalwart compares it: quoted and strong.
fn normalised_etag(etag: &str) -> String {
    let bare = etag.trim().trim_start_matches("W/").trim_matches('"');
    format!("\"{bare}\"")
}

#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct CreateEventArgs {
    /// Collection to create it in (id from list_collections). Default: the
    /// configured default, or the only collection that holds events.
    collection_id: Option<String>,
    summary: String,
    /// YYYY-MM-DD for an all-day event, else YYYY-MM-DDTHH:MM[:SS] in
    /// time_zone, or RFC 3339 with an offset.
    start: String,
    /// End, same form as start; all-day end dates are exclusive. Default:
    /// start + 60 minutes, or the next day for all-day events.
    end: Option<String>,
    /// IANA zone the event is stored in. Default: the server's default zone.
    time_zone: Option<String>,
    location: Option<String>,
    description: Option<String>,
    /// iCalendar RRULE, e.g. FREQ=WEEKLY;BYDAY=MO,WE;UNTIL=20270301 (that
    /// day included).
    recurrence_rule: Option<String>,
    /// Reminders as minutes before the start, e.g. [15].
    alarms: Option<Vec<u32>>,
}

#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct CreateTaskArgs {
    /// Task list to create it in (id from list_collections). Default: the
    /// configured default, or the only collection that holds tasks.
    collection_id: Option<String>,
    summary: String,
    /// YYYY-MM-DD, a date-time in the server's time zone, or RFC 3339.
    due: Option<String>,
    /// Same forms as due.
    start: Option<String>,
    /// 1 (highest) to 9 (lowest).
    priority: Option<u8>,
    description: Option<String>,
}

pub fn specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec::new::<DeleteArgs>(
            "delete_item",
            "Delete an event or task",
            "Delete an event or a task for good; there is no undo. To keep its text, call \
                get_item with raw: true first. Needs the etag from your read; a conflict means \
                the item changed since. An item with attendees is refused, and a recurring \
                one needs whole_series: true, which removes every occurrence.",
            Scope::Either(Level::Write),
            CHANGE,
        )
        .budget(super::Budget::Delete),
        ToolSpec::new::<UpdateEventArgs>(
            "update_event",
            "Change an event",
            "Change fields of an event. Fields left out or null stay as they are, and \
                everything else stored in the event is kept. Needs the etag from your read; \
                after a conflict, read the event again. An event with attendees is refused.",
            Scope::Calendar(Level::Write),
            CHANGE,
        )
        .budget(super::Budget::Write),
        ToolSpec::new::<UpdateTaskArgs>(
            "update_task",
            "Change a task",
            "Change fields of a task, e.g. status completed to tick it off. Fields \
                left out or null stay as they are. Needs the etag from your read; after a \
                conflict, read the task again.",
            Scope::Tasks(Level::Write),
            CHANGE,
        )
        .budget(super::Budget::Write),
        ToolSpec::new::<CreateEventArgs>(
            "create_event",
            "Create an event",
            "Create a calendar event. Times are stored in a named time zone, so a \
                recurring event keeps its local time across daylight-saving changes. A new \
                event has no attendees. The result's set names the fields stored. Every \
                call creates one: after an error, look with list_events before calling again.",
            Scope::Calendar(Level::Write),
            CREATE,
        )
        .budget(super::Budget::Write),
        ToolSpec::new::<CreateTaskArgs>(
            "create_task",
            "Create a task",
            "Create a task (to-do). Use it for reminders to do something; a task has \
                no alarm. The result's set names the fields stored. Every call creates one: \
                after an error, look with list_tasks before calling again.",
            Scope::Tasks(Level::Write),
            CREATE,
        )
        .budget(super::Budget::Write),
    ]
}

/// Where a new item goes: the given collection, the configured default, or
/// the only candidate.
async fn target(
    ctx: &Ctx,
    caller: Caller<'_>,
    collection_id: Option<&str>,
    comp: Comp,
) -> Result<RawCollection, ToolError> {
    let dav = ctx.dav().await?;
    let all = dav.collections().await?;
    let id_of = |c: &RawCollection| ids::encode(dav.home(), &c.href).unwrap_or_default();
    let holds = |c: &RawCollection| c.components.contains(&comp);
    let wanted = match collection_id {
        Some(id) => {
            let href = ids::decode(dav.home(), id)?;
            // A collection the key is not shown in list_collections is
            // not there for it.
            Some(
                all.iter()
                    .find(|c| c.href == href && super::collections::shown(caller, c))
                    .ok_or(ToolError::NotFound)?,
            )
        }
        None => {
            let default = match comp {
                Comp::Event => ctx.cfg.default_event_collection.as_deref(),
                Comp::Task => ctx.cfg.default_task_collection.as_deref(),
            };
            match default {
                // As an id first: an id names one collection, and a
                // display name may be the id of another.
                Some(d) => Some(
                    all.iter()
                        .find(|c| id_of(c) == d)
                        .or_else(|| all.iter().find(|c| c.name.as_deref() == Some(d)))
                        .ok_or_else(|| {
                            ToolError::invalid(format!(
                                "the configured default collection {d:?} does not exist"
                            ))
                        })?,
                ),
                None => {
                    let candidates: Vec<&RawCollection> = all.iter().filter(|c| holds(c)).collect();
                    match candidates.as_slice() {
                        [only] => Some(*only),
                        [] => {
                            return Err(ToolError::invalid(format!(
                                "no collection holds {}: one has to be created in a calendar app",
                                comp.plural()
                            )));
                        }
                        _ => {
                            let list: Vec<String> = candidates
                                .iter()
                                .map(|c| {
                                    format!(
                                        "{} ({})",
                                        c.name.as_deref().unwrap_or("unnamed"),
                                        id_of(c)
                                    )
                                })
                                .collect();
                            return Err(ToolError::invalid(format!(
                                "several collections hold {}: {}; pass collection_id",
                                comp.plural(),
                                list.join(", ")
                            )));
                        }
                    }
                }
            }
        }
    };
    let c = wanted.ok_or(ToolError::NotFound)?;
    if !holds(c) {
        // Only the configured default gets here unseen: a collection the
        // key is not shown is not named to it.
        let which = if super::collections::shown(caller, c) {
            format!("collection {:?}", c.name.as_deref().unwrap_or("unnamed"))
        } else {
            "this collection".to_string()
        };
        return Err(ToolError::invalid(format!(
            "{which} does not hold {}",
            comp.plural()
        )));
    }
    Ok(c.clone())
}

/// The letters and digits a new item's name is made of.
const NAME_ALPHABET: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

/// Length of a new item's name: 12 of 62 are 71 random bits.
const NAME_LEN: usize = 12;

/// The name of a new item, without `.ics`: random letters and digits. The
/// name is the item's id, so it says nothing about the item, and it is
/// short because every list result carries it.
pub(super) fn resource_name() -> String {
    (0..NAME_LEN)
        .map(|_| NAME_ALPHABET[rand::random_range(0..NAME_ALPHABET.len())] as char)
        .collect()
}

/// The fields of `update_event` and of `update_task` that say something
/// of the item, in the order a result names them as changed.
const EVENT_FIELDS: [&str; 8] = [
    "summary",
    "start",
    "end",
    "time_zone",
    "location",
    "description",
    "recurrence_rule",
    "alarms",
];
/// Those of `create_task`: a new task's status is not the caller's to
/// give.
const NEW_TASK_FIELDS: [&str; 5] = ["summary", "due", "start", "priority", "description"];
const TASK_FIELDS: [&str; 6] = [
    "summary",
    "due",
    "start",
    "priority",
    "description",
    "status",
];

/// What a write tool says of the item it wrote: its id, the etag the next
/// change needs, and the core fields as they are stored now. The item is
/// read back for it through `item::load`, so the key's level for what is
/// stored is checked before anything about it is returned. Also returns
/// the stored text.
async fn written(
    ctx: &Ctx,
    caller: Caller<'_>,
    id: &str,
) -> Result<(serde_json::Map<String, Value>, String), ToolError> {
    let stored = super::item::load(ctx, caller, id).await?.item;
    let content = super::item::content(&stored.ical, ctx.cfg.default_timezone, 0);
    let mut out = serde_json::Map::new();
    // The warning first: it has to be read before the content.
    out.insert(
        "content_warning".into(),
        super::CALENDAR_CONTENT_WARNING.into(),
    );
    out.insert("id".into(), id.into());
    out.insert("etag".into(), stored.etag.into());
    // The write tools store events and tasks; anything else would have
    // its ids alone.
    if let Some(content) = content {
        out.extend(content.core());
    }
    Ok((out, stored.ical))
}

/// The names among `fields` whose value differs between the item's text
/// `before` and `after`, all of each value compared.
fn changed(before: &str, after: &str, tz: chrono_tz::Tz, fields: &[&str]) -> Vec<String> {
    let of = |text| super::item::content(text, tz, usize::MAX).map(|c| c.fields);
    let (before, after) = (of(before), of(after));
    let value = |side: &Option<serde_json::Map<String, Value>>, name: &str| {
        side.as_ref()
            .and_then(|fields| fields.get(name))
            .filter(|v| !v.is_null())
            .cloned()
    };
    fields
        .iter()
        .filter(|name| value(&before, name) != value(&after, name))
        .map(|name| name.to_string())
        .collect()
}

/// The names among `fields` that have a value in the item's text.
fn set(stored: &str, tz: chrono_tz::Tz, fields: &[&str]) -> Vec<String> {
    let Some(content) = super::item::content(stored, tz, usize::MAX) else {
        return Vec::new();
    };
    fields
        .iter()
        .filter(|name| content.fields.get(**name).is_some_and(|v| !super::unset(v)))
        .map(|name| name.to_string())
        .collect()
}

/// Stores a new item under a name of its own and returns what `written`
/// says of it, and `set`: those of the tool's `fields` the item has now,
/// by name. They are read from what is stored, not from the call, so a
/// field left to its default is named and one that was not stored is
/// not. A create is not retry-safe: a second call makes a second item.
async fn store_new(
    ctx: &Ctx,
    caller: Caller<'_>,
    collection: &RawCollection,
    ics: &str,
    fields: &[&str],
) -> Result<Value, ToolError> {
    let dav = ctx.dav().await?;
    let created = |id: String| async move {
        tracing::info!(item = %id, "created");
        let (mut out, stored) = written(ctx, caller, &id).await?;
        let set = set(&stored, ctx.cfg.default_timezone, fields);
        out.insert("set".into(), set.into());
        Ok(Value::Object(out))
    };
    // Never over an item that is there (`If-None-Match: *`): a name that
    // is taken (one chance in 2^71 per item stored) gets another, once.
    for _ in 0..2 {
        let href = format!("{}{}.ics", collection.href, (ctx.names)());
        let id = ids::encode(dav.home(), &href)?;
        match dav.put(&href, ics, Precondition::IfNoneMatch).await {
            Ok(_) => return created(id).await,
            Err(ToolError::Conflict) => {
                // The name may be taken by this very create: Stalwart
                // stored it, its answer was lost, and the request was sent
                // again. The UID is random and made for this call, so an
                // item that has it is the one just written, and a second
                // name would make a second copy.
                match dav.get(&href).await {
                    Ok(there) if uid(&there.ical).is_some_and(|u| Some(u) == uid(ics)) => {
                        return created(id).await;
                    }
                    Ok(_) | Err(ToolError::NotFound) => continue,
                    Err(other) => return Err(other),
                }
            }
            Err(other) => return Err(other),
        }
    }
    tracing::warn!("two names for a new item were taken");
    Err(ToolError::Upstream)
}

/// The UID of the event or task in `text`.
fn uid(text: &str) -> Option<String> {
    use calcard::icalendar::{ICalendarComponentType as Type, ICalendarProperty as Prop};
    let cal = ical::parse(text)?;
    let item = cal
        .components
        .iter()
        .find(|c| matches!(c.component_type, Type::VEvent | Type::VTodo))?;
    ical::text(item, Prop::Uid).filter(|uid| !uid.is_empty())
}

pub async fn create_event(ctx: &Ctx, caller: Caller<'_>, args: Value) -> Result<Value, ToolError> {
    let a: CreateEventArgs = parse(args)?;
    let collection = target(ctx, caller, a.collection_id.as_deref(), Comp::Event).await?;
    let input = EventInput {
        summary: Some(a.summary),
        start: Some(a.start),
        end: a.end,
        time_zone: a.time_zone,
        location: a.location,
        description: a.description,
        recurrence_rule: a.recurrence_rule,
        alarms: a.alarms,
    };
    let ics = ical_write::new_event(&input, ctx.cfg.default_timezone, chrono::Utc::now())?;
    store_new(ctx, caller, &collection, &ics, &EVENT_FIELDS).await
}

pub async fn create_task(ctx: &Ctx, caller: Caller<'_>, args: Value) -> Result<Value, ToolError> {
    let a: CreateTaskArgs = parse(args)?;
    let collection = target(ctx, caller, a.collection_id.as_deref(), Comp::Task).await?;
    let input = TaskInput {
        summary: Some(a.summary),
        due: a.due,
        start: a.start,
        priority: a.priority,
        description: a.description,
        status: Some(TaskStatus::NeedsAction),
    };
    let ics = ical_write::new_task(&input, ctx.cfg.default_timezone, chrono::Utc::now())?;
    store_new(ctx, caller, &collection, &ics, &NEW_TASK_FIELDS).await
}

/// The stored item `id`, for a change based on `etag` by a tool for items
/// of `kind` (either kind when none).
///
/// The key's level for what is stored comes first, before the etag is
/// compared and before any other refusal: an item of a side the key has
/// no level for is `not_found` (`Stored::check`), whatever its etag, its
/// kind or its attendees.
async fn load_for_change(
    ctx: &Ctx,
    caller: Caller<'_>,
    kind: Option<Comp>,
    id: &str,
    etag: &str,
) -> Result<RawItem, ToolError> {
    if etag.trim().is_empty() {
        return Err(ToolError::invalid(
            "etag is required: pass the etag from your read",
        ));
    }
    let dav = ctx.dav().await?;
    let href = ids::decode(dav.home(), id)?;
    // A collection: changing it would change a whole calendar.
    if href.ends_with('/') {
        return Err(ToolError::InvalidId);
    }
    let current = dav.get(&href).await?;
    let stored = Stored::of(&current.ical);
    stored.check(caller, Level::Write)?;
    if let Some(kind) = kind
        && !stored.holds(kind)
        && stored.holds(kind.other())
    {
        return Err(ToolError::invalid(match kind {
            Comp::Event => "this id is a task; use update_task",
            Comp::Task => "this id is an event; use update_event",
        }));
    }
    // Without an etag from Stalwart the item cannot be changed safely.
    if current.etag.trim().is_empty() {
        tracing::warn!("Stalwart returned no etag for an item");
        return Err(ToolError::Upstream);
    }
    if normalised_etag(&current.etag) != normalised_etag(etag) {
        return Err(ToolError::Conflict);
    }
    Ok(current)
}

/// Loads the item for a change (`load_for_change`), applies `patch` and
/// stores the result on the condition that the item is still the one read.
/// Returns what `written` says of it, and `changed`: the tool's fields
/// whose stored value is another now.
async fn change(
    ctx: &Ctx,
    caller: Caller<'_>,
    kind: Comp,
    id: &str,
    etag: &str,
    patch: impl FnOnce(&str) -> Result<String, ToolError>,
) -> Result<Value, ToolError> {
    let current = load_for_change(ctx, caller, Some(kind), id, etag).await?;
    let new_text = patch(&current.ical)?;
    ctx.dav()
        .await?
        .put(
            &current.href,
            &new_text,
            Precondition::IfMatch(normalised_etag(&current.etag)),
        )
        .await?;
    tracing::info!(item = %id, "updated");
    let (mut out, stored) = written(ctx, caller, id).await?;
    let fields: &[&str] = match kind {
        Comp::Event => &EVENT_FIELDS,
        Comp::Task => &TASK_FIELDS,
    };
    let changed = changed(&current.ical, &stored, ctx.cfg.default_timezone, fields);
    out.insert("changed".into(), changed.into());
    Ok(Value::Object(out))
}

pub async fn update_event(ctx: &Ctx, caller: Caller<'_>, args: Value) -> Result<Value, ToolError> {
    let a: UpdateEventArgs = parse(args)?;
    let default_tz = ctx.cfg.default_timezone;
    let input = EventInput {
        summary: a.summary,
        start: a.start,
        end: a.end,
        time_zone: a.time_zone,
        location: a.location,
        description: a.description,
        recurrence_rule: a.recurrence_rule,
        alarms: a.alarms,
    };
    let whole_series = a.whole_series;
    change(ctx, caller, Comp::Event, &a.id, &a.etag, |text| {
        ical_write::patch_event(text, &input, whole_series, default_tz, chrono::Utc::now())
    })
    .await
}

pub async fn update_task(ctx: &Ctx, caller: Caller<'_>, args: Value) -> Result<Value, ToolError> {
    let a: UpdateTaskArgs = parse(args)?;
    let default_tz = ctx.cfg.default_timezone;
    let input = TaskInput {
        summary: a.summary,
        due: a.due,
        start: a.start,
        priority: a.priority,
        description: a.description,
        status: a.status,
    };
    change(ctx, caller, Comp::Task, &a.id, &a.etag, |text| {
        ical_write::patch_task(text, &input, default_tz, chrono::Utc::now())
    })
    .await
}

pub async fn delete_item(ctx: &Ctx, caller: Caller<'_>, args: Value) -> Result<Value, ToolError> {
    let a: DeleteArgs = parse(args)?;
    let current = load_for_change(ctx, caller, None, &a.id, &a.etag).await?;
    let cal = ical::parse(&current.ical).ok_or(ToolError::Upstream)?;
    if cal.components.iter().any(ical::has_attendees) {
        return Err(ToolError::refused(
            "has_attendees",
            "this item has attendees; delete it in a calendar app so they are told about it",
        ));
    }
    // Of the events and tasks themselves: a time zone stored with an item
    // has rules of its own (its daylight-saving changes), which make no
    // series.
    let recurring = cal.components.iter().any(|c| {
        use calcard::icalendar::{ICalendarComponentType as Type, ICalendarProperty as Prop};
        matches!(c.component_type, Type::VEvent | Type::VTodo)
            && (c.has_property(&Prop::Rrule) || c.has_property(&Prop::Rdate))
    });
    if recurring && !a.whole_series {
        return Err(ToolError::refused(
            "recurring_series",
            "this is a recurring item: deleting it removes every occurrence; set whole_series: true to do that",
        ));
    }
    // A deletion is for good, and the one way to keep an item is to read
    // its text first (get_item with raw). An item too large for that
    // cannot be kept by the caller, so it is not deleted here.
    if current.ical.len() > super::RESULT_BUDGET_BYTES {
        return Err(ToolError::refused(
            "too_large_to_return",
            "this item is too large to read its text with get_item first, so it could not be \
             kept; delete it in a calendar app",
        ));
    }
    ctx.dav()
        .await?
        .delete(&current.href, &normalised_etag(&current.etag))
        .await?;
    tracing::info!(item = %a.id, "deleted");
    // What went, so the caller can say it; nothing else of the item. A
    // summary may be text another person wrote, so the warning comes
    // before it, as in every result that holds such text.
    let mut out = serde_json::Map::new();
    let content = super::item::content(&current.ical, ctx.cfg.default_timezone, 0);
    let said = content.as_ref().map(|content| {
        content.pick(match content.kind {
            Comp::Event => &["summary", "start"],
            Comp::Task => &["summary", "due"],
        })
    });
    if said
        .as_ref()
        .is_some_and(|said| said.contains_key("summary"))
    {
        out.insert(
            "content_warning".into(),
            super::CALENDAR_CONTENT_WARNING.into(),
        );
    }
    out.insert("deleted".into(), a.id.into());
    if let (Some(content), Some(said)) = (content, said) {
        out.insert("kind".into(), content.kind.name().into());
        out.extend(said);
    }
    Ok(Value::Object(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A client may send null for a field it leaves out: it reads as
    /// absent, though the schema no longer says "or null".
    #[test]
    fn a_null_for_an_optional_field_reads_as_absent() {
        let args = serde_json::json!({
            "id": "x", "etag": "\"1\"", "summary": null, "start": null, "alarms": null,
            "location": "Room 2"
        });
        let a: UpdateEventArgs = parse(args).unwrap();
        assert!(a.summary.is_none() && a.start.is_none() && a.alarms.is_none());
        assert_eq!(a.location.as_deref(), Some("Room 2"));
        let args =
            serde_json::json!({"id": "x", "etag": "\"1\"", "status": null, "priority": null});
        let a: UpdateTaskArgs = parse(args).unwrap();
        assert!(a.status.is_none() && a.priority.is_none());
        let args =
            serde_json::json!({"summary": "s", "start": "2027-01-01", "collection_id": null});
        assert!(parse::<CreateEventArgs>(args).is_ok());
    }

    /// Twelve letters and digits, each one of 62: more than 64 random
    /// bits, nothing a URL has to escape, and every one in use.
    #[test]
    fn resource_names_are_short_and_random() {
        assert!(62f64.powi(12).log2() >= 64.0);
        let mut seen = std::collections::HashSet::new();
        let mut letters = std::collections::HashSet::new();
        for _ in 0..2000 {
            let name = resource_name();
            assert_eq!(name.len(), 12, "{name}");
            assert!(name.bytes().all(|b| b.is_ascii_alphanumeric()), "{name}");
            letters.extend(name.bytes());
            assert!(seen.insert(name), "a name came twice");
        }
        assert_eq!(letters.len(), 62, "every letter and digit is used");
    }
}
