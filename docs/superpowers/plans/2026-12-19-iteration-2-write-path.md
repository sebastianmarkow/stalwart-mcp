# stalwart-mcp iteration 2 (write path) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** The five write tools (`create_event`, `update_event`, `create_task`, `update_task`, `delete_item`) with etag protection, in-place editing that keeps data the server does not understand, the attendee and recurring-series guards, and read/write keys, all tested against a fresh Stalwart 1.3.1.

**Architecture:** Writes go through new `CalDav::put`/`CalDav::delete` with `If-Match`/`If-None-Match`. A new `src/ical_write.rs` builds new objects and patches parsed `calcard` objects in place, then re-serialises them (`ICalendar` `Display`) and adds missing `VTIMEZONE`s (`ICalendar::add_missing_timezones`). Each API key gets an access level; read keys neither see nor call write tools.

**Tech Stack:** as iteration 1 (Rust 2024, rmcp 3.15, axum 0.8, reqwest 0.13, quick-xml, calcard 0.3.14, chrono/chrono-tz). No new dependencies.

**Spec:** `docs/superpowers/specs/2026-12-17-stalwart-mcp-design.md` (section 5 rules). Facts: `docs/stalwart-notes.md`.

## Global Constraints

- Branch `feat/iteration-2-write-path`; nothing pushed.
- Stalwart under test: the pinned 1.3.1 digest in `tests/support/stalwart.rs`.
- Nothing about any particular deployment in the repo (example.com, 192.0.2.0/24 only). Before every commit, run the maintainer's local leak check (its term list is kept outside the repo) on the staged diff and message: 0 hits.
- Secrets never in logs, errors, tool results or test output; Stalwart response bodies never passed through.
- Every update and delete sends `If-Match` with the caller's etag; a 412 becomes `conflict` ("changed since you read it; read it again"). No retry overwrites.
- Updates edit the parsed object in place: every property and component the tool did not touch survives. `DTSTAMP` and `LAST-MODIFIED` are set to now on every write; `SEQUENCE` is incremented when DTSTART, DTEND, DURATION, DUE, RRULE or STATUS changes (RFC 5545 3.8.7.4).
- `update_event`, `update_task` and `delete_item` refuse items that have `ATTENDEE`s (error `refused`). New items never get attendees.
- `update_event` on a series with `RECURRENCE-ID` components or `EXDATE`s refuses changes to start, end, duration, time zone or recurrence rule (error `refused`); other fields change on the master only.
- New items are written in a named zone: `time_zone` argument, else `default_timezone`; inputs with an offset are converted into that zone. Dates (`YYYY-MM-DD`) make all-day items. Floating times are never created (*my call: DST-safe recurrence*).
- Defaults when only `start` is given: timed event 60 minutes, all-day event 1 day (*my call*).
- The app password gains exactly `davCalPut` and `davCalDelete`; still no `calendarSchedulingSend`.
- Every task ends green on `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`.

## Review Focus

1. An event changed on the phone between the agent's read and its update → `conflict`, the stored object is unchanged. Test in Task 7 (`update_with_stale_etag_conflicts`).
2. Editing an event made by Apple Calendar or Thunderbird keeps its alarms, `X-` properties, `CATEGORIES` and `ATTACH`. Tests in Task 5 (`patch_preserves_unknown_data`) and Task 7 (`update_preserves_alarms_end_to_end`).
3. A recurring series with a moved occurrence: changing its time is refused; changing its title changes the master only and the moved occurrence keeps its own title. Tests in Task 5.
4. A weekly event created in Europe/Berlin keeps 09:00 local time across the October DST change (TZID plus `VTIMEZONE`, not UTC). Test in Task 6 (`weekly_event_keeps_local_time_across_dst`).
5. A read key does not list write tools and is refused if it calls one; deleting a received invitation is refused. Tests in Tasks 6 and 8.

---

### Task 1: Key access levels

**Files:**
- Modify: `src/config.rs`, `src/main.rs`, `src/http.rs`, `src/mcp.rs`, `src/tools/mod.rs`, `src/error.rs`, `examples/config.toml`
- Test: unit tests in `src/config.rs`, `src/tools/mod.rs`; `tests/cli.rs`; `tests/support/server.rs` (keys with access)

**Interfaces:**
- Produces:
  - `#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)] #[serde(rename_all = "lowercase")] pub enum Access { Read, Write }` in `src/config.rs`; `KeyConfig { name, sha256, access: Access }`. TOML: `access = "read"` or `"write"`, **required** (*my call: no silent default for a permission*).
  - `ToolSpec { name, description, input_schema, access: Access }`; `pub fn visible(specs: Vec<ToolSpec>, access: Access) -> Vec<ToolSpec>` (Read keys get only `Access::Read` specs; Write keys get all).
  - `http::Client { pub name: String, pub access: Access }` replaces `ClientName` in request extensions.
  - `ToolError` gains `Forbidden` (code `forbidden`, "this key may not use this tool" / "Stalwart refused this change"), `Conflict` (code `conflict`, "the item changed since you read it; read it again"), `Refused(String)` (code `refused`, message as given).
  - `mcp.rs` `call_tool`: a tool whose spec is not `visible` for the client's access → `Forbidden` without running it.
  - CLI: `stalwart-mcp keygen --name <n> --access <read|write>` (required); snippet includes `access = "..."`.
  - Test helper `spawn(...)` returns `TestServer { key /*write*/, read_key, .. }`.

- [ ] **Step 1: Write failing tests:** `rejects_key_without_access`, `parses_read_and_write_access` (config); `read_access_sees_only_read_tools` (tools::visible with two synthetic specs); `keygen_requires_access` and update `keygen_prints_key_and_matching_snippet` to pass `--access write` and expect `access = "write"` (cli); `example_config_loads` keeps passing.
- [ ] **Step 2:** Run `cargo test --lib && cargo test --test cli` → FAIL.
- [ ] **Step 3:** Implement. All four existing tools get `Access::Read`.
- [ ] **Step 4:** Run `cargo test` → PASS (all iteration-1 tests still green).
- [ ] **Step 5:** Commit `Add read and write key access levels`.

### Task 2: Write-capable app password and the scheduling check

**Files:**
- Modify: `tests/support/stalwart.rs` (permissions; second account), `tests/app_password_scope.rs`, `docs/stalwart-notes.md`

**Interfaces:**
- Produces: `APP_PASSWORD_PERMISSIONS` adds `davCalPut`, `davCalDelete`; harness creates a second account `bob@example.com` (random password) and exposes `TestStalwart::raw_as_bob(method, path, body, headers)` and `bob_calendar_home()`.

- [ ] **Step 1: Write the tests** in `tests/app_password_scope.rs`:
  - replace `cannot_write_calendars_on_read_path` with `can_write_and_delete_own_calendar` (PUT 201, DELETE 204 with the app password);
  - `cannot_write_other_accounts_calendar` (PUT into `bob_calendar_home()` with alice's app password → 403 or 404);
  - `scheduling_not_sent_with_app_password`: PUT with the app password an event whose `ORGANIZER` is alice and `ATTENDEE` is bob; then poll bob's calendar home and his JMAP `Email/query` for 5 s. Pass if the PUT is refused (403) **or** bob receives nothing. Record which of the two happened in `docs/stalwart-notes.md`.
  - keep the mail, credential and account refusals green.
- [ ] **Step 2:** Run `cargo test --test app_password_scope`.
- [ ] **Step 3: Gate.** If bob receives an invitation, **stop and report**: the "no email side effects" rule would rest on the tool guard alone.
- [ ] **Step 4:** Commit `Give the app password calendar write permissions`.

### Task 3: CalDAV writes

**Files:**
- Modify: `src/caldav/mod.rs`
- Test: `tests/write_tools.rs` (new binary, own container; shares `tests/support`)

**Interfaces:**
- Produces:
  - `pub enum Precondition { IfMatch(String), IfNoneMatch }`
  - `pub async fn CalDav::put(&self, href: &str, ical: &str, pre: Precondition) -> Result<String /*etag*/, ToolError>` — `Content-Type: text/calendar; charset=utf-8`; 201/204 → the response `ETag`, or a follow-up `get(href)` etag when the header is missing; 412 → `Conflict`; 403 → `Forbidden`; 400/415 → `InvalidArgument("Stalwart rejected the calendar data")`.
  - `pub async fn CalDav::delete(&self, href: &str, etag: &str) -> Result<(), ToolError>` — 200/204 → Ok; 412 → `Conflict`; 404 → `NotFound`; 403 → `Forbidden`.
  - Reads keep mapping 403 to `UpstreamAuth`; writes map 403 to `Forbidden` (resolves the iteration-1 deferred minor).

- [ ] **Step 1: Write failing tests** (`tests/write_tools.rs`, driving `CalDav` directly via a `StalwartConfig` built from the harness): `put_new_returns_etag`, `put_existing_with_if_none_match_conflicts`, `put_with_stale_etag_conflicts`, `delete_with_stale_etag_conflicts`, `delete_then_get_is_not_found`.
- [ ] **Step 2:** Run `cargo test --test write_tools` → FAIL.
- [ ] **Step 3:** Implement; `send` takes the content type and a flag for write-side 403 mapping.
- [ ] **Step 4:** Run → PASS. **Step 5:** Commit `Add CalDAV put and delete with preconditions`.

### Task 4: Building new events and tasks

**Files:**
- Create: `src/ical_write.rs`
- Modify: `src/lib.rs`

**Interfaces:**
- Produces:
  - `#[derive(Default, Clone)] pub struct EventInput { pub summary: Option<String>, pub start: Option<String>, pub end: Option<String>, pub duration_minutes: Option<u32>, pub time_zone: Option<String>, pub location: Option<Option<String>>, pub description: Option<Option<String>>, pub recurrence_rule: Option<Option<String>>, pub alarms: Option<Vec<u32> /*minutes before*/> }` — outer `None` = unchanged; `Some(None)` = remove.
  - `#[derive(Default, Clone)] pub struct TaskInput { pub summary: Option<String>, pub due: Option<Option<String>>, pub start: Option<Option<String>>, pub time_zone: Option<String>, pub priority: Option<Option<u8>>, pub description: Option<Option<String>>, pub status: Option<TaskStatus>, pub percent_complete: Option<u8> }`; `pub enum TaskStatus { NeedsAction, InProcess, Completed, Cancelled }` (serde `kebab-case`).
  - `pub fn new_event(input: &EventInput, default_tz: chrono_tz::Tz, now: DateTime<Utc>) -> Result<(String /*uid*/, String /*ics*/), ToolError>`
  - `pub fn new_task(input: &TaskInput, default_tz: chrono_tz::Tz, now: DateTime<Utc>) -> Result<(String, String), ToolError>`
  - UID: 128 random bits, hex, `@stalwart-mcp`; PRODID `-//stalwart-mcp//EN`; DTSTAMP/CREATED/LAST-MODIFIED = now; SEQUENCE 0; VALARM = `ACTION:DISPLAY`, `TRIGGER:-PT<n>M`, `DESCRIPTION:<summary>`; RRULE validated by parsing a one-line calendar with `calcard` (invalid → `InvalidArgument`); `add_missing_timezones()` after building.

- [ ] **Step 1: Write failing unit tests:** `timed_event_in_named_zone` (start `2026-06-01T09:00` in Europe/Berlin → `DTSTART;TZID=Europe/Berlin:20260601T090000`, `DTEND` 10:00, a `VTIMEZONE` for Europe/Berlin), `offset_input_converted_into_zone` (`2026-06-01T07:00:00Z` → 09:00 Berlin), `all_day_event_from_date` (`DTSTART;VALUE=DATE`, DTEND next day), `duration_minutes_sets_end`, `alarms_become_valarms`, `invalid_rrule_rejected`, `summary_required`, `end_before_start_rejected`, `task_with_due_date_and_priority`, `new_items_parse_back` (output re-parses with `calcard`, re-read through `ical::prop_time` gives the input instants).
- [ ] **Step 2:** Run `cargo test --lib ical_write` → FAIL. **Step 3:** Implement. **Step 4:** PASS.
- [ ] **Step 5:** Commit `Build new events and tasks`.

### Task 5: Patching existing objects in place

**Files:**
- Modify: `src/ical_write.rs`
- Create: `tests/fixtures/write/thunderbird.ics` (X-MOZ-GENERATION, X-MOZ-LASTACK, CATEGORIES, ATTACH;VALUE=URI, VALARM), reuse `tests/fixtures/event-apple.ics`, `event-weekly.ics`, `event-invite.ics`, `errands-inprocess.ics` via `include_str!`. Files under `tests/fixtures/write/` are not loaded into the read-test container.

**Interfaces:**
- Produces:
  - `pub fn patch_event(ics: &str, patch: &EventInput, default_tz: chrono_tz::Tz, now: DateTime<Utc>) -> Result<String, ToolError>`
  - `pub fn patch_task(ics: &str, patch: &TaskInput, default_tz: chrono_tz::Tz, now: DateTime<Utc>) -> Result<String, ToolError>`
  - Guards return `Refused`: attendees present ("…has attendees; change it in a calendar app so they are notified correctly"); series with overrides/EXDATE and a timing change ("…has changed or removed occurrences; change its time in a calendar app"). Wrong kind (event id to `patch_task`) → `InvalidArgument`.
  - Task status: `Completed` sets `STATUS:COMPLETED`, `COMPLETED:<now>`, `PERCENT-COMPLETE:100`; any other status removes `COMPLETED`.

- [ ] **Step 1: Write failing unit tests:** `patch_preserves_unknown_data` (Thunderbird and Apple: change summary; every unfolded content line of the input except SUMMARY, DTSTAMP, LAST-MODIFIED, SEQUENCE is present in the output after the same `calcard` normalisation — compare against `parse(input).to_string()`, not the raw file), `patch_bumps_sequence_only_for_timing`, `patch_sets_last_modified_and_dtstamp`, `clearing_location_removes_it`, `alarms_patch_replaces_alarm_set`, `series_with_override_refuses_time_change`, `series_with_override_title_changes_master_only`, `event_with_attendees_refused` (event-invite), `task_completion_sets_completed_and_percent`, `reopening_task_removes_completed`, `patch_event_on_task_is_invalid_argument`, `start_change_keeps_duration` (move start of a 1-hour event by 2 h without `end` → end moves too).
- [ ] **Step 2:** Run → FAIL. **Step 3:** Implement on the parsed `ICalendar` (`property_mut`, entry replacement, `remove_component_ids` for VALARMs). **Step 4:** PASS.
- [ ] **Step 5:** Commit `Patch events and tasks in place`.

### Task 6: `create_event` and `create_task`

**Files:**
- Create: `src/tools/write.rs` (create, update, delete handlers and specs)
- Modify: `src/tools/mod.rs`, `src/tools/item.rs` (expose `pub async fn item_json(ctx, id, raw: bool, tz) -> Result<Value, ToolError>` reused as the write tools' result), `src/mcp.rs` (tool annotations)
- Test: `tests/write_tools.rs`

**Interfaces:**
- Consumes: `ical_write::{new_event, new_task}`, `CalDav::put(.., Precondition::IfNoneMatch)`, `events::selected_collections`.
- Input `create_event`: `{ collection_id?, summary, start, end?, duration_minutes?, time_zone?, location?, description?, recurrence_rule?, alarms?: [minutes] }`; `create_task`: `{ collection_id?, summary, due?, start?, time_zone?, priority?, description? }`. Default collection: the first collection (PROPFIND order) holding the component; a chosen collection that does not hold it → `InvalidArgument`. Resource name `<uid>.ics`.
- Output: the new item as `get_item` returns it (without `raw`).
- Annotations (rmcp `ToolAnnotations`): read tools `read_only_hint: true`; create tools `read_only_hint: false, destructive_hint: false`; update and delete `destructive_hint: true`; all `open_world_hint: false`.

- [ ] **Step 1: Write failing tests:** `create_event_then_list_and_get`, `create_all_day_event`, `weekly_event_keeps_local_time_across_dst` (create weekly Mondays 09:00 Berlin from 2026-10-19; `list_events` 2026-10-19..2026-11-03 → `09:00:00+02:00`, `09:00:00+01:00`, `09:00:00+01:00`), `create_task_in_task_collection`, `create_task_in_event_only_collection_is_invalid_argument`, `read_key_does_not_list_write_tools`, `read_key_calling_create_is_forbidden`, `write_tools_have_annotations`.
- [ ] **Step 2:** Run `cargo test --test write_tools` → FAIL. **Step 3:** Implement. **Step 4:** PASS.
- [ ] **Step 5:** Commit `Add create_event and create_task`.

### Task 7: `update_event` and `update_task`

**Files:** Modify `src/tools/write.rs`; test `tests/write_tools.rs`.

**Interfaces:**
- Input `update_event`: `{ id, etag, summary?, start?, end?, duration_minutes?, time_zone?, location?, description?, recurrence_rule?, alarms? }` (nullable fields clear); `update_task`: `{ id, etag, summary?, due?, start?, time_zone?, priority?, description?, status?, percent_complete? }`.
- Flow: `get(href)`; caller's etag ≠ current → `Conflict` without writing; patch; `put(.., IfMatch(etag))`; return the item as `get_item` does.

- [ ] **Step 1: Write failing tests:** `update_event_summary`, `update_with_stale_etag_conflicts` (raw PUT with the account password changes the item after the agent's read; update → `conflict`; raw GET shows the raw-PUT version), `update_preserves_alarms_end_to_end` (raw PUT of `tests/fixtures/write/thunderbird.ics`; update summary; raw GET still has the VALARM, X-MOZ and CATEGORIES lines), `update_invitation_refused`, `update_series_time_with_override_refused`, `complete_task_sets_completed`, `update_task_with_event_id_is_invalid_argument`.
- [ ] **Step 2:** FAIL. **Step 3:** Implement. **Step 4:** PASS. **Step 5:** Commit `Add update_event and update_task`.

### Task 8: `delete_item`

**Files:** Modify `src/tools/write.rs`; test `tests/write_tools.rs`; `docs/stalwart-notes.md`.

**Interfaces:**
- Input `{ id, etag }`; flow as update (fresh read, etag compare, attendee guard) then `delete(href, etag)`; output `{"deleted": id}`.

- [ ] **Step 1: Write failing tests:** `delete_event`, `delete_with_stale_etag_conflicts`, `delete_invitation_refused`, `read_key_calling_delete_is_forbidden`, `delete_collection_id_is_invalid_id`.
- [ ] **Step 2:** FAIL. **Step 3:** Implement. **Step 4:** PASS.
- [ ] **Step 5:** Find Stalwart's retention for deleted calendar items (source or `x:` setting on the test container) and note it in `docs/stalwart-notes.md`. Commit `Add delete_item`.

### Task 9: Iteration check

- [ ] **Step 1:** `cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test` → green; run `cargo test` a second time → green.
- [ ] **Step 2:** Run the local leak check over `git log -p main..HEAD` and the messages: 0 hits (the GitHub user name in the commit address is expected).
- [ ] **Step 3:** Update the status table in `docs/stalwart-notes.md` (round-trip, scheduling, retention) and the design's untested markers it settles.
- [ ] **Step 4:** Commit `Iteration 2 notes`. Final whole-branch review; stop for the user at the gate.

## Changes after expert review (2026-12-19)

A product, an MCP-architecture and a Stalwart review ran against the plan
after Task 2. These changes override the tasks above where they differ.

- **Patch semantics:** an absent or `null` field is unchanged; fields are
  removed only via `clear: [...]` (`EventField`/`TaskField`). Replaces
  `Option<Option<T>>`.
- **Recurring items:** timing changes in `update_event` and `delete_item` on an
  item with an `RRULE` need `whole_series: true` (refused with reason
  `recurring_series`); completing a recurring task is refused
  (`recurring_task`); replacing alarms is refused when an existing alarm is not
  a relative DISPLAY/AUDIO alarm (`alarms_not_replaceable`).
- **Errors:** `forbidden` is split into `read_only_key` and
  `upstream_forbidden`; `refused` carries a stable `reason`
  (`has_attendees`, `series_has_exceptions`, `recurring_series`,
  `recurring_task`, `alarms_not_replaceable`) and a hint; etags are accepted
  with or without quotes and `W/`.
- **Create:** retry-safe. The resource name is a hash of `idempotency_key`
  when given, else of collection, kind, summary and start/end or due; an
  existing name returns the existing item with `existing: true`.
- **Default collection:** optional `default_event_collection` /
  `default_task_collection` in the config (name or id); else the only
  collection holding the component; else `invalid_argument` listing the
  candidates.
- **Tools:** `ToolSpec` gains `title`; every tool has annotations
  (read-only, destructive, idempotent, open-world hints). Descriptions state
  that all-day `end` is exclusive and that `get_item` shows the series' first
  occurrence; list results echo the `time_zone` used; `list_tasks` gains
  `text`.
- **Robustness:** a 120 s deadline per tool call; the CalDAV permit is released
  while backing off; `Authorization` accepts the raw key as well as `Bearer`,
  and `X-Api-Key` / `X-Auth-Token` are tried when it does not match.
- **Audit:** write tools log the item id.
- **Tests:** one client on the 2026-07-28 discovery lifecycle.
