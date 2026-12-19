//! Write tools: create, update and delete events and tasks.

use serde_json::Value;
use sha2::Digest;

use super::{Ctx, Hints, ToolSpec, parse, schema};
use crate::caldav::{Comp, Precondition, RawCollection};
use crate::config::Access;
use crate::error::ToolError;
use crate::ical_write::{self, EventInput, TaskInput, TaskStatus};
use crate::{ical, ids};

const CREATE: Hints = Hints {
    read_only: false,
    destructive: false,
    idempotent: false,
};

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
            name: "create_event",
            title: "Create an event",
            description: "Create a calendar event. Times are stored in a named time zone so \
                recurring events keep their local time across daylight-saving changes. New \
                events never have attendees. Returns the event as get_item does, plus \
                collection_name and existing (true when an identical create had already \
                happened, e.g. on a retry).",
            input_schema: schema::<CreateEventArgs>(),
            access: Access::Write,
            hints: CREATE,
        },
        ToolSpec {
            name: "create_task",
            title: "Create a task",
            description: "Create a task (to-do). Use this for reminders to do something; tasks \
                have no alarm. Returns the task as get_item does, plus collection_name and \
                existing (true when an identical create had already happened).",
            input_schema: schema::<CreateTaskArgs>(),
            access: Access::Write,
            hints: CREATE,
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
            Some(
                all.iter()
                    .find(|c| c.href == href)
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
        return Err(ToolError::InvalidArgument(format!(
            "collection {:?} does not hold {}",
            c.name.as_deref().unwrap_or("unnamed"),
            comp_name(comp)
        )));
    }
    Ok((id_of(c), c.clone()))
}

/// The resource name of a new item: stable for retries of the same request.
fn resource_name(key: &str) -> String {
    let digest = sha2::Sha256::digest(key.as_bytes());
    let hex: String = digest[..16].iter().map(|b| format!("{b:02x}")).collect();
    format!("{hex}.ics")
}

async fn store_new(
    ctx: &Ctx,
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
    let mut out = super::item::item_json(ctx, &id, false, tz).await?;
    out["collection_name"] = serde_json::json!(collection.name);
    out["existing"] = serde_json::json!(existing);
    Ok(out)
}

pub async fn create_event(ctx: &Ctx, args: Value) -> Result<Value, ToolError> {
    let a: CreateEventArgs = parse(args)?;
    let (_, collection) = target(ctx, a.collection_id.as_deref(), Comp::Event).await?;
    let tz = ical::parse_tz(a.time_zone.as_deref(), ctx.cfg.default_timezone)?;
    let key = a.idempotency_key.clone().unwrap_or_else(|| {
        format!(
            "event\n{}\n{}\n{}\n{:?}\n{:?}",
            collection.href, a.summary, a.start, a.end, a.duration_minutes
        )
    });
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
    store_new(ctx, &collection, &resource_name(&key), &ics, tz).await
}

pub async fn create_task(ctx: &Ctx, args: Value) -> Result<Value, ToolError> {
    let a: CreateTaskArgs = parse(args)?;
    let (_, collection) = target(ctx, a.collection_id.as_deref(), Comp::Task).await?;
    let tz = ical::parse_tz(a.time_zone.as_deref(), ctx.cfg.default_timezone)?;
    let key = a.idempotency_key.clone().unwrap_or_else(|| {
        format!(
            "task\n{}\n{}\n{:?}\n{:?}",
            collection.href, a.summary, a.due, a.start
        )
    });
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
    store_new(ctx, &collection, &resource_name(&key), &ics, tz).await
}
