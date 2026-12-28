# Design

This page explains why stalwart-mcp works the way it does, for people who
want to change it. How to use it is in the [README](../README.md); the
Stalwart behaviour it relies on, with how each point was verified, is in
[stalwart-notes.md](stalwart-notes.md).

## Goals and principles

- **One Stalwart account, many agents.** Each client gets its own key and its
  own permissions; the server enforces them.
- **Safe to put on the internet.** Agents read text written by strangers, so
  the design assumes an agent can be steered by what it reads. Protection
  comes from what a key may do, not from filtering content.
- **Never lose data the server does not understand.** Calendars are edited by
  phones and desktop apps too; their alarms, attachments and private
  properties must survive every edit.
- **Nothing happens behind the user's back.** No invitation or reply goes out
  as a side effect, and no mail is sent without a fail-closed path.
- **Stateless.** No database, no files written, no user data kept between
  calls. What the process holds in memory is counters and keys: the daily
  write, delete and send counts, the one-send-at-a-time lock, the key that
  signs confirmation forms, and the pause after a rejected login. All of it
  resets on restart, and the server is meant to run as one instance.
- **Results sized for agents.** Every field costs an agent context; results
  are as short as they can be while still complete, and say when they are
  not.
- **Follow Stalwart closely.** The server is tested against a pinned Stalwart
  release and upgraded with it.

## Architecture

```
MCP client (claude.ai, Claude Code, …)
   │  HTTPS, API key in a header
TLS reverse proxy
   │  HTTP
stalwart-mcp   key check, Host/Origin check, per-key levels and limits
   │  HTTPS, Basic auth with an app password
Stalwart       CalDAV (calendars, tasks)   CardDAV (contacts)   JMAP (mail)
```

One Rust binary built on [rmcp](https://github.com/modelcontextprotocol/rust-sdk)
(stateless Streamable HTTP, MCP 2026-07-28 and older), axum and reqwest.
Tasks are only reachable over CalDAV in Stalwart, so calendars and tasks use
CalDAV, contacts use CardDAV (see [Contacts](#contacts)) and mail uses JMAP. All
clients are built on one transport, with limits on the requests in flight: 2
for CalDAV and CardDAV together and 1 for JMAP, so at most 3 (Stalwart allows
4 per account, shared with the user's other devices). The transport also
retries when Stalwart is busy, caps responses at 32 MiB, follows redirects
only to Stalwart's own origin, and holds the login pause, which the clients
share.

## Access

- **Sign-in.** Clients send a static API key; the server stores only its
  SHA-256 hash. OAuth was considered and left out: for a self-hosted server
  with a handful of clients it adds a token store and a consent flow without
  making a key holder less powerful. claude.ai supports static headers for
  custom connectors.
- **The app password.** The server logs in to Stalwart with an app password
  whose permissions are replaced by the short list its tools need, never
  with the account password. Without `calendarSchedulingSend` it cannot send
  invitations, whatever the server does.
- **Levels.** A key has a calendar, a tasks, a contacts and a mail level. Stalwart's
  permissions cannot separate events from tasks, so the server checks each
  key's level per tool and again per stored item, before it returns or
  changes anything. An item of a kind the key may not see is `not_found`,
  exactly like a missing one, and the level check comes before the etag
  check, so a key learns nothing about items outside its levels.
- **Failed logins.** Stalwart bans an address after 100 failed logins a day.
  After Stalwart rejects the app password, the server stops calling it for 30
  minutes and then lets exactly one request probe, so a wrong or expired
  password costs a few failed logins a day, not a ban.

## Calendars and tasks

- **Edits splice lines.** An update changes only the iCalendar lines it
  means to change and leaves every other byte as stored. Re-serialising a
  parsed object was ruled out: the crates.io `calcard` writer rewrites URI
  values and inline attachments (Stalwart's own in-tree `calcard` is under a
  different licence and was not taken). A preservation guard compares the
  result with the original and refuses the write if anything outside the
  intended lines changed.
- **No lost edits.** Every update and delete sends the etag the agent read
  (`If-Match`); a change made meanwhile on another device gives `conflict`.
  Creates use `If-None-Match: *`, so they never overwrite.
- **Brakes.** Items with attendees are read-only, so no invitation, update or
  cancellation goes out. Changing or deleting a whole recurring series needs
  `whole_series: true`, and a series with moved or removed occurrences is not
  retimed. Single-occurrence edits are left out: shifting or dropping
  exceptions made on a phone is easy to get wrong.
- **Recurrence** is expanded by the server (Stalwart's own expansion returns
  all-day and floating times in UTC), with caps so a hostile series cannot
  exhaust memory.
- **Deletes are permanent.** Stalwart without its Enterprise archive keeps no
  copy. An in-memory undo was built and removed: it would have held user
  data, vanished on restart and failed across instances.

## Contacts

- **CardDAV, not JMAP.** A first version used JMAP. For every change Stalwart
  then turns the whole vCard into a JSContact card and back, and version 1.3
  loses data on the way: a new note could delete a labelled organisation, a
  new label the phone number it was for, and the call reported success. JMAP
  also has no etag for one contact, and its condition on a state let 2 to 3 of
  100 simultaneous changes from a phone get lost. Over CardDAV a contact is
  what an event is: a text with an etag, stored as it is sent.
- **Edits are line by line**, as for events. A change replaces, adds or
  removes the lines of the fields it names. Before anything is sent, the
  server checks that every other line is there byte for byte and that a
  parser reads them all; otherwise the write is refused.
- **Nothing is kept between calls.** The id is the path and the etag is
  Stalwart's. A change is sent with `If-Match`, a new contact with
  `If-None-Match: *`.
- **What was read can be given back.** A value is compared with what
  `get_contact` shows before any rule for new text applies, so an entry
  another app wrote oddly never blocks a change. What is not shown in full (a
  long note, more than 20 entries) is not replaced.
- **The name written out follows its parts.** `Lovelace, Ada` becomes
  `Byron, Ada` with a new surname. A name that does not hold the old part
  stays as it is.
- **Search runs here.** Stalwart's own misses most of what it should find. The
  server reads the contacts for each search, without photos, and matches
  parts of words, and phone numbers in any notation. `incomplete` says when
  it did not reach all of them.
- **What is not shown is named.** `other_fields` lists what a contact also
  holds, such as a photo.

## Mail

- **Read path.** Search runs on the server; lists carry short previews;
  bodies are plain text, with HTML converted by a browser-like tokenizer that
  drops what a reader cannot see (hidden elements, CSS tricks) and characters
  a reader cannot see (zero-width, bidirectional and tag characters). Junk is
  left out of searches unless asked for. Results with other people's text
  start with `content_warning`. None of this is a guarantee; it lowers what
  an injected instruction can hide.
- **Sender authentication is not reported.** Parsing `Authentication-Results`
  was built and removed: a local account or an imported message can carry a
  forged header that Stalwart does not replace, so the result could not be
  trusted.
- **Drafts and sending.** Drafts are written only into Drafts, and only
  drafts are destroyed. `send_draft` is fail-closed: it needs the key's `send`
  level, a configured recipient allowlist covering to, cc and bcc, room in a
  daily cap, and a draft that passes the same rules `create_draft` enforces,
  including a header allowlist and plain text only, so what is sent is what a
  reviewer could read. It builds the SMTP envelope from the checked list and
  sends one message at a time.
- **Confirmation.** Where the client can show MCP forms, `send_draft` first
  returns a form for the person; the mail goes out only on an explicit yes for
  the same draft within 10 minutes. The form's state is signed with a key
  generated at start and is good for one attempt, so the server stays
  stateless. Clients without forms send on their own approval of the call.
- **One key that reads and sends** is allowed. An earlier version split
  reading and sending across keys; with the allowlist and the confirmation
  form, the separate send key became an option the user can still choose,
  not a requirement.

## Results

Ids are short plain text: a collection is its path segment (`default`), an
item is `<collection>/<name>` with the `.ics` left off (`default/dentist`).
Names of another form are written whole after a `~`. The mapping is
reversible, so the server needs no lookup table, and every id is checked as
strictly as a path (inside the account's calendar home, no dot segments). New
items get twelve random letters and digits as their name.

Every result is shaped to cost an agent few tokens: no null or empty fields,
short list rows with full single-item reads, a recurring event's details
once rather than per occurrence, short write results that name what was set or
changed, and `truncated` and `total` as the signs of completeness. Shape
changes are measured with the evaluation suite (tokens and calls per task)
before they are kept.

## What was left out, and why

| Idea | Why not |
| --- | --- |
| OAuth sign-in | Little gain for a self-hosted server; static keys are supported by claude.ai |
| IP allow-list, request rate limit per key | The proxy's job; a per-minute limit bounded nothing Stalwart did not already bound. A daily write budget bounds what matters: overwrites |
| Batch writes | One approval would cover many overwrites or deletions, undercutting "ask before each use" and multiplying what an injected instruction can do |
| Undo of deletes | Needs user data in memory; lost on restart |
| Retry-safe draft creation | Needed a lookup chain (derived Message-ID, HMAC, search windows) for a harmless duplicate |
| Sender authentication results | Cannot be trusted for local or imported mail |
| `update_draft` | One more tool on every turn's descriptions for a rare flow; delete and create do the same |
| Contact groups, photos, address books | Rare for an agent, and each would be a tool or a field on every turn |
| Attendees and invitations | Changing them sends mail; read-only is the safe default |

## Testing

- **Against a real Stalwart.** Integration tests start a pinned Stalwart in
  Docker, bootstrap an account and app passwords, and drive every tool over
  MCP. There is no mocked Stalwart, except small stand-ins for cases a real
  server cannot be made to produce (a rejected submission, an oversized
  answer).
- **Safety rules have tests that fail without them**: guards, levels, the
  send path, the login pause and the CalDAV client's own checks.
- **Evaluations.** An ignored test runs realistic tasks with Claude Code
  against seeded data and checks the resulting state, measuring success,
  tool calls and tokens. It is how result shapes and descriptions are
  tuned (`evals/baseline.md` holds the last run).
