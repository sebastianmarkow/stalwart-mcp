# stalwart-mcp v1: design

Date: 2026-12-17. Status: draft for approval.

Statements about Stalwart are marked **read** (seen in the Stalwart source or
changelog at v1.3.1), **docs** (claude.ai or MCP documentation) or **untested**
(to be confirmed against a running 1.3.1 in iteration 1).

## 1. Intent

The user wants Claude (on claude.ai) and their other agents to read and manage
calendar events and tasks on a Stalwart mail server: list, read, create, edit,
delete. Today no agent can touch those calendars.

stalwart-mcp is a small MCP server that sits between MCP clients and one
Stalwart account. It closely follows Stalwart: it is tested against a pinned
Stalwart release (1.3.1 now) and is upgraded together with it. Email may come
later, which is why it is named after Stalwart and not after calendars.

### Goals

- claude.ai can use it as a custom connector; Claude Code and other MCP clients
  can use it the same way.
- Events and tasks: list, read, create, update, delete.
- Safe to expose on the public internet.
- Every tool is covered by integration tests against a fresh Stalwart 1.3.1
  container. No mocked Stalwart.

### Non-goals (v1)

- Email, contacts, files.
- More than one Stalwart account per deployment; OAuth sign-in (see section 3,
  approach 2: a later iteration, if wanted).
- Calendars shared by other accounts; creating or deleting calendars.
- Editing a single occurrence of a recurring event (whole series only).
- Inviting people, or changing an event's attendees.
- Deploying it anywhere. The repo ships an image and an example; the user
  deploys.

### Anti-goals (failure even if it works)

- An agent emails people as a side effect (invitations, updates, cancellations)
  without anyone deciding to.
- An agent silently overwrites a change made meanwhile on a phone or laptop.
- An edit drops data the server does not understand (alarms set by Apple
  Calendar, X- properties, attendees, attachments).
- A secret (API key, Stalwart password) appears in a log, an error, a tool
  result or the repo.
- It only works against one particular installation. It must work against any
  fresh Stalwart.

### Constraints

- claude.ai connects from Anthropic's cloud over Streamable HTTP, public HTTPS
  on port 443 (**docs**: claude.com/docs/connectors/building, support article
  11175166). Tool result about 150,000 characters, 240 s per tool call (**docs**).
- claude.ai sign-in options: OAuth (CIMD, DCR, own client), an API key in a
  static header (`authorization`, `x-api-key` or `x-auth-token`), or none
  (**docs**). Keys in the URL are not allowed.
- MCP authorization spec 2025-11-25 (the latest claude.ai follows): an MCP
  server must not pass the client's token through to upstream APIs (**docs**).
- Tasks (VTODO) are reachable only over CalDAV; Stalwart has no JMAP tasks
  (**read**: capabilities in `crates/jmap-proto/src/request/capability.rs`;
  VTODO in `crates/dav-proto/src/responses/property.rs`).
- Rust, with `rmcp` (the official Rust MCP SDK).

## 2. Decisions

By the user (2026-12-17): name `stalwart-mcp`; design for a fresh Stalwart, not
for any existing installation; nothing about any particular deployment (host
names, addresses, other services running next to it) goes into the repo;
usable from claude.ai and secure; sign-in approach 1 (below).

Calls I made, open to correction, are marked *(my call)* where they appear.

## 3. Approaches considered (sign-in)

1. **API key + calendar-only Stalwart app password. Chosen by the user.**
   claude.ai sends a long random key in a header. The server holds one Stalwart
   app password limited to calendar permissions. Least security-critical code;
   a stolen server exposes one account's calendars. Costs: one account per
   deployment, the key lives until rotated by hand, no Stalwart 2FA at sign-in.
2. **The server is its own OAuth authorization server and a Stalwart OAuth
   client.** Multi-user, short-lived tokens, revocable in Stalwart's "connected
   apps". Costs: we write and own an authorization server and an encrypted store
   of every user's Stalwart refresh tokens. Possible later iteration; v1 keeps
   authentication behind one interface so it can be added without touching tools.
3. **Stalwart signs claude.ai in directly and the server forwards the token.**
   Rejected: forbidden pass-through (MCP spec); Stalwart has no token exchange
   and issues tokens only for its own host names (**read**:
   `crates/common/src/config/resource.rs`, no `token-exchange` in the source).

Protocol: CalDAV only in v1, because tasks need it and one protocol is less code.
JMAP arrives with email.

## 4. Architecture

```
claude.ai / Claude Code / agent
   │  HTTPS 443, Streamable HTTP, header with API key
reverse proxy (TLS; user's choice, example: Caddy)
   │  HTTP on loopback or a private network
stalwart-mcp  ── API key check, per-key limits, Host/Origin check, tools
   │  HTTPS, Basic auth with the app password
Stalwart  /dav/cal/…
```

One Rust binary, no database, no state on disk. Configuration from a TOML file
plus environment variables; secrets from files (paths in the config), so they
never sit in the process environment of child tools or in shell history
*(my call)*.

### Configuration

- `stalwart.url`: base URL. `https` required; `http` only with an explicit
  `allow_insecure_http = true` for the test container.
- `stalwart.username`, `stalwart.password_file`: the app password.
- `keys`: a list of named clients, each with a SHA-256 hash of its key and an
  access level `read` or `write` *(my call: lets the user give an exploring
  agent a read-only key; read keys only see the read tools)*. A CLI subcommand
  generates a key (32 random bytes, printed once) and its hash.
- `allowed_hosts`, `allowed_origins`: the public host names and browser
  origins accepted (DNS rebinding protection; loopback always allowed,
  requests without `Origin` allowed).
- `limits`: per key, `calls_per_minute` (default 120) and `deletes_per_day`
  (default 50); `header_timeout_secs` (default 10) for the HTTP server.
- `stalwart.password_expires`: optional date; the server warns from 14 days
  before.
- `default_event_collection`, `default_task_collection`: where creates go when
  the caller names no collection.
- `default_timezone`: IANA name used when a tool input has no time zone.
- `listen`: default `127.0.0.1:8080`.
- *Dropped in the ship iteration:* the IP allow-list (`allowed_networks`) and
  `trusted_proxies`. Address filtering and rate limiting of failed keys are the
  reverse proxy's job; the product review flagged a built-in list as creep.

### Security rules

- Key compared in constant time against the stored hashes; the key itself is
  never stored or logged. Missing or wrong key → 401, no detail.
- `Origin` header validated as the Streamable HTTP transport requires; requests
  with a foreign Origin are refused.
- Logs: one audit line per tool call (time, client name, tool, outcome),
  no event content, no secrets. Stalwart error bodies are not passed to clients
  verbatim if they could echo credentials.
- Stalwart-side least privilege: an app password carries its own permission
  set (`Inherit`, `Disable(list)` or `Replace(list)`), an optional expiry and
  optional allowed IPs (**read**: `AppPassword` in
  `crates/registry/src/schema/structs.rs`). The README documents creating it
  with `Replace` and an expiry, allowed IPs set to the server's address,
  and only the DAV calendar permissions the tools need (`DavCalPropFind`,
  `DavCalGet`, `DavCalPut`, `DavCalDelete`, `DavCalQuery` and the principal
  lookups for discovery; names **read** from
  `crates/registry/src/schema/enums.rs`) and **without**
  `CalendarSchedulingSend`. Which exact set discovery needs, and how Stalwart
  behaves on a CalDAV PUT with attendees when scheduling send is missing, is
  **untested**; iteration 1 finds out and writes it down.
- Rate limiting of failed attempts: left to the reverse proxy (documented),
  not built in *(my call)*. Per-key call and delete limits are built in, so a
  runaway agent with a valid key is bounded.
- Tool results contain text written by other people (invitations). The tool
  descriptions say so; the server does not try to sanitise it. The read/write
  key split is the mitigation for agents that read untrusted calendars.

## 5. Tools

Nine tools. Read keys see the first four.

| Tool | Does |
| --- | --- |
| `list_collections` | Calendars and task lists of the account: id, name, colour, which components each holds (events, tasks). |
| `list_events` | Occurrences overlapping `[from, to)` across all or chosen collections; recurring events expanded. Optional text filter on summary/location. |
| `list_tasks` | Tasks across all or chosen collections; filter by status (open by default, completed, all) and due date. |
| `get_item` | One event or task in full: description, alarms, recurrence rule, attendees (read-only), etag. Optional raw iCalendar. |
| `create_event` | Summary, start, end or duration, all-day, time zone, location, description, recurrence rule, alarms. No attendees. |
| `update_event` | Patch of the same fields; requires the etag from a read; applies to the whole series. |
| `create_task` | Summary, due, start, priority, description. |
| `update_task` | Patch, including status (`needs-action`, `in-process`, `completed`, `cancelled`) and percent complete; completing sets `COMPLETED`. Requires etag. |
| `delete_item` | Deletes an event (whole series) or a task. Requires etag. |

Rules:

- **Ids** are opaque strings the server derives from the DAV href; inputs are
  checked to stay inside the account's own calendar home (no `..`, no other
  principals).
- **Concurrency:** every update and delete sends `If-Match` with the etag. A
  412 becomes "changed since you read it; read it again". No retries that
  overwrite.
- **Preservation:** updates splice the stored iCalendar text line by line
  (never re-serialise; see section 6); every property and component the tool
  did not touch survives (alarms, X- properties, attendees, attachments, other VEVENTs of a
  recurrence set). `DTSTAMP`, `LAST-MODIFIED` and `SEQUENCE` are maintained as
  RFC 5545 requires.
- **Recurring series:** `update_event` on a series that has overridden
  occurrences (`RECURRENCE-ID` components) or `EXDATE`s refuses changes to
  start, end, time zone or recurrence rule, with an error saying to make that
  change in a calendar app; other fields (summary, location, description,
  alarms) change on the master only, overrides keep theirs *(my call: shifting
  or dropping phone-made exceptions would break the "drops data" anti-goal)*.
- **No email side effects:** `update_event` and `delete_item` refuse events
  that have attendees, with an error saying to change those in a calendar app.
  This includes invitations the account received: deleting one normally sends
  the organizer a decline under CalDAV scheduling (RFC 6638; Stalwart's
  behaviour **untested**), and adding a personal alarm is not worth that risk in
  v1 *(my call, user left it to me, 2026-12-17. A later iteration could add an
  explicit `notify_attendees` choice and attendee-side edits)*. New events never get
  attendees.
- **Times:** inputs are ISO 8601 date-times with an optional IANA time zone
  (else `default_timezone`), or dates for all-day items. Outputs give start and
  end with offset plus the time zone name; floating times are labelled
  floating.
- **Size:** lists take `limit` (default 100, max 500) and report whether they
  were truncated; descriptions are cut to a few hundred characters in lists and
  given in full by `get_item`. The whole result stays well under claude.ai's
  limit.
- **Recurrence expansion:** client-side (settled in iteration 1: Stalwart's
  `expand` returns all-day and floating times as UTC; see
  `docs/stalwart-notes.md`).
- Deleted events are **not** archived on a fresh Stalwart (archiving is an
  Enterprise feature; settled in iteration 2). `delete_item` is permanent and
  returns the deleted text.

## 6. Libraries

- `rmcp` (server, Streamable HTTP), `axum`, `tokio`, `reqwest` with rustls,
  `chrono` and `chrono-tz` for time zones (what calcard uses; `jiff` dropped), `serde`, `tracing`, `clap`, at their current versions when
  iteration 1 starts.
- iCalendar: the crates.io `calcard` crate (0.3.14, `Apache-2.0 OR MIT`)
  for reading. It is **not** the library Stalwart 1.3.1 runs (an unpublished
  in-tree `calcard` under AGPL/SEL) and its writer rewrites URI values and
  inline attachments, so stored objects are edited by splicing content lines,
  never by re-serialising (settled in iteration 2; `docs/stalwart-notes.md`).
- Licence and visibility: private repo, `UNLICENSED`; the
  container image is built locally or by the user, not published *(my call)*.
- No CalDAV client crate is assumed; a thin client over `reqwest`
  (PROPFIND, REPORT calendar-query and calendar-multiget, GET, PUT, DELETE)
  *(my call; the Rust CalDAV crates were not evaluated, builder may)*.

## 7. Testing

- **Unit:** iCalendar patching and round-trip (fixtures including Apple
  Calendar and Thunderbird output), id validation, key check,
  time parsing.
- **Integration (the main suite):** each run starts `stalwartlabs/stalwart:v1.3.1`
  pinned by digest in Docker, bootstraps it from scratch (admin, domain, test
  account, calendar-only app password) through Stalwart's own API or CLI, starts
  stalwart-mcp, and drives every tool through an `rmcp` client over Streamable
  HTTP. Covers: discovery; CRUD of events and tasks; recurring events in
  ranges; etag conflict (change behind the tool's back with a raw CalDAV PUT,
  then update → refused); preservation (raw PUT with alarms and X- props, edit
  through the tool, raw GET shows them intact); attendee guard; read key cannot
  call write tools; wrong key 401; foreign Origin refused; no secret in
  captured logs.
- The Stalwart version is one variable, so the suite can run against a newer
  release before upgrading.
- **Manual acceptance with the user:** add it as a claude.ai custom connector
  (needs a public URL) and run a short script of requests.
- CI: GitHub Actions on the private repo (uses Actions minutes; the user
  decides when CI is added).

How the test container is bootstrapped (fresh Stalwart 1.x starts in a
bootstrap mode, **read**) is the first thing iteration 1 works out.

## 8. Iterations

Each ends with a review of the overall design and a stop for the user.

1. **Read path.** Test harness with Stalwart 1.3.1; config, key auth, Origin
   check; `list_collections`, `list_events`, `list_tasks`, `get_item`.
   Settles the untested points above (permissions, expansion, bootstrap,
   calcard). **Go/no-go:** if a `Replace` app password with calendar-only
   permissions does not hold against a live 1.3.1 (it can still read mail or
   change settings), stop and report before iteration 2; approach 1's
   security rests on it.
2. **Write path.** Create, update, delete for events and tasks; etags;
   preservation; attendee guard; read/write keys.
3. **Ship.** Audit log, per-key limits, container image, SIGTERM and health
   check, README (app password setup, key rotation, claude.ai setup), manual
   claude.ai test with the user. (IP allow-list dropped, see section 4.)

Later, only if asked: OAuth (approach 2), email over JMAP, shared calendars,
single-occurrence edits, attendees.

## 9. Left to the builder

Module layout; error type design; whether the MCP transport runs stateless;
exact tool schemas and descriptions within section 5; test fixture contents;
Dockerfile details.
