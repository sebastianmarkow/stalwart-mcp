# stalwart-mcp iteration 1 (read path) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** An MCP server over Streamable HTTP, protected by API keys, with the four read tools (`list_collections`, `list_events`, `list_tasks`, `get_item`), every one tested against a fresh Stalwart 1.3.1 container, and a go/no-go answer on calendar-only app passwords.

**Architecture:** One Rust binary. axum serves `/mcp` through rmcp's `StreamableHttpService`; an axum middleware checks the API key and the `Origin` header first. Tools call a thin CalDAV client (reqwest + quick-xml) with Basic auth using a Stalwart app password, and convert iCalendar with `calcard` into compact JSON.

**Tech Stack:** Rust 2024, rmcp 3.15 (`server`, `transport-streamable-http-server`; `client` + `transport-streamable-http-client-reqwest` in dev), axum 0.8, tokio, reqwest 0.13 (rustls), quick-xml, calcard 0.3.14, jiff 1.1, serde/serde_json, schemars 1, clap 4, toml, tracing, sha2, base64, rand. Docker for integration tests.

**Spec:** `docs/superpowers/specs/2026-12-17-stalwart-mcp-design.md`

## Global Constraints

- Stalwart under test: `stalwartlabs/stalwart:v1.3.1@sha256:da0483a0799aee8ceba5233e85c89ca7aff26ad07c4b14aeab4c56a2e37d402a`, overridable by env `STALWART_IMAGE`.
- Nothing about any particular deployment in the repo: no real host names, domains, addresses or other services. Examples use `example.com`, `192.0.2.0/24`. Before every commit: `git diff --cached` and the message contain none.
- Secrets (API keys, app password, admin password) never appear in logs, errors, tool results or test output. Stalwart error bodies are never passed through.
- `stalwart.url` must be `https` unless `allow_insecure_http = true`.
- `listen` default `127.0.0.1:8080`.
- API key: 32 random bytes, base64url without padding, prefixed `smcp_`; stored only as lowercase hex SHA-256 (*my call: the prefix lets secret scanners find leaked keys*).
- Keys accepted in `Authorization: Bearer <key>` or `X-Api-Key: <key>`; never in the URL.
- Lists: `limit` default 100, max 500, result says `truncated`; descriptions in lists cut to 300 characters (*my call*).
- Integration tests need Docker; when Docker is not reachable they fail with a message saying so. They never skip silently.
- Every task ends green on `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`.

## Review Focus

1. Event times with a non-IANA `TZID` (Outlook's `W. Europe Standard Time` with its own `VTIMEZONE`): listed with correct instants and the TZID as given, no error. Test in Task 6.
2. All-day and multi-day all-day events (`DATE` values, exclusive `DTEND`) at the edges of a range: included when they overlap `[from, to)`, excluded when they end exactly at `from`. Test in Task 6.
3. A weekly series with one moved occurrence (`RECURRENCE-ID`) and one `EXDATE`: the moved one appears at its new time, the excluded one not at all, no duplicates. Test in Task 6.
4. An id that points outside the account's calendar home (`..`, another principal, garbage): `invalid_id`, and no request reaches Stalwart. Test in Task 4.
5. More items than `limit`: exactly `limit` items, `truncated: true`, ordered by start (events) or due then summary (tasks). Tests in Tasks 6 and 7.

---

### Task 1: Project skeleton and Stalwart test harness

Fresh Stalwart 1.x bootstrapping is not documented in the spec; this task works it out and writes it down. Known starting points (Stalwart source): a minimal `config.json` naming the data store (`{"@type":"RocksDb","path":"/var/lib/stalwart/"}`), env `STALWART_RECOVERY_ADMIN=admin:<password>` gives a fallback administrator, `STALWART_RECOVERY_MODE=1` starts only an admin listener on 8080, management objects are JMAP `x:` objects (`x:Domain`, `x:Account`, `x:AppPassword`), app passwords have `permissions: Inherit | Disable(list) | Replace(list)`, `expiresAt`, `allowedIps`.

**Files:**
- Create: `Cargo.toml`, `src/lib.rs`, `src/main.rs` (prints version only for now), `.gitignore`
- Create: `tests/support/mod.rs`, `tests/support/stalwart.rs`
- Create: `tests/harness.rs`
- Create: `docs/stalwart-notes.md` (how a fresh Stalwart is bootstrapped for tests, exact permission names used; generic, no deployment details)

**Interfaces:**
- Produces (in `tests/support/stalwart.rs`):
  - `pub struct TestStalwart { pub http_base: url::Url, pub user: String, pub app_password: String, /* private: container id, admin creds, account password */ }`
  - `pub async fn TestStalwart::start() -> TestStalwart` — runs the pinned image with a random loopback host port, bootstraps a domain `example.com`, an account `alice@example.com` with a random password, and an app password with `Replace` permissions = the DAV calendar permissions the read tools need, no `CalendarSchedulingSend`, expiry +1 day. Waits until DAV answers. Panics with "Docker not reachable" if `docker info` fails.
  - `pub async fn TestStalwart::raw(&self, method: &str, path: &str, body: Option<&str>, headers: &[(&str, &str)]) -> (u16, String, Option<String> /*etag*/)` — a request with the account password, for fixtures and checks behind the server's back.
  - `pub async fn TestStalwart::jmap(&self, creds: Creds, body: serde_json::Value) -> (u16, serde_json::Value)` with `pub enum Creds { Admin, Account, AppPassword }`.
  - `pub fn TestStalwart::calendar_home(&self) -> String` (e.g. `/dav/cal/alice@example.com/`; the spike confirms the form).
  - `Drop` removes the container (`docker rm -f`).

- [ ] **Step 1:** `cargo init --lib --name stalwart-mcp`, add the dependencies from Tech Stack plus dev-deps `url`, `tempfile`; `src/main.rs` with clap `--version`.
- [ ] **Step 2: Write the failing test** `tests/harness.rs::app_password_reads_calendar_home`: start `TestStalwart`; PROPFIND depth 1 on `calendar_home()` with Basic auth `user:app_password` → status 207 and the body contains `<D:href>` for at least one calendar.
- [ ] **Step 3:** Run `cargo test --test harness` → FAIL (harness missing).
- [ ] **Step 4:** Implement the harness with `std::process::Command("docker")` (no testcontainers crate). Work out the bootstrap sequence against the real container; write every step and the final permission list to `docs/stalwart-notes.md`.
- [ ] **Step 5:** Run `cargo test --test harness` → PASS twice in a row (fresh container each run).
- [ ] **Step 6:** Commit `Add Stalwart 1.3.1 test harness`.

### Task 2: Go/no-go — the app password is calendar-only

**Files:**
- Create: `tests/app_password_scope.rs`

**Interfaces:**
- Consumes: `TestStalwart::{start, jmap, raw}`, `Creds`.

- [ ] **Step 1: Write the tests** (all with `Creds::AppPassword` unless stated):
  - `cannot_read_mail`: JMAP `Mailbox/get` and `Email/query` on the account → error (`forbidden` / not in session capabilities / 403); assert no `list` with ids.
  - `cannot_create_credentials`: `x:AppPassword/set` create → refused.
  - `cannot_change_account`: `x:Account/set` update of its own description → refused.
  - `cannot_send_scheduling`: session object (`GET /jmap/session`) lacks submission; and the permission list in effect excludes `CalendarSchedulingSend` (via whatever introspection the spike found; if none, note it in `docs/stalwart-notes.md` and drop this assertion).
  - `account_password_control`: the same `Mailbox/get` with `Creds::Account` succeeds (proves the tests can tell the difference).
- [ ] **Step 2:** Run `cargo test --test app_password_scope`.
- [ ] **Step 3: Gate.** All pass → commit `Prove app password is calendar-only`. Any refusal test fails → **stop the iteration and report to the user** with the failing assertion and Stalwart's answer (the design's go/no-go).

### Task 3: Configuration and key generation

**Files:**
- Create: `src/config.rs`, `src/keys.rs`
- Modify: `src/main.rs`, `src/lib.rs`
- Create: `examples/config.toml` (example.com values)

**Interfaces:**
- Produces:
  - `pub struct Config { pub listen: SocketAddr, pub stalwart: StalwartConfig, pub keys: Vec<KeyConfig>, pub allowed_origins: Vec<String>, pub default_timezone: jiff::tz::TimeZone }`
  - `pub struct StalwartConfig { pub url: url::Url, pub username: String, pub password: Secret }` (password read from `password_file`), `pub struct KeyConfig { pub name: String, pub sha256: [u8; 32] }`
  - `pub fn Config::load(path: &Path) -> Result<Config, ConfigError>`
  - `pub struct Secret(String)` — `Debug`/`Display` print `***`; `pub fn expose(&self) -> &str`.
  - `pub fn keys::generate() -> (String /*key*/, String /*hex sha256*/)`; `pub fn keys::hash(key: &str) -> [u8; 32]`.
  - CLI: `stalwart-mcp serve --config <path>`; `stalwart-mcp keygen --name <name>` prints the key once and a `[[keys]]` TOML snippet with the hash.
- TOML shape: `listen`, `default_timezone`, `allowed_origins` (optional), `[stalwart] url, username, password_file, allow_insecure_http`, `[[keys]] name, sha256`.

- [ ] **Step 1: Write failing unit tests** in `src/config.rs`: `rejects_http_without_flag`, `accepts_http_with_flag`, `rejects_unknown_timezone`, `reads_password_from_file_and_trims_newline`, `debug_does_not_print_password`, `rejects_duplicate_key_names`, `rejects_empty_keys`; in `src/keys.rs`: `generated_key_has_prefix_and_43_chars_after_it`, `hash_matches_sha256_hex`.
- [ ] **Step 2:** Run `cargo test --lib` → FAIL.
- [ ] **Step 3:** Implement. Unknown TOML fields are errors (`deny_unknown_fields`).
- [ ] **Step 4:** Run `cargo test --lib` → PASS.
- [ ] **Step 5:** Commit `Add configuration and keygen`.

### Task 4: HTTP server, key check, Origin check, ids

**Files:**
- Create: `src/http.rs` (router, middleware), `src/mcp.rs` (rmcp `ServerHandler`, tool registry), `src/ids.rs`, `src/error.rs`
- Create: `tests/support/server.rs`, `tests/auth.rs`

**Interfaces:**
- Consumes: `Config`, `keys::hash`.
- Produces:
  - `pub fn http::router(cfg: Arc<Config>) -> axum::Router` serving `/mcp`. The server starts even when Stalwart is unreachable; Task 5 adds the CalDAV client to the MCP handler state, connected lazily on the first tool call and retried after a failure.
  - `pub struct ClientName(pub String)` inserted into request extensions by the middleware; tools log it.
  - `pub enum ToolError { InvalidId, InvalidArgument(String), NotFound, UpstreamAuth, Upstream }` → tool result with `isError: true` and `{"error": "<snake_case code>", "message": "..."}`; messages never contain Stalwart response bodies.
  - `pub struct ItemId` with `pub fn ItemId::encode(home: &str, href: &str) -> Result<String, ToolError>` and `pub fn ItemId::decode(home: &str, id: &str) -> Result<String /*href*/, ToolError>`; ids are base64url of the href relative to the calendar home. Same scheme for collection ids.
  - Test helper `tests/support/server.rs`: `pub async fn spawn(cfg: Config) -> (SocketAddr, JoinHandle)` and `pub async fn client(addr, key: &str) -> McpClient` with `call(tool, args) -> serde_json::Value` and `list_tools() -> Vec<String>`.
- Rules: missing or wrong key → 401 with `WWW-Authenticate: Bearer` and empty body; key compared as SHA-256 digest against each configured hash in constant time; `Origin` present and not in `allowed_origins` → 403; no `Origin` → allowed (non-browser clients). rmcp `allowed_hosts` from config `listen` plus `allowed_origins` hosts.

- [ ] **Step 1: Write failing tests.** Unit (`src/ids.rs`): `roundtrip`, `rejects_dotdot`, `rejects_other_principal`, `rejects_absolute_url`, `rejects_bad_base64`. Integration (`tests/auth.rs`, no Stalwart needed — point `stalwart.url` at a closed port): `no_key_401`, `wrong_key_401`, `bearer_key_lists_tools`, `x_api_key_lists_tools`, `key_in_query_string_401`, `foreign_origin_403`, `listed_origin_ok`, `log_does_not_contain_key` (capture tracing output during the test run, assert the key string is absent).
- [ ] **Step 2:** Run → FAIL.
- [ ] **Step 3:** Implement. `list_tools` returns an empty list until Task 5.
- [ ] **Step 4:** Run → PASS.
- [ ] **Step 5:** Commit `Add HTTP server with key and Origin checks`.

### Task 5: CalDAV discovery and `list_collections`

**Files:**
- Create: `src/caldav/mod.rs` (client), `src/caldav/xml.rs` (request bodies, multistatus parsing), `src/tools/mod.rs`, `src/tools/collections.rs`
- Create: `tests/read_tools.rs` (shared fixture setup: one `TestStalwart` per test file via `tokio::sync::OnceCell`, plus one stalwart-mcp instance)

**Interfaces:**
- Produces:
  - `pub struct CalDav` with `pub async fn CalDav::connect(cfg: &StalwartConfig) -> Result<CalDav, ToolError>` (current-user-principal → calendar-home-set, cached), `pub fn home(&self) -> &str`, `pub async fn collections(&self) -> Result<Vec<RawCollection>, ToolError>`, `pub async fn query(&self, collection_href: &str, comp: Comp, range: Option<(jiff::Timestamp, jiff::Timestamp)>) -> Result<Vec<RawItem>, ToolError>`, `pub async fn get(&self, href: &str) -> Result<RawItem, ToolError>`.
  - `pub struct RawCollection { pub href: String, pub name: Option<String>, pub color: Option<String>, pub components: Vec<Comp> }`, `pub struct RawItem { pub href: String, pub etag: String, pub ical: String }`, `pub enum Comp { Event, Task }`.
  - Tool `list_collections` (no input) → `{"collections":[{"id","name","color","holds":["events","tasks"]}]}`.
- Stalwart 401 → `ToolError::UpstreamAuth` ("app password rejected or expired"); other non-2xx/207 or connection error → `ToolError::Upstream`.

- [ ] **Step 1: Write failing tests** in `tests/read_tools.rs`: `lists_default_calendar` (one collection, holds both events and tasks — confirm what Stalwart's default advertises); `lists_task_only_collection` (fixture: MKCALENDAR with only VTODO, then it shows `holds: ["tasks"]`); `upstream_auth_error_is_reported` (server configured with a wrong app password → `error: "upstream_auth"`, message has no password).
- [ ] **Step 2:** Run → FAIL. **Step 3:** Implement. **Step 4:** Run → PASS.
- [ ] **Step 5:** Commit `Add CalDAV discovery and list_collections`.

### Task 6: `list_events`

**Files:**
- Create: `src/ical.rs` (calcard → output structs, time formatting, expansion), `src/tools/events.rs`
- Create: `tests/fixtures/*.ics` (single, all-day multi-day, weekly with override + EXDATE, Windows TZID with VTIMEZONE, floating, Apple Calendar export with `X-APPLE-*` and a `VALARM`)
- Modify: `tests/read_tools.rs`

**Interfaces:**
- Consumes: `CalDav::query`, `ItemId`.
- Input: `{ from: String, to: String, time_zone?: String, collection_ids?: [String], text?: String, limit?: u32 }`. `from`/`to` accept `YYYY-MM-DD`, local date-time (interpreted in `time_zone` or `default_timezone`), or RFC 3339 with offset. `to <= from` → `invalid_argument`.
- Output: `{"events":[{"id","collection_id","uid","etag","summary","start","end","all_day","time_zone","location","status","recurring","recurrence_id","has_attendees","description"}],"truncated":bool}`. `start`/`end`: all-day → `YYYY-MM-DD` (end exclusive, as stored); timed → RFC 3339 with the offset of the event's zone; floating → local date-time without offset and `time_zone: null`. Sorted by start, then summary.
- Expansion: ask Stalwart for occurrences in range (`calendar-query` with `time-range`); expand recurring objects inside the range with calcard. If calcard cannot expand, CalDAV `<C:expand>` if Stalwart honours it; the choice and reason go in `docs/stalwart-notes.md`.
- `text`: case-insensitive substring over summary and location.

- [ ] **Step 1: Write failing tests:** `single_event_in_range`, `event_outside_range_excluded`, `all_day_multi_day_overlap_edges` (Review Focus 2), `weekly_series_with_override_and_exdate` (Review Focus 3: exact list of starts), `windows_tzid_event` (Review Focus 1: instant equals the expected UTC), `floating_event_has_null_time_zone`, `text_filter`, `collection_filter`, `limit_truncates_in_order` (Review Focus 5: 7 events, limit 5 → first 5 by start, `truncated: true`), `description_cut_to_300_chars`, `to_before_from_is_invalid_argument`.
- [ ] **Step 2:** Run → FAIL. **Step 3:** Implement. **Step 4:** Run → PASS.
- [ ] **Step 5:** Commit `Add list_events`.

### Task 7: `list_tasks`

**Files:**
- Create: `src/tools/tasks.rs`; fixtures `tests/fixtures/task-*.ics` (open with due, open without due, in-process, completed, cancelled, Apple Reminders export)
- Modify: `src/ical.rs`, `tests/read_tools.rs`

**Interfaces:**
- Input: `{ status?: "open"|"completed"|"all" (default "open"), due_before?: String, collection_ids?: [String], limit?: u32 }`. `open` = no `STATUS`, `NEEDS-ACTION` or `IN-PROCESS`; `completed` = `COMPLETED`; `CANCELLED` only under `all`. `due_before` excludes tasks without `DUE`.
- Output: `{"tasks":[{"id","collection_id","uid","etag","summary","status","due","start","completed","priority","percent_complete","description"}],"truncated":bool}`; `status` lower-case with dashes (`needs-action`); sorted by due (none last), then summary.

- [ ] **Step 1: Write failing tests:** `default_lists_open_only`, `completed_filter`, `all_includes_cancelled`, `due_before_excludes_undated`, `limit_truncates_in_order` (Review Focus 5), `tasks_in_task_only_collection_are_listed`.
- [ ] **Step 2:** Run → FAIL. **Step 3:** Implement. **Step 4:** Run → PASS.
- [ ] **Step 5:** Commit `Add list_tasks`.

### Task 8: `get_item`

**Files:**
- Create: `src/tools/item.rs`
- Modify: `src/ical.rs`, `tests/read_tools.rs`

**Interfaces:**
- Input: `{ id: String, raw?: bool }`.
- Output: `{"kind":"event"|"task","id","collection_id","etag","uid","summary","description","location","start","end"|"due","all_day","time_zone","status","recurrence_rule","exdates":[...],"overrides":[{"recurrence_id","start","end","summary"}],"alarms":[{"action","trigger"}],"organizer","attendees":[{"email","name","partstat","role"}],"raw"?}`. Description in full. `raw` is the iCalendar text as stored.

- [ ] **Step 1: Write failing tests:** `event_details_with_alarm_and_x_props` (Apple fixture: alarm listed; `raw` contains the `X-APPLE-` lines verbatim), `series_lists_override_and_exdate`, `task_details`, `invitation_lists_attendees` (fixture with ORGANIZER + 2 ATTENDEE at `example.com`, PUT with the account password; note in `docs/stalwart-notes.md` whether Stalwart queued scheduling mail), `unknown_id_not_found`, `foreign_id_invalid_id` (Review Focus 4: `..`, other principal, garbage → `invalid_id`; assert via Stalwart's request count or a counting proxy that nothing was requested — *builder's call how*).
- [ ] **Step 2:** Run → FAIL. **Step 3:** Implement. **Step 4:** Run → PASS.
- [ ] **Step 5:** Commit `Add get_item`.

### Task 9: Iteration check

- [ ] **Step 1:** `cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test` → all green; record test counts.
- [ ] **Step 2:** Run `cargo test` with `STALWART_IMAGE` unset twice (fresh containers) → green both times (no flakiness from container start).
- [ ] **Step 3:** Leak check over the branch: `git log -p main..HEAD` (or from the root) contains no deployment-specific names or addresses and no secrets.
- [ ] **Step 4:** Update `docs/stalwart-notes.md` with the answers to the spec's **untested** items settled here (bootstrap, permission set, expansion method, calcard round-trip, Stalwart behaviour on PUT with attendees).
- [ ] **Step 5:** Commit `Iteration 1 notes`. Stop for the design review with the user.
