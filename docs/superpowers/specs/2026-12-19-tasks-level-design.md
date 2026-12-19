# stalwart-mcp: tasks as their own key level — design

Date: 2026-12-19. Status: agreed with the user in chat ("Yea let's start
this work"); the details below are the maintainer's calls.

## Intent

A key's calendar level today covers events and tasks together (`access =
"read"|"write"`). The user runs GTD and wants agents that manage task lists
without touching the calendar, or the other way round. Tasks are mostly
self-written; calendars carry other people's invitations, so a tasks-only key
also reads far less untrusted text.

## Decisions

- **Levels per key:** `calendar = "none"|"read"|"write"` and
  `tasks = "none"|"read"|"write"`, next to `mail`. `access = "read"|"write"`
  stays as a shorthand that sets both; an explicit `calendar` or `tasks`
  overrides it for that side. Without `access`, an absent `calendar` or
  `tasks` is `none`. A key that grants nothing (calendar, tasks and mail all
  `none`) is a configuration error. Existing configurations with `access`
  behave exactly as before.
- **Mail-only keys become possible** (`calendar` and `tasks` `none`): before,
  every key had at least calendar read.
- **Tools:**
  - `list_events`, `create_event`, `update_event` need the calendar level
    (`read` / `write`);
  - `list_tasks`, `create_task`, `update_task` need the tasks level;
  - `list_collections` and `get_item` need `read` on either side;
    `delete_item` needs `write` on either side;
  - mail tools depend on the mail level only (no calendar level needed any
    more).
- **Per-object checks.** RFC 4791 allows one component type per calendar
  object resource (VTIMEZONE aside), so an item is an event or a task.
  `get_item` (also with `raw`), `delete_item`, `update_event` and
  `update_task` read the stored object and refuse when the key's level for
  that component is missing (`calendar_not_enabled` / `tasks_not_enabled`)
  or only `read` for a write (`read_only_key`) — before returning or
  changing anything. `update_event` on a task id and `update_task` on an
  event id are refused (`invalid_argument`), whatever the key's levels.
- **`list_collections`** shows only collections holding a component the key
  may read, and in `components` only those components. A mixed default
  calendar appears for a tasks-only key with `components: ["tasks"]`.
- **Errors:** two new codes, `calendar_not_enabled` and `tasks_not_enabled`,
  shaped like `mail_not_enabled`; both count as "changed nothing" (a
  reserved deletion is given back).
- **`keygen`:** `--calendar` and `--tasks` (`none|read|write`), `--access`
  kept as the shorthand; it prints resolved `calendar` and `tasks` lines
  (omitting `none`) and refuses a key that grants nothing.
- **Enforcement is the server's.** The Stalwart app password's `davCal*`
  permissions cover events and tasks alike; the README says so.

## Non-goals

Per-collection keys; separate app passwords per level; changing the mail
levels.

## Left to the builder

Type and field names; where the per-object check lives (shared helper);
test fixtures. Each deviation is ledgered as a ruling.
