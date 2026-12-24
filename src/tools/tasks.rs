use calcard::icalendar::{ICalendarComponentType, ICalendarProperty};
use serde_json::{Value, json};

use super::collections::{limit, mentions, selected_collections};
use super::{Ctx, ToolSpec, parse};
use crate::caldav::{self, Comp};
use crate::error::ToolError;
use crate::{ical, ids};

#[derive(serde::Deserialize, schemars::JsonSchema, Clone, Copy, PartialEq, Default)]
#[serde(rename_all = "lowercase")]
enum StatusFilter {
    /// Not completed or cancelled (no status, needs-action, in-process).
    #[default]
    Open,
    /// Completed tasks.
    Completed,
    /// Every task, including cancelled ones.
    All,
}

#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Args {
    /// Which tasks: "open" (default), "completed" or "all".
    #[serde(default)]
    status: StatusFilter,
    /// Only tasks due at or after this point (inclusive), same forms as
    /// due_before. A task due on a date counts until that day ends.
    due_after: Option<String>,
    /// Only tasks due before this point (exclusive): YYYY-MM-DD or a
    /// date-time in the server's time zone, or RFC 3339. A task due on a
    /// date counts from the start of that day. Tasks without a due date
    /// are left out.
    due_before: Option<String>,
    /// Only these collections (ids from list_collections). Default: all that
    /// hold tasks.
    collection_ids: Option<Vec<String>>,
    /// Case-insensitive text to find in the summary or description.
    text: Option<String>,
    /// Maximum number of tasks: 1 to 500 (default 100).
    limit: Option<u32>,
    /// Number of tasks to skip, for the next page (see total).
    offset: Option<u32>,
}

pub fn spec() -> ToolSpec {
    ToolSpec::new::<Args>(
        "list_tasks",
        "List tasks",
        "List tasks (to-dos), sorted by due date, undated ones last. Descriptions are \
            shortened; get_item returns one task in full. When truncated is true, ask for \
            the next page with offset. If offset has reached total, Stalwart itself cut the \
            list: narrow it with status or collection_ids.",
        super::Scope::Tasks(crate::config::Level::Read),
        super::Hints::READ_CONTENT,
    )
}

pub async fn call(ctx: &Ctx, caller: super::Caller<'_>, args: Value) -> Result<Value, ToolError> {
    let args: Args = parse(args)?;
    let tz = ctx.cfg.default_timezone;
    let bound = |arg: &Option<String>| {
        arg.as_deref()
            .map(|d| crate::time::parse_bound(d, tz))
            .transpose()
    };
    let (due_after, due_before) = (bound(&args.due_after)?, bound(&args.due_before)?);
    if let (Some(after), Some(before)) = (due_after, due_before)
        && before <= after
    {
        return Err(ToolError::invalid(
            "due_before must be later than due_after",
        ));
    }
    let limit = limit(args.limit)?;
    let needle = args.text.as_deref().map(str::to_lowercase);
    let collections = selected_collections(ctx, caller, args.collection_ids, Comp::Task).await?;
    let dav = ctx.dav().await?;

    let mut found: Vec<(Option<chrono::DateTime<chrono::Utc>>, String, Value)> = Vec::new();
    let mut cut_by_server = false;
    let filters = match args.status {
        StatusFilter::Open => caldav::OPEN_TASKS,
        StatusFilter::Completed => caldav::COMPLETED_TASKS,
        StatusFilter::All => caldav::ALL_TASKS,
    };
    for (collection_id, c) in &collections {
        let result = dav.query_tasks(&c.href, filters).await?;
        cut_by_server |= result.truncated;
        for item in result.items {
            let Ok(id) = ids::encode(dav.home(), &item.href) else {
                continue;
            };
            let Some(cal) = ical::parse(&item.ical) else {
                tracing::warn!(href = %item.href, "unparseable calendar object skipped");
                continue;
            };
            // A recurring task is listed once, by its master component.
            let Some(comp) = cal.components.iter().find(|c| {
                c.component_type == ICalendarComponentType::VTodo && !c.is_recurrence_override()
            }) else {
                continue;
            };
            let status = ical::status(comp);
            let keep = match args.status {
                StatusFilter::Open => matches!(status, None | Some("needs-action" | "in-process")),
                StatusFilter::Completed => status == Some("completed"),
                StatusFilter::All => true,
            };
            if !keep {
                continue;
            }
            let due = ical::prop_time(&cal, comp, ICalendarProperty::Due, tz);
            let due_utc = due.as_ref().map(|(t, _)| t.with_timezone(&chrono::Utc));
            // A task due on a date is due all that day: until the next
            // day begins in the server's zone.
            let day_ends = due
                .as_ref()
                .filter(|(_, anchor)| *anchor == ical::Anchor::AllDay)
                .and_then(|(start, _)| {
                    use chrono::TimeZone;
                    let next = start.date_naive().succ_opt()?.and_hms_opt(0, 0, 0)?;
                    let next = start.timezone().from_local_datetime(&next).earliest()?;
                    Some(next.with_timezone(&chrono::Utc))
                });
            // From `due_after` on (inclusive) and up to `due_before`
            // (exclusive); a task without a due date is in no range. For
            // `due_after` a date counts until its day ends; for
            // `due_before` from where the day begins, as it always did.
            let in_range = |d: chrono::DateTime<chrono::Utc>| {
                due_after.is_none_or(|after| match day_ends {
                    Some(end) => end > after,
                    None => d >= after,
                }) && due_before.is_none_or(|before| d < before)
            };
            if (due_after.is_some() || due_before.is_some()) && !due_utc.is_some_and(in_range) {
                continue;
            }
            let fmt =
                |p| ical::prop_time(&cal, comp, p, tz).map(|(t, a)| ical::format_time(&t, &a));
            let summary = ical::text(comp, ICalendarProperty::Summary);
            let description = ical::text(comp, ICalendarProperty::Description);
            if !mentions(needle.as_deref(), [&summary, &description]) {
                continue;
            }
            let value = json!({
                "id": id,
                "collection_id": collection_id,
                "etag": item.etag,
                "summary": summary,
                "status": status,
                "due": fmt(ICalendarProperty::Due),
                "start": fmt(ICalendarProperty::Dtstart),
                "all_day": ical::task_is_all_day(comp).then_some(true),
                "completed": fmt(ICalendarProperty::Completed),
                "priority": ical::integer(comp, ICalendarProperty::Priority).filter(|p| *p != 0),
                "description": description
                    .map(|d| crate::text::cut(&d, ical::LIST_DESCRIPTION_CHARS)),
            });
            found.push((due_utc, summary.unwrap_or_default(), value));
        }
    }
    found.sort_by(|a, b| match (a.0, b.0) {
        (Some(x), Some(y)) => x.cmp(&y).then_with(|| a.1.cmp(&b.1)),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => a.1.cmp(&b.1),
    });
    let total = found.len();
    let offset = args.offset.unwrap_or(0) as usize;
    let page: Vec<Value> = found.into_iter().skip(offset).map(|(_, _, v)| v).collect();
    let (tasks, truncated) = super::fit(page, limit);
    // The warning first: it has to be read before the content. Truncated
    // also when Stalwart returned only part of the tasks (its maxResults
    // limit).
    // `time_zone` is the server's: the one dates are read in.
    Ok(json!({
        "content_warning": super::CALENDAR_CONTENT_WARNING,
        "time_zone": tz.name(),
        "tasks": tasks,
        "total": total,
        "offset": offset,
        "truncated": truncated || cut_by_server,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_is_one_of_three_and_open_by_default() {
        let status = |args: Value| parse::<Args>(args).map(|a| a.status);
        assert!(matches!(status(json!({})), Ok(StatusFilter::Open)));
        assert!(matches!(
            status(json!({"status": "completed"})),
            Ok(StatusFilter::Completed)
        ));
        assert!(matches!(
            status(json!({"status": "all"})),
            Ok(StatusFilter::All)
        ));
        assert!(matches!(
            status(json!({"status": "done"})),
            Err(ToolError::InvalidArgument(_))
        ));
    }
}
