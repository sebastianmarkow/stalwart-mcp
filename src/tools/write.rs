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
    /// "" removes it.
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
    /// Due date (YYYY-MM-DD) or date-time; "" removes it.
    due: Option<String>,
    /// Start date or date-time; "" removes it.
    start: Option<String>,
    /// 1 (highest) to 9 (lowest); 0 removes it.
    priority: Option<u8>,
    /// "" removes it.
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
    /// iCalendar RRULE, e.g. FREQ=WEEKLY;BYDAY=MO,WE.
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
    /// Due date (YYYY-MM-DD) or date-time.
    due: Option<String>,
    /// Start date or date-time.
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
            "Delete an event or a task for good: there is no undo and Stalwart keeps no \
                copy. If the item may be needed again, read it first with get_item and raw: \
                true. Needs the etag from your read; a conflict means the item changed since. \
                An item with attendees is refused, and a recurring one needs whole_series: \
                true, which removes every occurrence.",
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
                event has no attendees. Every call creates one: after an error, look with \
                list_events before calling again.",
            Scope::Calendar(Level::Write),
            CREATE,
        )
        .budget(super::Budget::Write),
        ToolSpec::new::<CreateTaskArgs>(
            "create_task",
            "Create a task",
            "Create a task (to-do). Use it for reminders to do something; a task has \
                no alarm. Every call creates one: after an error, look with list_tasks before \
                calling again.",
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
                Some(d) => Some(
                    all.iter()
                        .find(|c| c.name.as_deref() == Some(d) || id_of(c) == d)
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

/// The resource name of a new item: 128 random bits. The name is the
/// item's id, so it says nothing about the item.
fn resource_name() -> String {
    format!("{}.ics", crate::keys::hex(&rand::random::<[u8; 16]>()))
}

/// Stores a new item under a name of its own and returns it as get_item
/// does. A create is not retry-safe: a second call makes a second item.
async fn store_new(
    ctx: &Ctx,
    caller: Caller<'_>,
    collection: &RawCollection,
    ics: &str,
) -> Result<Value, ToolError> {
    let dav = ctx.dav().await?;
    let href = format!("{}{}", collection.href, resource_name());
    let id = ids::encode(dav.home(), &href)?;
    // Never over an item that is there: a name taken (one chance in 2^128)
    // is an error, not an overwrite.
    dav.put(&href, ics, Precondition::IfNoneMatch)
        .await
        .map_err(|e| match e {
            ToolError::Conflict => ToolError::Upstream,
            other => other,
        })?;
    tracing::info!(item = %id, "created");
    let mut out = super::item::item_json(ctx, caller, &id, false).await?;
    out["collection_name"] = serde_json::json!(collection.name);
    Ok(out)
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
    store_new(ctx, caller, &collection, &ics).await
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
    store_new(ctx, caller, &collection, &ics).await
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
    super::item::item_json(ctx, caller, id, false).await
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
    // What went, so the caller can say it; nothing else of the item.
    let mut out = serde_json::Map::new();
    out.insert("deleted".into(), a.id.into());
    if let Some(content) = super::item::content(&current.ical, ctx.cfg.default_timezone, 0) {
        out.insert("kind".into(), content.kind.name().into());
        out.extend(content.pick(match content.kind {
            Comp::Event => &["summary", "start"],
            Comp::Task => &["summary", "due"],
        }));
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

    #[test]
    fn resource_names_are_random() {
        let name = resource_name();
        assert_ne!(name, resource_name());
        let hex = name.strip_suffix(".ics").expect("an .ics name");
        assert_eq!(hex.len(), 32, "128 bits");
        assert!(hex.bytes().all(|b| b.is_ascii_hexdigit()));
    }
}
