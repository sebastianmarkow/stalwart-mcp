# Tasks as their own key level — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Per-key `calendar` and `tasks` levels (`none|read|write`) replace the single calendar `access` level, enforced per tool and per stored object.

**Architecture:** `KeyConfig` carries `calendar`, `tasks`, `mail`; `ToolSpec` names the scope a tool needs; `tools::refusal` decides visibility and the error; tools that take an item id check the stored component against the caller's levels before returning or changing anything.

**Tech Stack:** Rust 2024, rmcp, calcard (component types), existing CalDAV client and test harness (Stalwart 1.3.1 in Docker).

**Spec:** `docs/superpowers/specs/2026-12-19-tasks-level-design.md`

**Starts from:** `feat/tasks-level` at the spec commit (on `main` b5ad3e6).

## Global Constraints

- Existing configurations with `access = "read"|"write"` keep their behaviour exactly (both sides at that level).
- New error codes: `calendar_not_enabled`, `tasks_not_enabled`; both in `tools::changed_nothing`.
- No check reads or returns item content to a key without the level for that component; refusals happen before any write.
- No deployment details in the repo: run the maintainer's leak check before each commit. No push, no merge.
- Every task ends green on `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` (gating), `cargo test`.

## Review Focus

1. A tasks-only key reaching event content or changing an event: `get_item` (with and without `raw`), `delete_item`, `update_task` with an event id, `list_collections` components, `list_events` (hidden). Task 3.
2. The same for a calendar-only key and tasks. Task 3.
3. A config with `access` only behaves as before, including `read_only_key` for write tools. Task 1, 2.
4. A key granting nothing is refused at config load and by `keygen`. Task 1.
5. A mail-only key lists no calendar or task tool and calling one gives `calendar_not_enabled` / `tasks_not_enabled`. Task 2.

---

### Task 1: Levels in config and keygen

**Files:** `src/config.rs`, `src/main.rs`, `examples/config.toml`; tests in `src/config.rs` and `tests/cli.rs`.

**Interfaces:**
- Produces: `pub enum Level { None, Read, Write }` (serde lowercase, `clap::ValueEnum`, `as_str`, `Default = None`); `KeyConfig { name, sha256, calendar: Level, tasks: Level, mail: MailAccess }` (field `access` removed). `Access` may remain only as the parsing shorthand.

- [ ] Tests first (unit): `access_sets_both_sides` (access = "read" → calendar Read, tasks Read; "write" → Write, Write); `explicit_level_overrides_access` (access = "write", tasks = "read" → calendar Write, tasks Read); `absent_levels_are_none_without_access` (tasks = "write" only → calendar None, tasks Write); `key_granting_nothing_is_an_error` (no access, calendar/tasks absent or "none", mail "none" → error naming the key); `mail_only_key_is_accepted`; `unknown_level_is_rejected` ("admin"). Update `rejects_key_without_access` to the new rule (a key without access but with tasks is valid). Run → fail.
- [ ] Implement the parsing rules (spec "Levels per key").
- [ ] Tests first (cli): `keygen --name t --tasks write` prints `tasks = "write"` and no `calendar` line; `keygen --name a --access read` prints `calendar = "read"` and `tasks = "read"`; `keygen --name n` (nothing granted) exits non-zero with a message; `--mail send` still works. Implement.
- [ ] `examples/config.toml`: comment the two levels and the shorthand; keep it parseable (existing example-config test).
- [ ] Commit.

### Task 2: Tool scopes, visibility and refusal

**Files:** `src/tools/mod.rs` (`ToolSpec`, `refusal`, `visible`, `Caller`, `ToolError` codes), `src/mcp.rs`, `src/http.rs` (`Client`), every tool spec (`collections.rs`, `events.rs`, `tasks.rs`, `item.rs`, `write.rs`, mail files); tests in `src/tools/mod.rs`, `tests/auth.rs` or a new `tests/levels.rs`, `tests/support/server.rs`.

**Interfaces:**
- Consumes: `Level`, `KeyConfig` (Task 1).
- Produces: `ToolSpec.scope: Scope` replacing `access`, with `pub enum Scope { Mail, Calendar(Level), Tasks(Level), Either(Level) }`; `refusal(spec, calendar: Level, tasks: Level, mail: MailAccess) -> Option<ToolError>`; `visible(specs, calendar, tasks, mail)`; `Caller { name, calendar, tasks, mail }`; `Client { name, calendar, tasks, mail }`; `ToolError::CalendarNotEnabled`, `ToolError::TasksNotEnabled` with codes `calendar_not_enabled`, `tasks_not_enabled`.
- Rules: `Calendar(need)`: calendar None → `CalendarNotEnabled`; need Write and calendar Read → `ReadOnlyKey`. `Tasks(need)` alike with `TasksNotEnabled`. `Either(need)`: allowed if either side meets `need`; otherwise the error of the side that is closer (Read on a side for a Write need → `ReadOnlyKey`; both None → `CalendarNotEnabled`). `Mail`: mail rules as today, no calendar check.

- [ ] Tests first (unit, synthetic specs): the rule table above, including `mail_tools_need_no_calendar_level` and `either_scope_opens_with_one_side`. Run → fail. Implement. Update the existing visibility tests to the new signature with the same expectations for `access`-style keys.
- [ ] Harness: `tests/support/server.rs` `spawn()` adds keys `calendar_key` (calendar write, tasks none), `tasks_key` (tasks write, calendar none), `mail_only_key` (mail read only). Keep `key`, `read_key`, `mail_key` as they are.
- [ ] Tests first (integration, `tests/levels.rs`): `tasks_key_lists_no_event_tools` (tools/list has list_tasks, create_task, update_task, list_collections, get_item, delete_item; not list_events, create_event, update_event); `calendar_key_lists_no_task_tools`; `mail_only_key_lists_no_calendar_tools` and calling `list_events` gives `calendar_not_enabled`, `list_tasks` gives `tasks_not_enabled`; `access_keys_unchanged` (key and read_key list the same tools as before). Implement the wiring.
- [ ] Commit.

### Task 3: Per-object checks and filtered collections

**Files:** `src/tools/item.rs`, `src/tools/write.rs`, `src/tools/collections.rs`, a shared helper in `src/tools/mod.rs` (e.g. `fn check_component(caller, kind, need) -> Result<(), ToolError>`); tests in `tests/levels.rs`.

**Interfaces:**
- Consumes: `Caller`, `Scope`, error variants (Task 2).
- Produces: `get_item`, `delete_item`, `update_event`, `update_task`, `list_collections` take the `Caller`.

- [ ] Tests first (integration, against Stalwart): create one event and one task with the write key, then:
  - `tasks_key_cannot_read_an_event` (`get_item` and `get_item raw` → `calendar_not_enabled`, no summary in the error);
  - `tasks_key_cannot_delete_an_event` (→ `calendar_not_enabled`; event still there via the write key);
  - `calendar_key_cannot_read_or_delete_a_task` (→ `tasks_not_enabled`; task still there);
  - `update_task_on_an_event_is_refused` and `update_event_on_a_task_is_refused` (→ `invalid_argument`; item unchanged) with the full write key;
  - `read_side_cannot_delete` (key with calendar write, tasks read: `delete_item` on a task → `read_only_key`);
  - `collections_are_filtered` (tasks_key sees task-holding collections, the mixed default calendar with `components` only tasks; calendar_key sees no tasks-only collection);
  - `refused_delete_gives_the_count_back` (deletes_per_day 1: a refused cross-side delete does not use it up).
  Run → fail.
- [ ] Implement: read the stored object (already fetched for etag/guards), determine its component (VEVENT or VTODO master), check before returning or writing.
- [ ] Commit.

### Task 4: Docs and closing checks

- [ ] README: level table with calendar and tasks rows; key examples (`--tasks write` for a task agent); one sentence that the app password cannot separate events from tasks, so the server enforces it; error list gains the two codes if the README lists codes.
- [ ] `docs/stalwart-notes.md`: one line that `davCal*` permissions cover VEVENT and VTODO alike (provenance as the notes use).
- [ ] fmt, clippy, full `cargo test` twice; leak check over the branch.
