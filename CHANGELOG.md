# Changelog

All notable changes to stalwart-mcp are written down here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project
follows [Semantic Versioning](https://semver.org/spec/v2.0.0.html). Before
1.0.0 a minor version may change what the tools return; such changes are
listed under "Breaking changes".

## [0.6.1] - 2026-12-30

Long results reach the model whole in Claude Code, and errors about arguments
name the argument.

### Upgrading from 0.6.0

Replace the binary or the image and restart. Nothing else changes: the tools,
their arguments, configuration, keys, ids and the app password's permissions
stay as they are. A client that is connected sees the new instructions and tool
list when it connects again.

### Changed

- **Claude Code shows long results whole.** It keeps a result over 50,000
  characters in a file and shows the model the first 2 KB, unless the tool says
  that its results may be longer. The tools that read now say so in their
  `_meta`, up to the 100,000 characters a result may have. Such a result takes
  its place in the conversation: ask for less with `limit` or a filter.
- **An error about an argument names it**: `limit: invalid type: string "x",
  expected u32`, and in a list with its place, `to[1].email: …`.
- **The server's instructions begin with what the tools are for**, for clients
  that load tools only when they are needed. Tasks were not mentioned.
- **A call to a tool that does not exist is the JSON-RPC error `-32602`**, as the
  specification has it, no longer a tool result with `isError`. A tool the key
  may not use is still `not_permitted`.

### Fixed

- **`tools/list` refuses a cursor it never gave** with `-32602`. It was ignored,
  and the client got the first page again.

## [0.6.0] - 2026-12-30

The mail tools after a model used them through claude.ai: fewer calls for
everyday questions, and results and errors that say what they mean.

### Breaking changes

- **`mailbox_id` of `search_emails` is now `mailbox`, and `organize_email` has
  one `move_to` in place of `move_to_mailbox_id` and `move_to_trash`.** Both
  take a role (`inbox`, `archive`, `sent`, `drafts`, `trash`, `junk`) or an id,
  so the newest mail of the inbox takes one call instead of two. These words
  always mean the role, also when a mailbox has one as its id. A role the
  account has no mailbox for is `invalid_argument`; a name does not name a
  mailbox, and none is created. The rules for a move are the same: nothing
  goes into Drafts, and Trash and Junk count as deletions. `changed` says
  `move_to`. Migration: agents read the new names from the tool list; in
  scripts and approval rules, rename `mailbox_id` to `mailbox` and
  `move_to_mailbox_id` to `move_to`, and write `move_to: "trash"` for
  `move_to_trash: true`.
- **A row of `search_emails` has `mailboxes` in place of `mailbox_ids`**: the
  role of each mailbox the message is in, so mail from the trash, which a search
  covers as before, can be told from the rest. A mailbox without one of the six
  roles is named by its id, and `mailbox_names` above the rows has its name.
  `get_email` and `get_thread` still return `mailbox_ids`. Migration: read
  `mailboxes`; to have ids for roles, look them up with `list_mailboxes`.
- **`received_at` is a local time.** `search_emails`, `get_email` and
  `get_thread` return it with the offset of `default_timezone`
  (`2026-11-02T15:00:00+01:00`, before `2026-11-02T14:00:00Z`) and name the zone
  once at the top, as `time_zone`, like `list_events`. `sent_at` stays as the
  sender wrote it. Migration: parse it as RFC 3339, and compare instants, not
  text: in the hour that the end of summer time repeats, local times are out of
  order as text.

### Upgrading from 0.5.0

Replace the binary or the image and restart. Configuration, keys, ids and the
app password's permissions stay as they are. The tools keep their names, but
`search_emails` and `organize_email` take other arguments. A client that still
has the old tool list gets `invalid_argument` for the old ones, and nothing is
changed; let it read the list again.

### Added

- **A row of `search_emails` has `reply_to` when answers go elsewhere**: when
  `Reply-To` names other addresses than `From`, as with a contact form or a
  forged sender. The difference is seen without reading the message.
- **`search_emails` takes `preview: false`** for a list without the start of
  each text. Nothing of the bodies is asked of Stalwart then.

### Changed

- **`not_found` says which argument it is about** and where to get an id for it:
  "id: no such conversation; take a thread_id from search_emails or get_email,
  not the id of a message". So does `invalid_argument` for text that has not the
  form of an id. An item the key may not see gets the same words as one that does
  not exist, as before.

### Fixed

- **`search_emails` says how words match.** Stalwart matches whole words, in any
  order, and nothing said so: `sket` finds no "Sketch", while `sket*` does.
  The description of `text` also named attachment names, which are not
  searched; the content of text attachments is. An address given as `from` or
  `to` matches by its words, not as a whole, and the description says so.
- **Words of an HTML message no longer run together.** Table cells, list items
  and other blocks lost what separates them ("AB-4711DOCUMENT NO."), and so did
  the first word of a line when it was a link or bold ("Robinleft a comment").
  A block now starts on a new line and a cell after a space. A word that is
  styled in the middle stays whole, and what is hidden stays hidden.
- **A search leaves out the Junk mailbox there is.** One that was made anew, or
  got its role, less than a minute ago was still searched by default.
- **A new event, task or draft that is deleted before the call has read it back
  is an `upstream_error`**, no longer `not_found`: it was created, and counts as
  a write.

## [0.5.0] - 2026-12-28

Contacts: an agent can look up, create, change and delete the contacts of the
account. A key has no access to them until its configuration says so.

### Upgrading from 0.4.0

Replace the binary or the image and restart. Configuration, keys, ids and the
app password's permissions stay as they are. Two changes below reach existing
setups: the hints of some tools, and what happens when a client disconnects.

To use contacts, give a key `contacts = "read"` or `"write"`, and the app
password the permissions listed in
[docs/security.md](docs/security.md#stalwart-permissions).

### Added

- **Five tools for contacts**: `search_contacts`, `get_contact`,
  `create_contact`, `update_contact` and `delete_contact`, over CardDAV.
  - A change rewrites only the lines of the fields it names. Photos, labels of
    your own and an app's own fields stay byte for byte, which is checked
    before anything is sent.
  - Changes and deletions need the `etag` of a read. An edit made on a phone
    in the meantime is a `conflict` and is not overwritten.
  - A search finds parts of words, letters with accents however they are
    stored, and phone numbers in any notation. With more than 2,000 contacts
    in an address book it does not see all of them, and says `incomplete`.
  - Contact groups are shown and not changed. Photos, nicknames, links, the
    middle name, prefix and suffix cannot be set.
  - Tested with Stalwart 1.3.2 and 1.4.0. How a real phone shows a changed
    contact was not tested.
- A level for contacts per key, `contacts = "none"` (the default), `"read"` or
  `"write"`, and `keygen --contacts`. The daily limits count changes and
  deletions of contacts with the others.

### Changed

- **The hints of seven tools say what the tool does.** Clients use them to
  decide when to ask you first, so one may ask more or less often than before.
  `list_events`, `list_tasks` and `get_item` are marked as returning text by
  other people (`openWorldHint`), since invitations and shared calendars hold
  such text. `list_mailboxes`, `create_draft`, `delete_draft` and
  `organize_email` no longer are, since they work on the account alone.
  `delete_draft` is also marked as safe to repeat.
- **A call stops when its client disconnects**, for clients that speak MCP
  2026-07-28, which asks for it. Before, a message whose client had gone was
  still sent. A call that has begun a change is finished. A stopped one has the
  outcome `cancelled` in the log and does not count toward the daily limits.

## [0.4.0] - 2026-12-22

Fixes from a review of the whole project. Most of them concern results that
left something out without saying so. The tools, their parameters and the
shape of their results are the same as in 0.3.0.

### Breaking changes

- **The same `sha256` in two `[[keys]]` entries is a configuration error**,
  and the server does not start. Until now only the last of the two counted:
  its access levels applied, and its name was logged.
  Migration: run `keygen` once for each client.

### Upgrading from 0.3.0

Replace the binary or the image and restart. Ids, tool names, the app
password's permissions and the command line did not change.

### Changed

- `update_task` reads a `due` or `start` without an offset in the server's
  time zone, as `create_task` and the filters of `list_tasks` do. It used the
  zone the task is stored in, which no result names: for a task that an app
  had stored in UTC, "10:00" became 10:00 UTC. The task keeps the zone it is
  stored in, and the field descriptions now say how a time is read.
- `create_event` and `update_event` store the `UNTIL` of a rule in the form
  the standard asks for: a date for an all-day event, else UTC. A date given
  for a timed event includes that whole day. An `UNTIL` before the start of
  the event is `invalid_argument`; such an event was stored and then never
  listed.
- A series that is moved keeps its last day. Moved to a later time of day, it
  could lose its last occurrence.
- `list_events` says `truncated: true` when a series has a rule it cannot
  expand. That was only in the log.

### Fixed

- **Mail made with MJML was read as empty.** Many newsletters and shop mails
  put their text in elements with `font-size:0px` and give each text a size of
  its own; all of it was taken for hidden. Such text is now read where a
  browser shows it. What stays hidden is described in
  [docs/stalwart-notes.md](docs/stalwart-notes.md#text-a-reader-cannot-see).
- Hidden text is recognised in two more cases: a font size of zero given
  through the `font` shorthand (`font:0/0 a`), and a hiding declaration
  followed by one a browser ignores as invalid (`font-size:0;font-size:12.px`).
- **Recurring events with an end date** could miss their last occurrence in
  time zones east of UTC and show one too many west of it.
- **Recurring events stored in UTC** were listed at the wrong time, off by the
  offset of the server's time zone, and their moved or removed occurrences
  were not applied.
- **Completed tasks could hide open ones.** With more tasks in a collection
  than Stalwart returns for one query (2,000 by default), an open task could
  be missing from `list_tasks`. It now asks Stalwart for tasks by status.
- 256 connections opened without a key could make the server unreachable for
  everyone else: idle ones over HTTP/2, or ones sending requests without a key
  over either version. A connection without a request that has a valid key is
  now closed after 10 seconds, and cut off 10 seconds later if the client does
  not go along.
- An HTTP/2 connection whose first bytes arrived in pieces could be answered
  with `400`.
- With no file descriptors left, the server used a full CPU core and wrote
  tens of thousands of log lines a second. It now waits a second between
  attempts.
- `create_event` and `create_task` say so when no collection can hold the new
  item. The message asked for a `collection_id` from an empty list.
- Two links in `SECURITY.md` led nowhere.

## [0.3.0] - 2026-12-21

Built from a second report by an agent using 0.2.0 through claude.ai. The aim
is ids an agent can read and carry cheaply, and results that say once what
they used to say per row, with every guard as it was.

### Breaking changes

- **Ids of events, tasks and collections are short and in plain text.** A
  collection's id is its path segment (`default`), an item's id is
  `<collection>/<name>`: the name it is stored under, without `.ics`
  (`default/dentist`). A name of another form is written whole after a `~`
  (`default/~dentist.vcs`). The ids of 0.2.0 (base64url of the path) are no
  longer accepted: as an item they answer `invalid_argument`, as a collection
  `not_found`. Mail ids are Stalwart's own and did not change. An id has one
  spelling: a character Stalwart encodes in a name (a space, `%`, anything
  outside ASCII) stays encoded as Stalwart writes it (`default/caf%C3%A9`),
  and any other spelling, such as `%61` for `a`, is `invalid_argument`, as
  is an id over 1,024 bytes.
  Migration: drop any id kept from 0.2.0 and read it again with
  `list_collections`, `list_events` or `list_tasks`. If
  `default_event_collection` or `default_task_collection` in the
  configuration is an id, set it to the new id or to the display name.
- **`update_email` is now `organize_email`.** The parameters, the result, the
  level (`mail = "write"`) and the daily counts are the same; the name says
  that the tool marks, flags and moves mail and does not edit it. A call to
  `update_email` answers `invalid_argument` (unknown tool).
  Migration: use the new name wherever a prompt, a permission list or a
  script names the tool (in Claude Code, `mcp__<server>__organize_email`).
  A client that reads the tool list on connecting needs nothing else.

- **A row of `list_events` has `time_zone` only when its zone is another than
  the server's**, which the result names once at its top. `start` and `end`
  carry their offsets as before.
  Migration: where you read a row's `time_zone`, fall back to the one at the
  top of the result.

### Upgrading from 0.2.0

Replace the binary or the image and restart. Nothing changes in the keys, the
app password's permissions or the command line. In the configuration, only a
default collection given as an id needs the new id (see above). Clients read
ids and tool names from the server, so a conversation started after the
upgrade works as before; one that holds ids from before has to list again.

### Added

- `create_event` and `create_task` return `set`: the names of the tool's
  fields the new item has, read from what is stored. A field left to its
  default (`end`, `time_zone`) is named; one the call gave that was not
  stored (an empty text, the zone of an all-day event) is not. No value is
  added to the result.
- `list_events` and `list_tasks` name the server's time zone once, as
  `time_zone` at the top of the result.
- A test with four keys of different levels calling one server at the same
  time (`tests/multi_agent.rs`): reads, writes to shared items, drafts and a
  send. Two writers of one item give one success and one `conflict`, and
  calls fired at once past a daily limit go through exactly up to it.
- `cargo test --test evals list_sizes -- --ignored --nocapture` prints the
  size of typical list results on the evaluation data.

### Changed

- New events and tasks are stored under twelve random letters and digits
  (71 bits) in place of 32 hex digits. A name that is taken is still never
  written over; the create now tries one other name before it fails. If the
  name is taken by the item this very create stored (Stalwart stored it and
  its answer was lost), that item is the result and no second one is made.
- `default_event_collection` and `default_task_collection` are matched as an
  id first and as a display name second, so a collection named like another
  one's id is no longer chosen in its place.
- With the shorter ids and the zone named once, a `list_events` result on
  the evaluation calendar is 16 % (one day) to 29 % (a quarter) smaller than
  in 0.2.0, and a `list_tasks` result 17 % smaller, for items the server
  named itself.
- The row shape of `list_events` stays: an event listed once has its fields
  in its row, and only an event listed several times has them in `items`.
  Putting every event's fields in `items` was measured and is 10 % larger
  for a day and 11 % for a week.
- The integration tests run against Stalwart 1.3.2 by default, pinned by
  digest; 1.3.1 stays testable with `STALWART_IMAGE`.

### Not added

- **No `update_draft`.** A draft is changed by `delete_draft` and
  `create_draft`. One more tool would cost every agent its description on
  every turn, for a rare case.
- **No batch writes.** One approval would cover many changes, deletions or
  sends, which undoes "ask before each use" and multiplies what an injected
  instruction can do with one call.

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

[0.6.1]: https://github.com/sebastianmarkow/stalwart-mcp/compare/v0.6.0...v0.6.1
[0.6.0]: https://github.com/sebastianmarkow/stalwart-mcp/compare/v0.5.0...v0.6.0
[0.5.0]: https://github.com/sebastianmarkow/stalwart-mcp/compare/v0.4.0...v0.5.0
[0.4.0]: https://github.com/sebastianmarkow/stalwart-mcp/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/sebastianmarkow/stalwart-mcp/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/sebastianmarkow/stalwart-mcp/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/sebastianmarkow/stalwart-mcp/releases/tag/v0.1.0
