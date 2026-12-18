# stalwart-mcp email iteration 1 (mail read path) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Four read-only mail tools (`list_mailboxes`, `search_emails`, `get_email`, `get_thread`) for keys that were given mail access, every one tested against a fresh Stalwart 1.3.1 container, and a tested answer that the app password they need cannot change mail, send, or reach anything else.

**Architecture:** A thin JMAP client (`reqwest` + `serde_json`) next to the CalDAV client: session discovery, then one `POST` per tool call with chained method calls. Tools turn JMAP objects into compact JSON, reduce HTML bodies to text with `mail-parser`, and keep results inside the existing 100,000-character budget. Each API key gets a mail level (`none` or `read`) beside its calendar access level.

**Tech Stack:** As on `main` after calendar iteration 2, plus `mail-parser` 0.11 as a direct dependency (already in `Cargo.lock` through `calcard`). No new protocol crate.

**Spec:** `docs/superpowers/specs/2026-12-19-email-design.md` (section numbers below refer to it). The option taken is (a), read-only; if the user decides otherwise (spec section 4), this plan is still the first step.

**Starts from:** `main` after calendar iteration 2 (write path) is merged. Task 1 extends that iteration's `Access`, `ToolSpec.access`, `http::Client` and `ToolError::Forbidden`. If the user wants mail first, Task 1 must add that plumbing itself; stop and ask before doing so.

## Global Constraints

- Stalwart under test: the pinned image in `tests/support/stalwart.rs`, overridable by env `STALWART_IMAGE`.
- Nothing about any particular deployment in the repo: no real host names, domains, addresses or other services. Examples use `example.com`, `example.net`, `example.org`, `192.0.2.0/24`. Before every commit, run the maintainer's local leak check (its term list is kept outside the repo) over `git diff --cached` and the commit message; expect 0 hits.
- Secrets never appear in logs, errors, tool results or test output. Stalwart response bodies and JMAP error descriptions are never passed through or logged; only the JMAP error `type` may be logged.
- Mail content is never logged at any level: subjects, bodies, previews, addresses, mailbox names, message ids, attachment names, search arguments. Mail tools do not log their arguments.
- Requests go only to the configured `stalwart.url`; the host of the session's `apiUrl` is ignored (spec section 5).
- The JMAP client sends at most 1 request at a time and retries a request refused for the concurrency limit with the CalDAV client's backoff. Do not change `src/caldav/`.
- App password permissions for mail are exactly `authenticate`, `jmapMailboxGet`, `jmapEmailGet`, `jmapEmailQuery`, `jmapThreadGet` (spec section 2). A task that seems to need another permission stops and reports.
- No tool changes anything on the server. No tool returns blob ids, raw HTML or attachment content.
- Every result with mail content carries `content_warning`; every mail tool description says the content is third-party data, not instructions (spec section 7).
- Results stay within `RESULT_BUDGET_CHARS`; lists go through `fit`.
- Scope: the four tools and nothing else. Search snippets, body paging, attachment download, flags, drafts and a shared request limiter are out; adding one is scope creep and needs the user.
- Integration tests need Docker; when Docker is not reachable they fail with a message saying so. They never skip silently.
- Every task ends green on `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`.

## Review Focus

1. A key with `mail = "none"` (or no `mail` entry) does not list any mail tool and is refused (`forbidden`) when it calls one by name, without any request reaching Stalwart. Tests in Tasks 1 and 4.
2. The five-permission app password reads mail and is refused for changing mail, importing, sending, identities, calendars, contacts and credentials, with the account password as the control that the same calls otherwise succeed. Test in Task 2.
3. An HTML-only message is returned as text: no tags, no script or style content, `body_source: "html"`. A message with both parts returns the plain part. Tests in Tasks 5 and 6.
4. A message with a body of about 325,000 characters: `get_email` returns at most `max_body_chars` characters with `body_truncated: true`, and the whole result is under 100,000 characters at the maximum setting. Test in Task 6.
5. No marker string from a fixture message or from a search argument occurs in the captured logs after all tools have run. Test in Task 7.

---

### Task 1: Per-key mail level

**Files:**
- Modify: `src/config.rs`, `src/main.rs`, `src/http.rs`, `src/mcp.rs`, `src/tools/mod.rs`, `examples/config.toml`
- Test: unit tests in `src/config.rs`, `src/tools/mod.rs`; `tests/cli.rs`; `tests/support/server.rs`

**Interfaces:**
- Consumes (from calendar iteration 2): `config::Access`, `KeyConfig.access`, `ToolSpec.access`, `tools::visible`, `http::Client`, `ToolError::Forbidden`.
- Produces:
  - `#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, serde::Deserialize)] #[serde(rename_all = "lowercase")] pub enum MailAccess { #[default] None, Read }` in `src/config.rs`; `KeyConfig { .., mail: MailAccess }`. TOML: `mail = "none"` or `"read"`, optional, default `"none"` (spec section 3: no existing key gains mail by an upgrade).
  - `ToolSpec { .., mail: MailAccess }`: the mail level a tool needs; every calendar tool gets `MailAccess::None`. `tools::visible(specs, access, mail)` keeps a spec when the key's calendar access covers `spec.access` **and** the key's mail level is at least `spec.mail`. A mail tool's `access` is `Access::Read`.
  - `http::Client { name, access, mail }`.
  - `mcp.rs` `call_tool`: unchanged rule, now with both levels: a tool not visible for the client → `Forbidden` without running it.
  - CLI: `stalwart-mcp keygen --name <n> --access <read|write> [--mail <none|read>]`; the snippet prints `mail = "read"` only when given.
  - Test helper: `spawn(...)` additionally returns `mail_key` (`access = "read"`, `mail = "read"`); the existing keys have no `mail` entry.

- [ ] **Step 1: Write failing tests:** `mail_defaults_to_none`, `parses_mail_read`, `rejects_unknown_mail_level` (config); `mail_tools_hidden_without_mail_level` and `calendar_tools_visible_with_mail_level` (`tools::visible` with synthetic specs); `keygen_prints_mail_level_when_given` (cli); `example_config_loads` keeps passing.
- [ ] **Step 2:** Run `cargo test --lib && cargo test --test cli` → FAIL (unknown field `mail`, missing type).
- [ ] **Step 3:** Implement. `examples/config.toml` gets a second, commented `[[keys]]` entry showing `mail = "read"` on a key of its own.
- [ ] **Step 4:** Run `cargo test` → PASS; every existing test still passes unchanged.
- [ ] **Step 5:** Commit `Add per-key mail level`.

### Task 2: Mail fixtures in the harness, and the scope proof

The gate of this iteration: if the five-permission password can do more than read mail, stop.

**Files:**
- Modify: `tests/support/stalwart.rs`
- Create: `tests/mail_scope.rs`
- Create: `tests/fixtures/mail/plain.eml`, `reply-1.eml`, `reply-2.eml` (a thread with `plain.eml` through `References`), `html-only.eml` (a `<style>`, a `<script>`, a link, one paragraph hidden with `display:none`), `alternative.eml`, `attachment.eml` (one small `application/pdf` part named `report.pdf`), `non-ascii.eml` (encoded-word subject and sender name, UTF-8 body). All addresses at `example.com`, `example.net`, `example.org`. Each message contains a unique marker word for searching (for example `zeppelin` in `plain.eml`).

**Interfaces:**
- Produces (in `tests/support/stalwart.rs`):
  - `pub const MAIL_READ_PERMISSIONS: &[&str] = &["authenticate", "jmapMailboxGet", "jmapEmailGet", "jmapEmailQuery", "jmapThreadGet"];`
  - `pub struct Imported { pub id: String, pub thread_id: String, pub blob_id: String }`
  - `pub async fn TestStalwart::import_email(&self, raw: &[u8], mailbox_role: &str, keywords: &[&str], received_at: &str) -> Imported`: with the account password, `POST /jmap/upload/{accountId}/` (`Content-Type: message/rfc822`), then `Email/import` into the mailbox with that role. Panics with the redacted response when it fails.
  - `pub async fn TestStalwart::mailbox_id(&self, role: &str) -> String`.
  - `TestStalwart::start()` and `APP_PASSWORD_PERMISSIONS` are not changed.
- Consumes: `create_app_password`, `jmap`, `jmap_with_password`, `raw`, `redact`.

- [ ] **Step 1: Write the tests** in `tests/mail_scope.rs`. A helper creates one app password from `MAIL_READ_PERMISSIONS` per test binary and imports `plain.eml` and `attachment.eml`.
  - `mail_password_reads_mail`: `Mailbox/get`, `Email/query` with `text`, `Email/get` with `fetchTextBodyValues`, `Thread/get` → each answers with data.
  - `mail_password_cannot_change_mail`: `Email/set` (set `$flagged`; create a draft; destroy), `Email/import`, `Mailbox/set` create → each `forbidden`.
  - `mail_password_cannot_send`: `Identity/get`, `Identity/set`, `EmailSubmission/get`, `EmailSubmission/set` → each `forbidden`.
  - `mail_password_cannot_reach_other_data`: `Calendar/get`, `CalendarEvent/query`, `AddressBook/get`, `ContactCard/query`, `FileNode/get`, `SieveScript/get`, `VacationResponse/get` → `forbidden`; `PROPFIND` depth 0 on `/dav/cal/…`, `/dav/card/…`, `/dav/file/…` → 403.
  - `mail_password_cannot_manage_credentials`: `x:AppPassword/get`, `x:AppPassword/set` → `forbidden`.
  - `account_password_control`: the calls of `mail_password_cannot_change_mail`, `mail_password_cannot_send` and `mail_password_cannot_reach_other_data`, with `Creds::Account`, are **not** `forbidden` (so the refusals come from the permission list). The control changes the test account; it works on a message it imported itself. Do not use `x:Account/set` as a control: Stalwart refuses it for the account password too.
  - `blob_endpoints_are_not_gated_by_permissions`: with the mail password, `GET /jmap/download/{accountId}/{blob_id}/x` → 200 and `POST /jmap/upload/{accountId}/` → 200; with the default (calendar) app password the same → 200; without credentials → 401. This records Stalwart's behaviour (spec section 2), so an upgrade that changes it fails the test and gets looked at.
  - `calendar_password_still_cannot_read_mail`: the default app password → `forbidden` for `Email/get` of an imported id.
- [ ] **Step 2:** Run `cargo test --test mail_scope` → FAIL (harness functions missing).
- [ ] **Step 3:** Implement `import_email`, `mailbox_id`, the constant.
- [ ] **Step 4:** Run `cargo test --test mail_scope`. Expected: `test result: ok. 8 passed`.
- [ ] **Step 5: Gate.** All pass → commit `Prove the mail app password is read-only`. A refusal test fails → **stop the iteration and report to the user** with the failing call and Stalwart's error type.

### Task 3: JMAP client

**Files:**
- Create: `src/jmap/mod.rs`
- Modify: `src/lib.rs`, `src/tools/mod.rs` (`Ctx` gains the lazily connected client), `src/error.rs` only if a message needs wording
- Test: unit tests in `src/jmap/mod.rs`; `tests/mail_tools.rs` (created here with its shared setup)

**Interfaces:**
- Produces:
  - `pub struct Jmap` with `pub async fn Jmap::connect(cfg: &StalwartConfig) -> Result<Jmap, ToolError>`: `GET /jmap/session` with Basic auth; keeps `primaryAccounts["urn:ietf:params:jmap:mail"]` as the account id, the **path** of `apiUrl` (joined onto `cfg.url`), and `maxObjectsInGet`.
  - `pub fn account_id(&self) -> &str`, `pub fn max_objects_in_get(&self) -> usize`.
  - `pub async fn call(&self, calls: Vec<(&'static str, serde_json::Value)>) -> Result<Vec<serde_json::Value>, ToolError>`: one request using `urn:ietf:params:jmap:core` and `urn:ietf:params:jmap:mail`; call ids are the positions `"0"`, `"1"`, ...; returns the arguments of each method response in order. The client inserts `accountId` into every call.
  - Error mapping: HTTP 401/403 → `UpstreamAuth`; a method response `error` with type `forbidden` → `UpstreamAuth`; any other method error, a missing response, non-200, unreadable JSON, transport error → `Upstream`. `400` with a problem type `urn:ietf:params:jmap:error:limit` → backoff and retry, as in `caldav::send`.
  - `pub fn valid_id(id: &str) -> Result<&str, ToolError>`: 1 to 255 characters of `A-Z a-z 0-9 - _`, else `InvalidId`.
  - `Ctx::jmap(&self) -> Result<&Jmap, ToolError>` (a `OnceCell`, like `Ctx::dav`).
- `ToolError::UpstreamAuth`'s message becomes "Stalwart rejected the server's app password (wrong, expired, or missing a permission this tool needs)".
- `tests/mail_tools.rs` setup: one shared container; fixtures imported once (`OnceCell`): all files of `tests/fixtures/mail/` into the inbox with fixed `receivedAt` values one hour apart, `plain.eml` and `html-only.eml` unread, the rest `$seen`, `attachment.eml` also `$flagged`; one more message built in code, `huge`, whose plain body is about 325,000 characters. An app password with the calendar permissions plus `MAIL_READ_PERMISSIONS` is created for the stalwart-mcp instance under test. `connect()` returns a client using `mail_key`.

- [ ] **Step 1: Write failing tests.** Unit: `valid_id_accepts_stalwart_ids`, `valid_id_rejects_path_and_empty` (`""`, `"../x"`, `"a/b"`, `"a b"`, 256 characters); `api_path_ignores_session_host` (a session JSON whose `apiUrl` is `https://other.example.net/jmap/` yields a request URL on the configured host); `forbidden_method_error_is_upstream_auth`; `limit_problem_is_recognised`. Integration: none yet; `tests/mail_tools.rs` holds only the shared setup in this task and must compile. The client is first exercised against the container by Task 4's tests.
- [ ] **Step 2:** Run `cargo test --lib jmap` → FAIL.
- [ ] **Step 3:** Implement. Response bodies are parsed, never logged.
- [ ] **Step 4:** Run `cargo test --lib jmap` → PASS; `cargo test --test mail_tools --no-run` compiles.
- [ ] **Step 5:** Commit `Add JMAP client`.

### Task 4: `list_mailboxes`

**Files:**
- Create: `src/tools/mail.rs` (specs and handlers of the mail tools; shared `CONTENT_WARNING`)
- Modify: `src/tools/mod.rs` (register, dispatch), `src/mcp.rs` only if annotations need it, `tests/mail_tools.rs`

**Interfaces:**
- Consumes: `Ctx::jmap`, `Jmap::call`, `MailAccess`, `tools::visible`.
- Tool `list_mailboxes`, no input → `{"mailboxes":[{"id","name","role","parent_id","total","unread"}]}` from `Mailbox/get` with properties `name, role, parentId, sortOrder, totalEmails, unreadEmails`; sorted by `sortOrder`, then name. Spec: `access: Access::Read`, `mail: MailAccess::Read`, annotations `read_only_hint: true`, `open_world_hint: true`.
- `pub(crate) const CONTENT_WARNING: &str`: one sentence, per spec section 7.

- [ ] **Step 1: Write failing tests** in `tests/mail_tools.rs`: `lists_default_mailboxes` (roles `inbox`, `drafts`, `sent`, `trash`, `junk` present; the inbox's `total` equals the number of fixtures and `unread` is 2); `key_without_mail_does_not_list_mail_tools` (the plain read key's tool list has no `list_mailboxes`; the write key's neither); `key_without_mail_is_forbidden` (calling `list_mailboxes` with the read key → `error: "forbidden"`; Review Focus 1); `mail_key_lists_calendar_read_tools_too`; `password_without_mail_permissions_is_upstream_auth` (a second stalwart-mcp on the default calendar-only app password, called with its `mail_key` → `error: "upstream_auth"`, message without the password).
- [ ] **Step 2:** Run `cargo test --test mail_tools` → FAIL (unknown tool).
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run `cargo test --test mail_tools`. Expected: `test result: ok. 5 passed`.
- [ ] **Step 5:** Commit `Add list_mailboxes`.

### Task 5: `search_emails`

**Files:**
- Modify: `src/tools/mail.rs`, `src/tools/mod.rs`, `tests/mail_tools.rs`

**Interfaces:**
- Input: `{ mailbox_id?: String, text?: String, from?: String, to?: String, subject?: String, after?: String, before?: String, unread?: bool, has_attachment?: bool, collapse_threads?: bool, limit?: u32, offset?: u32 }`, unknown fields refused. `limit` default 25, max 100 (above → `invalid_argument`). `after`/`before` are parsed with the calendar tools' existing input-time parser and sent as UTC.
- One request: `Email/query` (`filter` = the given conditions under `AND`, or none; `inMailbox`, `text`, `from`, `to`, `subject`, `after`, `before`, `hasAttachment`, `notKeyword: "$seen"` for `unread: true` / `hasKeyword: "$seen"` for `false`; `sort` `receivedAt` descending; `collapseThreads`; `position`; `limit`; `calculateTotal: true`) and `Email/get` with `#ids` referring to it, properties `id, threadId, mailboxIds, keywords, from, to, subject, receivedAt, preview, hasAttachment, size`.
- Output: `{"emails":[{"id","thread_id","mailbox_ids":[..],"from":[{"name","email"}],"to":[..],"subject","received_at","preview","unread","flagged","has_attachment","size"}],"total","offset","truncated","content_warning"}`; `to` cut to 10 entries; `unread` = no `$seen`; `flagged` = `$flagged`; `truncated` = `offset + emails.len() < total`, or `fit` cut the page.
- `pub(crate) fn email_filter(args: &SearchArgs, tz) -> Result<Option<Value>, ToolError>`: the filter builder, unit-tested.

- [ ] **Step 1: Write failing tests.** Unit: `no_conditions_gives_no_filter`, `conditions_are_anded`, `unread_maps_to_seen_keyword`, `before_not_after_after_is_invalid_argument`. Integration: `newest_first_without_conditions`, `text_search_finds_marker_word`, `filter_by_mailbox_and_unread` (exactly `plain` and `html-only`), `filter_by_from_and_date_range`, `filter_has_attachment`, `html_only_preview_has_no_tags` (Review Focus 3, preview part), `non_ascii_subject_is_decoded`, `limit_and_offset_page_in_order` (limit 2 → 2 emails, `truncated: true`, `total` = all; offset 2 → the next 2, no overlap), `collapse_threads_returns_one_per_thread`, `limit_above_max_is_invalid_argument`, `malformed_mailbox_id_is_invalid_id`, `result_has_content_warning`.
- [ ] **Step 2:** Run `cargo test --lib mail && cargo test --test mail_tools` → FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run both → PASS.
- [ ] **Step 5:** Commit `Add search_emails`.

### Task 6: `get_email`

**Files:**
- Create: `src/mailtext.rs` (body selection, HTML to text, cutting)
- Modify: `Cargo.toml` (`mail-parser = "0.11"`), `src/lib.rs`, `src/tools/mail.rs`, `src/tools/mod.rs`, `tests/mail_tools.rs`

**Interfaces:**
- Input: `{ id: String, max_body_chars?: u32 }`, default 20,000, max 80,000 (above → `invalid_argument`).
- One request, `Email/get` with properties `id, threadId, mailboxIds, keywords, messageId, inReplyTo, from, to, cc, bcc, replyTo, subject, sentAt, receivedAt, size, textBody, bodyValues, attachments`, `bodyProperties: ["partId", "type", "name", "size"]`, `fetchTextBodyValues: true`, `maxBodyValueBytes`: 1,000,000 (the tool cuts afterwards; one setting covers plain and HTML parts).
- Output as in spec section 6. `attachments` entries hold `name`, `type`, `size` only. Address lists cut to 50. An id in `notFound` → `not_found`.
- Produces in `src/mailtext.rs`:
  - `pub struct Part<'a> { pub content_type: &'a str, pub value: &'a str, pub truncated: bool }`
  - `pub struct Body { pub text: String, pub source: &'static str /* "plain" | "html" | "none" */, pub truncated: bool }`
  - `pub fn body(parts: &[Part], max_chars: usize) -> Body`: each `text/html` part through `mail_parser::decoders::html::html_to_text`, other text parts as they are; parts joined by a blank line; `source` is `"html"` when any part was converted, `"plain"` otherwise, `"none"` without parts; cut to `max_chars` characters on a character boundary; `truncated` when cut or when any part arrived truncated.

- [ ] **Step 1: Write failing tests.** Unit (`src/mailtext.rs`): `plain_part_is_kept`, `html_becomes_text_without_tags` (input with `<style>`, `<script>`, `<b>`, a link: output contains the visible words, no `<`, no script or style text; the assertion on what happens to the link target records the library's behaviour, and the result goes into the notes in Task 8), `parts_are_joined`, `cut_is_on_character_boundary` (multi-byte text), `cut_sets_truncated`, `no_parts_is_none`. Integration: `plain_message_in_full`, `alternative_message_returns_plain_side` and `html_only_message_is_text` (Review Focus 3), `attachment_is_metadata_only` (name, type, size; the serialised result contains neither `blobId` nor the blob id returned at import), `huge_body_is_cut` (Review Focus 4: default → 20,000 characters and `body_truncated: true`; `max_body_chars: 80000` → the result text is under 100,000 characters), `non_ascii_body_and_sender`, `unknown_id_is_not_found`, `malformed_id_is_invalid_id`, `max_body_chars_above_max_is_invalid_argument`.
- [ ] **Step 2:** Run `cargo test --lib mailtext && cargo test --test mail_tools` → FAIL.
- [ ] **Step 3:** Implement.
- [ ] **Step 4:** Run both → PASS.
- [ ] **Step 5:** Commit `Add get_email`.

### Task 7: `get_thread` and the log check

**Files:**
- Modify: `src/tools/mail.rs`, `src/tools/mod.rs`, `tests/mail_tools.rs`

**Interfaces:**
- Input: `{ id: String }` (a `thread_id`).
- Two requests: `Thread/get` for the id (in `notFound` → `not_found`); then `Email/get` for the **last 50** of its `emailIds` with the properties of `get_email`. Each message is rendered by the function `get_email` uses, with a body limit of 4,000 characters.
- Output: `{"id","emails":[...],"total","truncated","content_warning"}`, oldest first by `received_at`. When the serialised messages exceed the budget, messages are dropped from the **oldest** end (apply `fit` to the newest-first order, then reverse). `truncated` when `total` exceeds the returned count.

- [ ] **Step 1: Write failing tests:** `thread_lists_three_messages_oldest_first`, `thread_bodies_are_cut_to_4000` (import a reply with a long body into the fixture thread), `unknown_thread_is_not_found`, `email_id_is_not_a_thread_id` (an email id → `not_found`, not an error from Stalwart), and `logs_hold_no_mail_content` (Review Focus 5: after calling all four tools, including a search for a unique word `xylophone-marker`, `captured_logs()` contains neither that word, nor a fixture's marker word, subject, sender address or attachment name, nor the app password or key).
- [ ] **Step 2:** Run `cargo test --test mail_tools` → FAIL.
- [ ] **Step 3:** Implement. If `logs_hold_no_mail_content` fails because of existing logging (for example arguments in an error message), fix the logging, not the test.
- [ ] **Step 4:** Run → PASS.
- [ ] **Step 5:** Commit `Add get_thread`.

### Task 8: Iteration check

- [ ] **Step 1:** `cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test` → all green; record test counts.
- [ ] **Step 2:** Run `cargo test` twice with `STALWART_IMAGE` unset (fresh containers) → green both times.
- [ ] **Step 3:** With the four mail tools and the calendar tools called in parallel from one client (extend `parallel_calls_stay_within_stalwart_concurrency_limit` or add `mail_and_calendar_calls_stay_within_limit` in `tests/mail_tools.rs`): 12 concurrent calls, none fails.
- [ ] **Step 4:** Update `docs/stalwart-notes.md`: a "Mail over JMAP" section with the session facts used, the five permissions, what they are refused, the blob endpoint behaviour, fixture import, the raw-HTML body values, and what `html_to_text` does with links. Generic, no deployment details.
- [ ] **Step 5:** Leak check over the branch: run the maintainer's local leak check over `git log -p main..HEAD`; no deployment-specific names or addresses, no secrets.
- [ ] **Step 6:** Commit `Mail iteration 1 notes`. Stop for the design review with the user; the open decisions of spec sections 3, 4 and 9 are on the agenda.
