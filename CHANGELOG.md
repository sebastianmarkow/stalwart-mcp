# Changelog

All notable changes to stalwart-mcp are written down here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project
follows [Semantic Versioning](https://semver.org/spec/v2.0.0.html). Before
1.0.0 a minor version may change what the tools return; such changes are
listed under "Breaking changes".

## [0.2.0] - 2026-12-21

Built from an agent's report on using 0.1.0 through claude.ai against a real
deployment. The aim is fewer tokens and fewer round trips per task, with every
guard as it was.

### Breaking changes

Tool results changed shape. The tools' parameters, the error codes, the
refusal reasons and the configuration did not, except where a line says so.

- **`delete_item` no longer returns the deleted text.** The `ical` field is
  gone; the result is `{deleted, kind, summary, start | due}`, after a
  `content_warning` when it has a summary. A deletion is
  permanent and the server keeps no copy. To keep the text, read the item
  with `get_item` and `raw: true` before deleting it.
- **Unset fields are left out of every result.** A field that was `null`,
  `""`, `[]` or `{}` is now absent: treat an absent field as unset. Booleans
  and numbers are always there, and the list of a list tool (`events`,
  `tasks`, `emails`, `mailboxes`, `collections`) is there even when empty.
- **`all_day` is present only when true**, in `list_events`, `list_tasks`,
  `get_item` and the write results. Treat an absent `all_day` as false.
- **`get_item` always returns `truncated`** (it was there only with
  `raw: true`). It is true when the description was cut or the raw text
  asked for was too large to return.
- **Write results are short.** `create_event`, `update_event`, `create_task`
  and `update_task` return `content_warning`, `id`, `etag` and the core
  fields as stored (events: `summary`, `start`, `end`, `all_day`,
  `time_zone`; tasks: `summary`, `due`, `status`). `kind`, `collection_id`,
  `collection_name`, `description`, `location`, the recurrence fields,
  `alarms` and the attendee fields are no longer in them: read the item with
  `get_item` when you need those. The updates add `changed`.
- **`list_events` lists a repeated event's details once.** An event with one
  row in the result still has all its fields in that row. An event with
  several rows (the occurrences of a series) has `id`, `start`, `end`,
  `summary`, and `all_day` and `time_zone` where set, in each row; read its
  `collection_id`, `etag`, `recurrence_rule`, `recurring` and
  `has_attendees` from `items[id]`. Its `location`, `status` and
  `description` are in `items[id]` when every occurrence in the result has
  the same; where occurrences differ (one was moved to another room, or
  changed to have no location), each row carries its own and `items[id]`
  has none, so look in the row first. `has_attendees` is said once for the
  stored event with all its occurrences, not per occurrence. The field
  `recurring` is present only when true.
- **`create_draft` no longer echoes the draft.** It returns
  `content_warning`, `id`, `from`, `to`, `cc`, `bcc` and `subject`. The body,
  `thread_id`, `mailbox_ids`, `mailbox_role`, the dates, flags and
  attachments are no longer in it: read the draft with `get_email` when you
  need those.
- **`update_email` returns `id` and `changed`.** `mailbox_ids`, `unread` and
  `flagged` are no longer in it: read the message with `get_email` when you
  need its state.
- **`get_thread` leaves out quoted history.** The body of a message other
  than the oldest one shown no longer includes the quoted block at its end
  (the last lines that start with `>`, and the attribution line above
  them), when that block quotes an earlier message of the same result: its
  first quoted line occurs in an earlier body shown. Such a message has
  `quoted_trimmed: true`. A block that quotes something else, such as
  figures copied from a letter or an error message, is the message's own
  content and stays. Read a message with `get_email` for its whole body.

### Upgrading from 0.1.0

Nothing changes in the configuration, the keys, the app password's
permissions or the command line: replace the binary or the image and restart.
What has to change is on the client side, where something reads the results:
a prompt, a script or a test that relied on a field listed above.

### Added

- `list_tasks` takes `due_after` (inclusive) next to `due_before`
  (exclusive), so the tasks due in a range come from one call. A task due
  on a date, not at a time, counts for `due_after` until that day ends, and
  for `due_before` from the start of that day, as in 0.1.0.
- `list_events` returns `total`: the occurrences in the range before the
  limit or the size of a result cut them.
- `list_events` says how many alarms an event has (`alarm_count`).
- `update_event` and `update_task` return `changed`: the names of the tool's
  fields whose stored value is another after the call. `update_email` does
  the same for `unread`, `flagged` and the move.
- A task whose due date (or, without one, its start) is a date and not a time
  has `all_day: true`.
- The server's instructions say that a field a result leaves out is unset.
- `CHANGELOG.md` and `SECURITY.md`.

### Changed

- The description of `delete_item` says that a deletion is permanent and how
  to keep the item's text first. The deletion is still refused for an item
  with attendees, for a series without `whole_series: true`, for a stale
  etag, and for an item too large to be read back first.
- The descriptions of `list_events` and `get_thread` say what their results
  hold now, and the `description` parameters of `update_event` and
  `update_task` say that an item a list shows without a description has
  none. The tool list a client reads on every turn grew by a few hundred
  characters.
- Evaluations: four more tasks (a deletion, the tasks due in the next seven
  days, a week with recurring events, the dates of a series), a check of
  `mail-invoice-amount` that no longer fails a right answer for naming other
  months next to it, and a new baseline in `evals/baseline.md`.

### Fixed

- A result no longer spends its room on fields that say nothing: a plain task
  from `get_item` went from 21 fields to 7.

## [0.1.0] - 2026-12-21

The first release: an MCP server for one account on a Stalwart 1.3.1 server.

### Added

- **Calendars and tasks over CalDAV:** `list_collections`, `list_events`
  (recurring events expanded into occurrences), `list_tasks`, `get_item`,
  `create_event`, `update_event`, `create_task`, `update_task` and
  `delete_item`.
- **Mail over JMAP:** `list_mailboxes`, `search_emails`, `get_email` and
  `get_thread` to read; `create_draft`, `delete_draft` and `update_email`
  (read or unread, flag, move, trash) to organise; `send_draft` to send.
- **Keys with levels.** One key per client, stored as a SHA-256 hash, with a
  level each for the calendar, for tasks and for mail (`read`, `write`, and
  `send` for mail). The server enforces the levels itself, per tool and per
  stored item; `keygen` makes a key and its configuration entry.
- **Guards on changes.** Updates and deletes need the etag of the read they
  are based on. An edit replaces only the lines it changes, and a check
  refuses the write if anything else in the stored item would differ. Items
  with attendees are never changed or deleted, and a whole series is moved or
  deleted only with `whole_series: true`.
- **Fail-closed sending.** `send_draft` needs the `send` level, an allowlist
  of recipients, a draft from the account's own address that passes the
  validator (an allowlist of headers, one plain-text body, no characters a
  reader cannot see), and a place under the daily cap. One message is sent at
  a time.
- **Send confirmation.** Where the client can show a form (MCP elicitation on
  specification 2026-07-28), a person confirms each send; there is no setting
  that switches this off.
- **Untrusted content is marked and reduced.** Results that hold text other
  people wrote start with a `content_warning`; HTML mail is reduced to the
  text a reader sees; invisible characters are left out; Junk is searched
  only when it is named.
- **Limits.** Writes and deletes per key and day, a size budget for every
  tool result, and bounds on what is read from Stalwart.
- **The auth latch.** After Stalwart rejects the app password the server
  stops calling it for 30 minutes, so it cannot get the address banned.
- **Content-free logs.** One usage line per tool call, as text or JSON,
  without argument values, ids, addresses, subjects or bodies.
- **Transport.** Stateless Streamable HTTP on MCP specification 2026-07-28
  and the older versions, behind a TLS proxy; a Docker image for
  `linux/amd64` with a build provenance attestation.
- **Evaluations.** 30 tasks run by headless Claude Code against a Stalwart in
  Docker, with a baseline in `evals/baseline.md`.

[0.2.0]: https://github.com/sebastianmarkow/stalwart-mcp/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/sebastianmarkow/stalwart-mcp/releases/tag/v0.1.0
