//! Write tools: create, update and delete events and tasks.

use serde_json::Value;
use sha2::Digest;

use super::{Caller, Ctx, Hints, Scope, Stored, ToolSpec, parse, schema};
use crate::caldav::{Comp, Precondition, RawCollection};
use crate::config::Level;
use crate::error::ToolError;
use crate::ical_write::{self, EventField, EventInput, TaskField, TaskInput, TaskStatus};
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
    /// New start; keeps the event's length unless end or duration_minutes
    /// is given.
    start: Option<String>,
    end: Option<String>,
    duration_minutes: Option<u32>,
    /// IANA zone for the new start/end. Default: the event's own zone.
    time_zone: Option<String>,
    location: Option<String>,
    description: Option<String>,
    recurrence_rule: Option<String>,
    /// Replaces all alarms: minutes before the start.
    alarms: Option<Vec<u32>>,
    /// Fields to remove. Omitted or null fields are never changed.
    #[serde(default)]
    clear: Vec<EventField>,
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
    due: Option<String>,
    start: Option<String>,
    /// IANA zone for the new due/start. Default: the task's own zone.
    time_zone: Option<String>,
    /// 1 (highest) to 9 (lowest).
    priority: Option<u8>,
    description: Option<String>,
    /// needs-action, in-process, completed or cancelled. Completing sets the
    /// completion time and 100 percent.
    status: Option<TaskStatus>,
    percent_complete: Option<u8>,
    /// Fields to remove. Omitted or null fields are never changed.
    #[serde(default)]
    clear: Vec<TaskField>,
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
    /// Length in minutes, instead of end.
    duration_minutes: Option<u32>,
    /// IANA zone the event is stored in. Default: the server's default zone.
    time_zone: Option<String>,
    location: Option<String>,
    description: Option<String>,
    /// iCalendar RRULE, e.g. FREQ=WEEKLY;BYDAY=MO,WE.
    recurrence_rule: Option<String>,
    /// Reminders as minutes before the start, e.g. [15].
    alarms: Option<Vec<u32>>,
    /// Any string unique to this request; repeating a create with the same
    /// key returns the item created the first time.
    idempotency_key: Option<String>,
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
    /// IANA zone for due/start without an offset. Default: the server's
    /// default zone.
    time_zone: Option<String>,
    /// 1 (highest) to 9 (lowest).
    priority: Option<u8>,
    description: Option<String>,
    /// Same as for create_event.
    idempotency_key: Option<String>,
}

pub fn specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "delete_item",
            title: "Delete an event or task",
            description: "Delete an event (a recurring one with all its occurrences) or a task. \
                This is permanent: Stalwart keeps no copy, so the result returns the deleted \
                iCalendar text as the only way to restore it. Pass the etag from your read; a \
                conflict means it changed since. Refused for items with attendees \
                (has_attendees), for recurring items without whole_series: true \
                (recurring_series), and for items too large to return \
                (too_large_to_return). Counts toward the key's deletions per day.",
            input_schema: schema::<DeleteArgs>(),
            scope: Scope::Either(Level::Write),
            mail: crate::config::MailAccess::None,
            send_key: false,
            hints: CHANGE,
            budget: Some(super::Budget::Delete),
        },
        ToolSpec {
            name: "update_event",
            title: "Change an event",
            description: "Change fields of an event; omitted or null fields stay as they are, and \
                clear lists fields to remove. Pass the etag from the read your change is based \
                on; if the event changed since, the result is a conflict and you should read it \
                again. Refused (with a reason) for events with attendees (has_attendees), for \
                time or rule changes to a series that has moved or removed occurrences \
                (series_has_exceptions; get_item shows them as overrides and exdates), for time \
                changes to a recurring event without whole_series: true (recurring_series), \
                and for alarm changes when an existing alarm is not a simple reminder. \
                Everything else stored in the event is kept as it is. Counts toward the key's \
                writes per day.",
            input_schema: schema::<UpdateEventArgs>(),
            scope: Scope::Calendar(Level::Write),
            mail: crate::config::MailAccess::None,
            send_key: false,
            hints: CHANGE,
            budget: Some(super::Budget::Write),
        },
        ToolSpec {
            name: "update_task",
            title: "Change a task",
            description: "Change fields of a task, e.g. status completed to tick it off. Omitted \
                or null fields stay as they are; clear lists fields to remove. Pass the etag from \
                your read; a conflict means it changed since. Refused for tasks with attendees \
                and for completing a recurring task (recurring_task). Counts toward the key's \
                writes per day.",
            input_schema: schema::<UpdateTaskArgs>(),
            scope: Scope::Tasks(Level::Write),
            mail: crate::config::MailAccess::None,
            send_key: false,
            hints: CHANGE,
            budget: Some(super::Budget::Write),
        },
        ToolSpec {
            name: "create_event",
            title: "Create an event",
            description: "Create a calendar event. Times are stored in a named time zone so \
                recurring events keep their local time across daylight-saving changes. New \
                events never have attendees. Returns the event as get_item does, plus \
                collection_name and existing (true when an identical create had already \
                happened, e.g. on a retry). Counts toward the key's writes per day.",
            input_schema: schema::<CreateEventArgs>(),
            scope: Scope::Calendar(Level::Write),
            mail: crate::config::MailAccess::None,
            send_key: false,
            hints: CREATE,
            budget: Some(super::Budget::Write),
        },
        ToolSpec {
            name: "create_task",
            title: "Create a task",
            description: "Create a task (to-do). Use this for reminders to do something; tasks \
                have no alarm. Returns the task as get_item does, plus collection_name and \
                existing (true when an identical create had already happened). Counts toward \
                the key's writes per day.",
            input_schema: schema::<CreateTaskArgs>(),
            scope: Scope::Tasks(Level::Write),
            mail: crate::config::MailAccess::None,
            send_key: false,
            hints: CREATE,
            budget: Some(super::Budget::Write),
        },
    ]
}

fn comp_name(comp: Comp) -> &'static str {
    match comp {
        Comp::Event => "events",
        Comp::Task => "tasks",
    }
}

/// Where a new item goes: the given collection, the configured default, or
/// the only candidate.
async fn target(
    ctx: &Ctx,
    caller: Caller<'_>,
    collection_id: Option<&str>,
    comp: Comp,
) -> Result<(String, RawCollection), ToolError> {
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
                            ToolError::InvalidArgument(format!(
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
                            return Err(ToolError::InvalidArgument(format!(
                                "several collections hold {}: {}; pass collection_id",
                                comp_name(comp),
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
        return Err(ToolError::InvalidArgument(format!(
            "{which} does not hold {}",
            comp_name(comp)
        )));
    }
    Ok((id_of(c), c.clone()))
}

/// The secret the names of created items are keyed with, from the
/// Stalwart app password: stable across restarts, new when the password is
/// rotated. Never logged.
pub(crate) fn item_name_key(app_password: &str) -> [u8; 32] {
    sha2::Sha256::digest(format!("stalwart-mcp item resource name v1\n{app_password}").as_bytes())
        .into()
}

/// The resource name of a new item: stable for retries of the same
/// request, and keyed with a secret of the server. The name is the item's
/// id, and an id answers differently when it exists (`get_item` by a key
/// without the level for it: the missing level, otherwise `not_found`), so
/// a name anyone could work out from a request would let such a key
/// confirm a guessed event or task.
fn resource_name(secret: &[u8; 32], request: &str) -> String {
    let mac = crate::keys::hmac_sha256(secret, request.as_bytes());
    let hex: String = mac[..16].iter().map(|b| format!("{b:02x}")).collect();
    format!("{hex}.ics")
}

async fn store_new(
    ctx: &Ctx,
    caller: Caller<'_>,
    collection: &RawCollection,
    name: &str,
    ics: &str,
    tz: chrono_tz::Tz,
) -> Result<Value, ToolError> {
    let dav = ctx.dav().await?;
    let href = format!("{}{name}", collection.href);
    let id = ids::encode(dav.home(), &href)?;
    let existing = match dav.put(&href, ics, Precondition::IfNoneMatch).await {
        Ok(_) => false,
        Err(ToolError::Conflict) => true,
        Err(e) => return Err(e),
    };
    tracing::info!(item = %id, existing, "created");
    let mut out = super::item::item_json(ctx, caller, &id, false, tz).await?;
    out["collection_name"] = serde_json::json!(collection.name);
    out["existing"] = serde_json::json!(existing);
    Ok(out)
}

/// What identifies a create for retries: the explicit key, or the whole
/// request (keys sorted, nulls dropped), scoped by kind and collection.
fn create_key(kind: &str, collection_href: &str, explicit: Option<&str>, args: &Value) -> String {
    if let Some(key) = explicit {
        return format!("{kind}\n{collection_href}\nkey\n{key}");
    }
    let canonical: std::collections::BTreeMap<&String, &Value> = match args {
        Value::Object(map) => map
            .iter()
            .filter(|(k, v)| !v.is_null() && k.as_str() != "collection_id")
            .collect(),
        _ => Default::default(),
    };
    format!(
        "{kind}\n{collection_href}\nrequest\n{}",
        serde_json::to_string(&canonical).unwrap_or_default()
    )
}

pub async fn create_event(ctx: &Ctx, caller: Caller<'_>, args: Value) -> Result<Value, ToolError> {
    let raw = args.clone();
    let a: CreateEventArgs = parse(args)?;
    let (_, collection) = target(ctx, caller, a.collection_id.as_deref(), Comp::Event).await?;
    let tz = crate::time::parse_tz(a.time_zone.as_deref(), ctx.cfg.default_timezone)?;
    let key = create_key(
        "event",
        &collection.href,
        a.idempotency_key.as_deref(),
        &raw,
    );
    let input = EventInput {
        summary: Some(a.summary),
        start: Some(a.start),
        end: a.end,
        duration_minutes: a.duration_minutes,
        time_zone: a.time_zone,
        location: a.location,
        description: a.description,
        recurrence_rule: a.recurrence_rule,
        alarms: a.alarms,
        clear: Vec::new(),
    };
    let (_, ics) = ical_write::new_event(&input, ctx.cfg.default_timezone, chrono::Utc::now())?;
    let name = resource_name(&ctx.item_name_key, &key);
    store_new(ctx, caller, &collection, &name, &ics, tz).await
}

pub async fn create_task(ctx: &Ctx, caller: Caller<'_>, args: Value) -> Result<Value, ToolError> {
    let raw = args.clone();
    let a: CreateTaskArgs = parse(args)?;
    let (_, collection) = target(ctx, caller, a.collection_id.as_deref(), Comp::Task).await?;
    let tz = crate::time::parse_tz(a.time_zone.as_deref(), ctx.cfg.default_timezone)?;
    let key = create_key("task", &collection.href, a.idempotency_key.as_deref(), &raw);
    let input = TaskInput {
        summary: Some(a.summary),
        due: a.due,
        start: a.start,
        time_zone: a.time_zone,
        priority: a.priority,
        description: a.description,
        status: Some(TaskStatus::NeedsAction),
        percent_complete: None,
        clear: Vec::new(),
    };
    let (_, ics) = ical_write::new_task(&input, ctx.cfg.default_timezone, chrono::Utc::now())?;
    let name = resource_name(&ctx.item_name_key, &key);
    store_new(ctx, caller, &collection, &name, &ics, tz).await
}

/// Reads the item, checks that it is of the tool's kind and that the
/// caller's key may change it, checks the caller's etag, applies `patch`
/// and stores the result conditionally.
async fn change(
    ctx: &Ctx,
    caller: Caller<'_>,
    kind: Comp,
    id: &str,
    etag: &str,
    tz: chrono_tz::Tz,
    patch: impl FnOnce(&str) -> Result<String, ToolError>,
) -> Result<Value, ToolError> {
    let dav = ctx.dav().await?;
    let href = ids::decode(dav.home(), id)?;
    if href.ends_with('/') {
        return Err(ToolError::InvalidId);
    }
    if etag.trim().is_empty() {
        return Err(ToolError::InvalidArgument(
            "etag is required: pass the etag from your read".into(),
        ));
    }
    let current = dav.get(&href).await?;
    // Before the etag is compared and before any other refusal: a key
    // without the level for the item is told the level it lacks, which
    // says that the id exists and of which kind it is, and nothing else,
    // not even whether its etag was right.
    let stored = Stored::of(&current.ical);
    let other = match kind {
        Comp::Event => Comp::Task,
        Comp::Task => Comp::Event,
    };
    if !stored.holds(kind) && stored.holds(other) {
        return Err(ToolError::InvalidArgument(
            match kind {
                Comp::Event => "this id is a task; use update_task",
                Comp::Task => "this id is an event; use update_event",
            }
            .into(),
        ));
    }
    stored.check(caller, Level::Write)?;
    if current.etag.trim().is_empty() {
        return Err(ToolError::refused(
            "no_etag",
            "Stalwart returned no etag for this item, so it cannot be changed safely",
        ));
    }
    let wanted = normalised_etag(etag);
    if normalised_etag(&current.etag) != wanted {
        return Err(ToolError::Conflict);
    }
    let new_text = patch(&current.ical)?;
    dav.put(
        &href,
        &new_text,
        Precondition::IfMatch(normalised_etag(&current.etag)),
    )
    .await?;
    tracing::info!(item = %id, "updated");
    super::item::item_json(ctx, caller, id, false, tz).await
}

pub async fn update_event(ctx: &Ctx, caller: Caller<'_>, args: Value) -> Result<Value, ToolError> {
    let a: UpdateEventArgs = parse(args)?;
    let default_tz = ctx.cfg.default_timezone;
    let tz = crate::time::parse_tz(a.time_zone.as_deref(), default_tz)?;
    let input = EventInput {
        summary: a.summary,
        start: a.start,
        end: a.end,
        duration_minutes: a.duration_minutes,
        time_zone: a.time_zone,
        location: a.location,
        description: a.description,
        recurrence_rule: a.recurrence_rule,
        alarms: a.alarms,
        clear: a.clear,
    };
    let whole_series = a.whole_series;
    change(ctx, caller, Comp::Event, &a.id, &a.etag, tz, |text| {
        ical_write::patch_event(text, &input, whole_series, default_tz, chrono::Utc::now())
    })
    .await
}

pub async fn update_task(ctx: &Ctx, caller: Caller<'_>, args: Value) -> Result<Value, ToolError> {
    let a: UpdateTaskArgs = parse(args)?;
    let default_tz = ctx.cfg.default_timezone;
    let tz = crate::time::parse_tz(a.time_zone.as_deref(), default_tz)?;
    let input = TaskInput {
        summary: a.summary,
        due: a.due,
        start: a.start,
        time_zone: a.time_zone,
        priority: a.priority,
        description: a.description,
        status: a.status,
        percent_complete: a.percent_complete,
        clear: a.clear,
    };
    change(ctx, caller, Comp::Task, &a.id, &a.etag, tz, |text| {
        ical_write::patch_task(text, &input, default_tz, chrono::Utc::now())
    })
    .await
}

pub async fn delete_item(ctx: &Ctx, caller: Caller<'_>, args: Value) -> Result<Value, ToolError> {
    let a: DeleteArgs = parse(args)?;
    if a.etag.trim().is_empty() {
        return Err(ToolError::InvalidArgument(
            "etag is required: pass the etag from your read".into(),
        ));
    }
    let dav = ctx.dav().await?;
    let href = ids::decode(dav.home(), &a.id)?;
    if href.ends_with('/') {
        return Err(ToolError::InvalidId);
    }
    let current = dav.get(&href).await?;
    // Before the etag is compared and before any other refusal: a key
    // without the level for the item is told the level it lacks, which
    // says that the id exists and of which kind it is, and nothing else
    // (not whether its etag was right, nor that the item has attendees
    // or recurs).
    Stored::of(&current.ical).check(caller, Level::Write)?;
    if current.etag.trim().is_empty() {
        return Err(ToolError::refused(
            "no_etag",
            "Stalwart returned no etag for this item, so it cannot be changed safely",
        ));
    }
    if normalised_etag(&current.etag) != normalised_etag(&a.etag) {
        return Err(ToolError::Conflict);
    }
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
    // The deleted text is the only undo; refuse before deleting if it could
    // not be returned.
    if current.ical.len() > super::RESULT_BUDGET_CHARS {
        return Err(ToolError::refused(
            "too_large_to_return",
            "this item is too large to return its text as an undo; delete it in a calendar app",
        ));
    }
    dav.delete(&href, &normalised_etag(&current.etag)).await?;
    tracing::info!(item = %a.id, "deleted");
    let (ical_text, warning) = super::item::raw_field(current.ical);
    let mut out = serde_json::json!({"deleted": a.id, "ical": ical_text});
    if let Some(w) = warning {
        out["warnings"] = serde_json::json!([w]);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn item_name_key_is_derived_from_the_password_and_differs_from_it() {
        let key = item_name_key("s3cret-value");
        assert_eq!(key, item_name_key("s3cret-value"), "stable across restarts");
        assert_ne!(key, item_name_key("another-value"), "changes on rotation");
        assert_ne!(key[..], sha2::Sha256::digest(b"s3cret-value")[..]);
    }

    /// The name is the same for the same request and cannot be worked out
    /// without the secret.
    #[test]
    fn resource_names_are_keyed() {
        let secret = item_name_key("s3cret-value");
        let request = create_key(
            "event",
            "/dav/cal/alice%40example.com/default/",
            None,
            &serde_json::json!({"summary": "Dentist", "start": "2027-05-05T09:00"}),
        );
        let name = resource_name(&secret, &request);
        assert_eq!(name, resource_name(&secret, &request), "a retry finds it");
        assert_ne!(
            name,
            resource_name(&item_name_key("another-value"), &request)
        );
        let unkeyed: String = sha2::Sha256::digest(request.as_bytes())[..16]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_ne!(name, format!("{unkeyed}.ics"));
        assert_eq!(name.len(), 32 + ".ics".len());
        assert!(
            name.trim_end_matches(".ics")
                .bytes()
                .all(|b| b.is_ascii_hexdigit())
        );
    }
}
