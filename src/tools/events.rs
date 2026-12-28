use serde_json::{Value, json};

use super::collections::{limit, mentions, selected_collections};
use super::{Ctx, ToolSpec, parse};
use crate::caldav::Comp;
use crate::error::ToolError;
use crate::{ical, ids};

/// Longest range one `list_events` call may ask for.
const MAX_RANGE_DAYS: i64 = 2 * 366;

#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Args {
    /// Start of the range (inclusive): YYYY-MM-DD or YYYY-MM-DDTHH:MM[:SS]
    /// in the server's time zone, or RFC 3339 with an offset.
    from: String,
    /// End of the range (exclusive), same forms as from.
    to: String,
    /// Only these collections (ids from list_collections). Default: all that
    /// hold events.
    collection_ids: Option<Vec<String>>,
    /// Case-insensitive text to find in summary or location.
    text: Option<String>,
    /// Maximum number of events: 1 to 500 (default 100).
    limit: Option<u32>,
}

pub fn spec() -> ToolSpec {
    ToolSpec::new::<Args>(
        "list_events",
        "List events",
        "List calendar events that overlap a time range, sorted by start, one row per \
            occurrence. The occurrences of a series share one id; listed several times, it \
            has its etag, location and recurrence once, in items[id]. A row is in the \
            result's time_zone unless it names its own. All-day end dates \
            are exclusive: an event on 1 March ends on 2 March. get_item returns one event \
            in full. When truncated is true, events are missing: narrow the range.",
        super::Scope::Calendar(crate::config::Level::Read),
        super::Hints::READ_CONTENT,
    )
}

pub async fn call(ctx: &Ctx, caller: super::Caller<'_>, args: Value) -> Result<Value, ToolError> {
    let args: Args = parse(args)?;
    let tz = ctx.cfg.default_timezone;
    let (from, to) = range(&args.from, &args.to, tz)?;
    let window = Window {
        from,
        to,
        tz,
        needle: args.text.as_deref().map(str::to_lowercase),
    };
    let limit = limit(args.limit)?;
    let collections = selected_collections(ctx, caller, args.collection_ids, Comp::Event).await?;
    let dav = ctx.dav().await?;

    // Floating and all-day times are only placed once read in `tz`; widen
    // the server-side filter so none are missed, then filter exactly.
    let margin = chrono::TimeDelta::days(2);
    let mut found = Found::default();
    // Stalwart returned only part of the matches (its maxResults limit),
    // or a series has too many occurrences before the range to expand.
    let mut incomplete = false;
    for (collection_id, c) in collections {
        let ranged = dav
            .query(&c.href, Comp::Event, (from - margin, to + margin))
            .await?;
        let recurring = dav.query_recurring(&c.href, Comp::Event).await?;
        incomplete |= ranged.truncated || recurring.truncated;
        let mut items = ranged.items;
        for item in recurring.items {
            if !items.iter().any(|i| i.href == item.href) {
                items.push(item);
            }
        }
        let home = dav.home().to_string();
        let window = window.clone();
        // Expansion is CPU work; keep it off the async workers.
        let (part, cut) = tokio::task::spawn_blocking(move || {
            occurrences_json(
                items,
                &home,
                &collection_id,
                &window,
                ical::MAX_OCCURRENCES,
                limit + 1,
            )
        })
        .await
        .map_err(|_| ToolError::Upstream)?;
        found.merge(part);
        incomplete |= !cut.is_empty();
    }
    found.sort();
    let total = found.total;
    let (mut events, mut items, truncated) = fit_rows(found, limit);
    inline_single_rows(&mut events, &mut items);
    // The warning first: it has to be read before the content. `total`
    // counts the occurrences in the range, before the limit and the size
    // of a result cut them; where `incomplete`, there are more still.
    // `time_zone` is the server's: the zone of every row that names none.
    Ok(json!({
        "content_warning": super::CALENDAR_CONTENT_WARNING,
        "time_zone": tz.name(),
        "events": events,
        "items": items,
        "total": total,
        "truncated": truncated || incomplete,
    }))
}

/// The range a call asks for, its bounds read in `tz`: not empty, and at
/// most `MAX_RANGE_DAYS` long.
fn range(
    from: &str,
    to: &str,
    tz: chrono_tz::Tz,
) -> Result<(chrono::DateTime<chrono::Utc>, chrono::DateTime<chrono::Utc>), ToolError> {
    let from = crate::time::parse_bound(from, tz)?;
    let to = crate::time::parse_bound(to, tz)?;
    if to <= from {
        return Err(ToolError::invalid("to must be after from"));
    }
    if to - from > chrono::TimeDelta::days(MAX_RANGE_DAYS) {
        return Err(ToolError::invalid(
            "the range may span at most two years; narrow from and to",
        ));
    }
    Ok((from, to))
}

/// One occurrence as a row of the list, with what it is sorted by (its
/// start, then its summary) and the id of the item it is one of.
struct Row {
    start: chrono::DateTime<chrono::Utc>,
    summary: String,
    id: String,
    value: Value,
}

/// What a list is made of: the occurrences in time order, and once per
/// item what all its occurrences share.
#[derive(Default)]
struct Found {
    rows: Vec<Row>,
    /// By item id: its etag, collection, location and so on.
    items: std::collections::HashMap<String, Value>,
    /// Occurrences in the range, also those no longer among `rows`.
    total: usize,
}

impl Found {
    fn sort(&mut self) {
        self.rows.sort_by(|a, b| {
            a.start
                .cmp(&b.start)
                .then_with(|| a.summary.cmp(&b.summary))
        });
    }

    /// Keeps the earliest `keep` rows, and the items they belong to.
    fn keep_earliest(&mut self, keep: usize) {
        self.sort();
        self.rows.truncate(keep);
        let rows = &self.rows;
        self.items
            .retain(|id, _| rows.iter().any(|row| &row.id == id));
    }

    fn merge(&mut self, other: Found) {
        self.rows.extend(other.rows);
        self.items.extend(other.items);
        self.total += other.total;
    }
}

/// What a call looks for: the range, the zone floating and all-day times
/// are read in, and the text to find (in lower case).
#[derive(Clone)]
struct Window {
    from: chrono::DateTime<chrono::Utc>,
    to: chrono::DateTime<chrono::Utc>,
    tz: chrono_tz::Tz,
    needle: Option<String>,
}

/// Occurrences of the given calendar objects as rows, with their items,
/// plus the ids of objects whose expansion was cut.
fn occurrences_json(
    items: Vec<crate::caldav::RawItem>,
    home: &str,
    collection_id: &str,
    window: &Window,
    cap: usize,
    keep: usize,
) -> (Found, Vec<String>) {
    let mut found = Found::default();
    let mut cut = Vec::new();
    for item in items {
        let Ok(id) = ids::encode(home, &item.href) else {
            continue;
        };
        // One malformed object must not fail the whole call.
        let one = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            occurrences_of(&item, &id, collection_id, window, cap)
        }));
        match one {
            Ok((part, incomplete)) => {
                if incomplete {
                    cut.push(id.clone());
                }
                found.merge(part);
            }
            Err(_) => {
                tracing::warn!(item = %id, "calendar object could not be expanded; skipped");
                cut.push(id.clone());
            }
        }
        // Keep memory bounded: only the earliest `keep` occurrences matter.
        if found.rows.len() > 2 * keep {
            found.keep_earliest(keep);
        }
    }
    found.keep_earliest(keep);
    (found, cut)
}

/// The rows that fit a result, in order, with the items they belong to in
/// the order they first occur, and whether rows were left out. A row
/// counts with its item where it is the item's first, so the list and the
/// map together stay within the budget of a list (`fit`).
fn fit_rows(found: Found, limit: usize) -> (Vec<Value>, serde_json::Map<String, Value>, bool) {
    let Found {
        rows, mut items, ..
    } = found;
    let available = rows.len();
    let budget = super::RESULT_BUDGET_BYTES - super::LIST_RESERVE_BYTES;
    // The brackets of the list and of the map; each entry counts with its
    // comma.
    let mut size = 4;
    let mut kept = Vec::new();
    let mut kept_items = serde_json::Map::new();
    for row in rows {
        let mut len = row.value.to_string().len() + 1;
        let first_of_its_item = match items.get(&row.id) {
            Some(item) if !kept_items.contains_key(&row.id) => {
                // The id as a key with its quotes and colon, and the entry.
                len += row.id.len() + 3 + item.to_string().len() + 1;
                true
            }
            _ => false,
        };
        if kept.len() == limit || size + len > budget {
            break;
        }
        size += len;
        if first_of_its_item && let Some(item) = items.remove(&row.id) {
            kept_items.insert(row.id, item);
        }
        kept.push(row.value);
    }
    let truncated = kept.len() < available;
    (kept, kept_items, truncated)
}

/// Moves the details of an item that has one row into that row: a map
/// entry costs the id a second time, which pays only for an event that is
/// listed more than once. What is left in `items` are the events with
/// several rows. The result never grows by this, so what `fit_rows` let
/// through still fits.
fn inline_single_rows(rows: &mut [Value], items: &mut serde_json::Map<String, Value>) {
    let mut count: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    for id in rows.iter().filter_map(|row| row["id"].as_str()) {
        *count.entry(id.to_string()).or_default() += 1;
    }
    for row in rows.iter_mut() {
        let Some(id) = row["id"].as_str().map(str::to_string) else {
            continue;
        };
        if count.get(&id) != Some(&1) {
            continue;
        }
        let (Some(Value::Object(details)), Value::Object(row)) = (items.shift_remove(&id), row)
        else {
            continue;
        };
        for (name, value) in details {
            // What the occurrence says of itself stays.
            if !row.contains_key(&name) {
                row.insert(name, value);
            }
        }
    }
}

/// What a row and its item say of a component where they could differ:
/// its location, its status, and the start of its description.
fn details(comp: &calcard::icalendar::ICalendarComponent) -> [(&'static str, Option<String>); 3] {
    use calcard::icalendar::ICalendarProperty;
    [
        ("location", ical::text(comp, ICalendarProperty::Location)),
        ("status", ical::status(comp).map(str::to_string)),
        (
            "description",
            ical::text(comp, ICalendarProperty::Description)
                .map(|d| crate::text::cut(&d, ical::LIST_DESCRIPTION_CHARS)),
        ),
    ]
}

/// Occurrences of one calendar object as rows, with its item when it has
/// one in the range, and whether its expansion was cut.
///
/// A row says when and what: `id`, `start`, `end`, `summary`, `all_day`
/// where set, and `time_zone` where it is another than the list's. Everything else comes once, in
/// the item: taken from the master of a series (or, where the object has
/// none, from its first occurrence in the range). A location, status or
/// description is in the item only when every occurrence in the range
/// has the same; otherwise each row has its own.
/// An item that ends up with one row is put into that row
/// (`inline_single_rows`).
fn occurrences_of(
    item: &crate::caldav::RawItem,
    id: &str,
    collection_id: &str,
    window: &Window,
    cap: usize,
) -> (Found, bool) {
    use calcard::icalendar::{ICalendarComponentType, ICalendarProperty};
    let mut found = Found::default();
    let Some(cal) = ical::parse(&item.text) else {
        tracing::warn!(href = %item.href, "unparseable calendar object skipped");
        return (found, false);
    };
    let (occurrences, incomplete) =
        ical::event_occurrences_capped(&cal, window.from, window.to, window.tz, cap);
    let master = cal.components.iter().position(|c| {
        c.component_type == ICalendarComponentType::VEvent && !c.is_recurrence_override()
    });
    let mut shared: Option<[(&'static str, Option<String>); 3]> = None;
    // What each row's own component says, and which of the details some
    // row says otherwise than the item (also by not saying it at all).
    let mut own_details = Vec::new();
    let mut differs = [false; 3];
    let mut recurring = false;
    for o in occurrences {
        let summary = ical::text(o.comp, ICalendarProperty::Summary);
        let location = ical::text(o.comp, ICalendarProperty::Location);
        if !mentions(window.needle.as_deref(), [&summary, &location]) {
            continue;
        }
        recurring |= o.recurrence_id.is_some();
        let shared =
            shared.get_or_insert_with(|| details(master.map_or(o.comp, |at| &cal.components[at])));
        let value = json!({
            "id": id,
            "start": ical::format_time(&o.start, &o.anchor),
            "end": ical::format_time(&o.end, &o.anchor),
            "summary": summary,
            "all_day": (o.anchor == ical::Anchor::AllDay).then_some(true),
            // Only a zone other than the one the result names at its top.
            "time_zone": ical::time_zone_name(&o.anchor).filter(|zone| zone != window.tz.name()),
        });
        let own = details(o.comp);
        for (at, ((_, own), (_, of_item))) in own.iter().zip(shared.iter()).enumerate() {
            differs[at] |= own != of_item;
        }
        own_details.push(own);
        found.rows.push(Row {
            start: o.start.with_timezone(&chrono::Utc),
            summary: summary.unwrap_or_default(),
            id: id.to_string(),
            value,
        });
    }
    found.total = found.rows.len();
    // A detail the rows do not agree on is no detail of the item: each row
    // says its own, and a row that has none says nothing. Shared with the
    // item, a location an occurrence was changed to have no more would
    // come back from the series.
    for (row, own) in found.rows.iter_mut().zip(own_details) {
        for ((name, value), differs) in own.into_iter().zip(differs) {
            if differs && value.is_some() {
                row.value[name] = json!(value);
            }
        }
    }
    if let Some(mut shared) = shared {
        for ((_, value), differs) in shared.iter_mut().zip(differs) {
            if differs {
                *value = None;
            }
        }
        let of_item = master.map(|at| &cal.components[at]);
        let alarms = master.map_or(0, |at| cal.alarms_for_id(at as u32).count());
        let mut entry = json!({"collection_id": collection_id, "etag": item.etag});
        for (name, value) in shared {
            entry[name] = json!(value);
        }
        entry["recurrence_rule"] = json!(of_item.and_then(|c| {
            c.property(&ICalendarProperty::Rrule)
                .map(|e| ical::content_line(e).1)
        }));
        entry["recurring"] = json!(recurring.then_some(true));
        entry["has_attendees"] = json!(cal.components.iter().any(ical::has_attendees));
        entry["alarm_count"] = json!((alarms > 0).then_some(alarms));
        found.items.insert(id.to_string(), entry);
    }
    (found, incomplete)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(from: &str, to: &str) -> Window {
        Window {
            from: from.parse().unwrap(),
            to: to.parse().unwrap(),
            tz: chrono_tz::UTC,
            needle: None,
        }
    }

    #[test]
    fn a_range_is_not_empty_and_at_most_two_years() {
        let range = |from, to| range(from, to, chrono_tz::Europe::Berlin);
        assert!(range("2026-02-02", "2026-02-03").is_ok());
        assert!(range("2026-01-01", "2028-01-01").is_ok(), "two years");
        for (from, to) in [
            ("2026-02-03", "2026-02-02"),
            ("2026-02-02", "2026-02-02"),
            ("2026-01-01", "2028-01-04"),
            ("0001-01-02", "9999-01-01"),
            ("soon", "2026-02-02"),
        ] {
            assert!(
                matches!(range(from, to), Err(ToolError::InvalidArgument(_))),
                "{from} to {to}"
            );
        }
    }

    fn item(name: &str, ics: String) -> crate::caldav::RawItem {
        crate::caldav::RawItem {
            href: format!("/dav/cal/a/default/{name}.ics"),
            etag: "\"1\"".into(),
            text: ics,
        }
    }

    const HOME: &str = "/dav/cal/a/";

    fn id_of(name: &str) -> String {
        ids::encode(HOME, &format!("/dav/cal/a/default/{name}.ics")).unwrap()
    }

    /// A list shows the start of a description: 300 characters and an
    /// ellipsis. It is in the item, not in the row.
    #[test]
    fn a_long_description_is_cut_in_a_list() {
        let ics = format!(
            "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//t//EN\r\nBEGIN:VEVENT\r\nUID:l\r\nDTSTAMP:20260101T000000Z\r\nDTSTART:20260901T090000Z\r\nDTEND:20260901T100000Z\r\nSUMMARY:x\r\nDESCRIPTION:{}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
            "d".repeat(500)
        );
        let window = window("2026-09-01T00:00:00Z", "2026-09-02T00:00:00Z");
        let (found, _) = occurrences_json(vec![item("l", ics)], HOME, "c", &window, 4096, 10);
        assert!(found.rows[0].value.get("description").is_none());
        let description = found.items[&id_of("l")]["description"].as_str().unwrap();
        assert_eq!(description.chars().count(), 301);
        assert!(description.ends_with('…'));
    }

    const DAILY: &str = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//t//EN\r\nBEGIN:VEVENT\r\nUID:d\r\nDTSTAMP:20260101T000000Z\r\nDTSTART:20260101T090000Z\r\nDTEND:20260101T100000Z\r\nRRULE:FREQ=DAILY\r\nSUMMARY:x\r\nLOCATION:Room 1\r\nEND:VEVENT\r\n";

    #[test]
    fn only_the_earliest_occurrences_are_kept() {
        let ics = format!("{DAILY}END:VCALENDAR\r\n");
        let window = window("2026-01-01T00:00:00Z", "2027-01-01T00:00:00Z");
        let (found, cut) = occurrences_json(
            vec![item("d", ics)],
            HOME,
            "c",
            &window,
            ical::MAX_OCCURRENCES,
            3,
        );
        assert!(cut.is_empty());
        assert_eq!(found.rows.len(), 3, "bounded to keep");
        assert_eq!(found.rows[0].value["start"], "2026-01-01T09:00:00Z");
        assert_eq!(found.rows[2].value["start"], "2026-01-03T09:00:00Z");
        // What was counted is every occurrence in the range.
        assert_eq!(found.total, 365);
        assert_eq!(found.items.len(), 1);
    }

    /// A series is described once: its rows say when and what. Where one
    /// occurrence was moved somewhere else, every row says where it is.
    #[test]
    fn a_series_is_described_once_and_an_exception_says_what_differs() {
        let ics = format!(
            "{DAILY}BEGIN:VEVENT\r\nUID:d\r\nDTSTAMP:20260101T000000Z\r\nRECURRENCE-ID:20260102T090000Z\r\nDTSTART:20260102T110000Z\r\nDTEND:20260102T120000Z\r\nSUMMARY:x moved\r\nLOCATION:Room 9\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:d\r\nDTSTAMP:20260101T000000Z\r\nRECURRENCE-ID:20260103T090000Z\r\nDTSTART:20260103T090000Z\r\nDTEND:20260103T100000Z\r\nSUMMARY:x\r\nLOCATION:Room 1\r\nSTATUS:CANCELLED\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
        );
        let window = window("2026-01-01T00:00:00Z", "2026-01-04T00:00:00Z");
        let (found, _) = occurrences_json(vec![item("d", ics)], HOME, "c", &window, 4096, 10);
        let rows: Vec<String> = found.rows.iter().map(|r| r.value.to_string()).collect();
        let id = id_of("d");
        assert_eq!(
            rows,
            [
                format!(
                    r#"{{"id":"{id}","start":"2026-01-01T09:00:00Z","end":"2026-01-01T10:00:00Z","summary":"x","all_day":null,"time_zone":null,"location":"Room 1"}}"#
                ),
                format!(
                    r#"{{"id":"{id}","start":"2026-01-02T11:00:00Z","end":"2026-01-02T12:00:00Z","summary":"x moved","all_day":null,"time_zone":null,"location":"Room 9"}}"#
                ),
                format!(
                    r#"{{"id":"{id}","start":"2026-01-03T09:00:00Z","end":"2026-01-03T10:00:00Z","summary":"x","all_day":null,"time_zone":null,"location":"Room 1","status":"cancelled"}}"#
                ),
            ]
        );
        // Where the occurrences differ, each row has its own, and the item
        // has none for all of them.
        let entry = &found.items[&id];
        assert!(entry["location"].is_null() && entry["status"].is_null());
        assert_eq!(entry["recurrence_rule"], "FREQ=DAILY");
        assert_eq!(entry["recurring"], true);
        assert_eq!(entry["etag"], "\"1\"");
        assert_eq!(entry["collection_id"], "c");
        assert_eq!(entry["has_attendees"], false);
    }

    /// A row names its zone only where it is another than the one the
    /// list is read in, which the result names once. Start and end keep
    /// their offsets either way.
    #[test]
    fn a_row_names_its_zone_only_when_it_differs() {
        let event = |uid: &str, start: &str| {
            format!(
                "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//t//EN\r\nBEGIN:VEVENT\r\nUID:{uid}\r\nDTSTAMP:20260101T000000Z\r\n{start}\r\nDURATION:PT1H\r\nSUMMARY:{uid}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
            )
        };
        let items = vec![
            item(
                "berlin",
                event("berlin", "DTSTART;TZID=Europe/Berlin:20260901T090000"),
            ),
            item(
                "lisbon",
                event("lisbon", "DTSTART;TZID=Europe/Lisbon:20260901T100000"),
            ),
            item("utc", event("utc", "DTSTART:20260901T110000Z")),
            item("floating", event("floating", "DTSTART:20260901T140000")),
            item("allday", event("allday", "DTSTART;VALUE=DATE:20260902")),
        ];
        let mut window = window("2026-09-01T00:00:00Z", "2026-09-03T00:00:00Z");
        window.tz = chrono_tz::Europe::Berlin;
        let (mut found, _) = occurrences_json(items, HOME, "c", &window, 4096, 10);
        found.sort();
        let rows: Vec<(String, Value, String)> = found
            .rows
            .iter()
            .map(|r| {
                (
                    r.summary.clone(),
                    r.value["time_zone"].clone(),
                    r.value["start"].as_str().unwrap().to_string(),
                )
            })
            .collect();
        let row =
            |name: &str, zone: Value, start: &str| (name.to_string(), zone, start.to_string());
        assert_eq!(
            rows,
            [
                row("berlin", Value::Null, "2026-09-01T09:00:00+02:00"),
                row(
                    "lisbon",
                    json!("Europe/Lisbon"),
                    "2026-09-01T10:00:00+01:00"
                ),
                row("utc", json!("UTC"), "2026-09-01T11:00:00Z"),
                row("floating", Value::Null, "2026-09-01T14:00:00"),
                row("allday", Value::Null, "2026-09-02"),
            ]
        );
    }

    /// An occurrence that was changed to have no location, description or
    /// status must not get the series' ones back: not from the item it
    /// shares with the other rows, and not when it is the only row and
    /// the item is put into it.
    #[test]
    fn an_exception_that_clears_a_field_does_not_show_the_series_value() {
        let ics = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//t//EN\r\nBEGIN:VEVENT\r\nUID:w\r\nDTSTAMP:20260101T000000Z\r\nDTSTART:20260105T090000Z\r\nDTEND:20260105T100000Z\r\nRRULE:FREQ=WEEKLY\r\nSUMMARY:Workshop\r\nLOCATION:Room 1\r\nDESCRIPTION:Bring laptops\r\nSTATUS:TENTATIVE\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:w\r\nDTSTAMP:20260101T000000Z\r\nRECURRENCE-ID:20260112T090000Z\r\nDTSTART:20260112T090000Z\r\nDTEND:20260112T100000Z\r\nSUMMARY:Workshop, remote\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let listed = |from: &str, to: &str| {
            let window = window(from, to);
            let (mut found, _) =
                occurrences_json(vec![item("w", ics.into())], HOME, "c", &window, 4096, 10);
            found.sort();
            let (mut rows, mut items, _) = fit_rows(found, 10);
            inline_single_rows(&mut rows, &mut items);
            let mut out = json!({"events": rows, "items": items});
            crate::tools::absent_means_unset(&mut out);
            out
        };
        // Three weeks: the series, with the changed one in the middle.
        let out = listed("2026-01-05T00:00:00Z", "2026-01-20T00:00:00Z");
        let rows = out["events"].as_array().unwrap();
        assert_eq!(rows.len(), 3);
        let entry = &out["items"][id_of("w")];
        for field in ["location", "description", "status"] {
            assert!(rows[1].get(field).is_none(), "{field}: {}", rows[1]);
            assert!(entry.get(field).is_none(), "{field}: {entry}");
        }
        assert_eq!(rows[1]["summary"], "Workshop, remote");
        for row in [&rows[0], &rows[2]] {
            assert_eq!(row["location"], "Room 1");
            assert_eq!(row["description"], "Bring laptops");
            assert_eq!(row["status"], "tentative");
        }
        assert_eq!(entry["recurrence_rule"], "FREQ=WEEKLY");
        // The changed one alone: nothing of the series' details.
        let out = listed("2026-01-12T00:00:00Z", "2026-01-13T00:00:00Z");
        let rows = out["events"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert!(out.get("items").is_none(), "{out}");
        for field in ["location", "description", "status"] {
            assert!(rows[0].get(field).is_none(), "{field}: {}", rows[0]);
        }
        assert_eq!(rows[0]["etag"], "\"1\"");
        assert_eq!(rows[0]["recurrence_rule"], "FREQ=WEEKLY");
        // Rows that all say the same still say it once.
        let out = listed("2026-01-19T00:00:00Z", "2026-02-03T00:00:00Z");
        assert_eq!(out["items"][id_of("w")]["location"], "Room 1");
        assert!(
            out["events"]
                .as_array()
                .unwrap()
                .iter()
                .all(|r| r.get("location").is_none())
        );
    }

    /// The rows and the map of items stay within the budget of a list
    /// together, and what is kept is whole: every row has its item, in
    /// time order, and no item is there without a row.
    #[test]
    fn rows_and_items_fit_the_budget_together() {
        use crate::tools::{LIST_RESERVE_BYTES, RESULT_BUDGET_BYTES};
        let window = window("2026-09-01T00:00:00Z", "2026-09-02T00:00:00Z");
        let items: Vec<crate::caldav::RawItem> = (0..400)
            .map(|n| {
                let ics = format!(
                    "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//t//EN\r\nBEGIN:VEVENT\r\nUID:f{n}\r\nDTSTAMP:20260101T000000Z\r\nDTSTART:20260901T{:02}{:02}00Z\r\nDURATION:PT5M\r\nSUMMARY:event {n:03}\r\nLOCATION:{}\r\nDESCRIPTION:{}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
                    n / 60,
                    n % 60,
                    "\"".repeat(100),
                    "d".repeat(400)
                );
                item(&format!("f{n}"), ics)
            })
            .collect();
        let (mut found, _) = occurrences_json(items, HOME, "c", &window, 4096, 501);
        found.sort();
        assert_eq!(found.total, 400);
        let (rows, items, truncated) = fit_rows(found, 500);
        assert!(truncated, "400 events of some 700 bytes do not fit");
        assert!(rows.len() > 50 && rows.len() < 400, "{}", rows.len());
        assert_eq!(rows.len(), items.len());
        // As it is written once the unset fields are left out.
        let mut result = json!({"events": rows, "items": items});
        let unpruned = result.to_string().len();
        crate::tools::absent_means_unset(&mut result);
        let written = result.to_string().len();
        assert!(written <= unpruned);
        assert!(
            unpruned + LIST_RESERVE_BYTES <= RESULT_BUDGET_BYTES + 22,
            "{unpruned} leaves no room for the fields around the list"
        );
        assert!(unpruned > RESULT_BUDGET_BYTES - LIST_RESERVE_BYTES - 2000);
        let rows = result["events"].as_array().unwrap();
        for (n, row) in rows.iter().enumerate() {
            assert_eq!(row["summary"], format!("event {n:03}"), "in time order");
            assert!(result["items"].get(row["id"].as_str().unwrap()).is_some());
        }
        // An event with one row gets its details there: nothing is lost,
        // nothing is said twice, and the result does not grow.
        let (mut rows, mut items) = (rows.clone(), result["items"].as_object().unwrap().clone());
        inline_single_rows(&mut rows, &mut items);
        assert!(items.is_empty());
        assert!(
            rows.iter()
                .all(|row| row["etag"] == "\"1\"" && row["collection_id"] == "c")
        );
        let inlined = json!({"events": rows, "items": items}).to_string().len();
        assert!(inlined < written, "{inlined} is no more than {written}");
        // The limit cuts as before, and the items follow the rows.
        let window = self::window("2026-01-01T00:00:00Z", "2026-02-01T00:00:00Z");
        let series = item("d", format!("{DAILY}END:VCALENDAR\r\n"));
        let (found, _) = occurrences_json(vec![series], HOME, "c", &window, 4096, 501);
        let (rows, items, truncated) = fit_rows(found, 7);
        assert_eq!((rows.len(), items.len(), truncated), (7, 1, true));
        // A series stays in the map, and its rows stay short.
        let (mut rows, mut items) = (rows, items);
        inline_single_rows(&mut rows, &mut items);
        assert_eq!(items.len(), 1);
        assert!(rows.iter().all(|row| row.get("etag").is_none()));
    }

    #[test]
    fn cut_expansion_names_the_item() {
        let ics = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//t//EN\r\nBEGIN:VEVENT\r\nUID:m\r\nDTSTAMP:20200101T000000Z\r\nDTSTART:20200101T000000Z\r\nDTEND:20200101T000100Z\r\nRRULE:FREQ=MINUTELY\r\nSUMMARY:x\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
        let window = window("2026-06-01T00:00:00Z", "2026-06-01T00:10:00Z");
        let (found, cut) =
            occurrences_json(vec![item("m", ics.into())], HOME, "c", &window, 4096, 100);
        assert!(found.rows.is_empty() && found.items.is_empty());
        assert_eq!(cut, [id_of("m")]);
    }
}
