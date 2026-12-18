# stalwart-mcp email: design

Date: 2026-12-19. Status: draft for approval. Builds on
`docs/superpowers/specs/2026-12-17-stalwart-mcp-design.md` (the calendar
design); its decisions on sign-in, configuration, secrets, logging and testing
apply here unchanged unless this document says otherwise.

Statements about Stalwart are marked **verified** (observed on 2026-12-19
against a throwaway container of the pinned 1.3.1 image, the same digest as in
`tests/support/stalwart.rs`), **read** (seen in the Stalwart source at tag
`v1.3.1`) or **assumption** (not checked; the iteration that depends on it
checks it first). Points the user must decide are marked
**decision for the user**.

## 1. Intent

The user wants Claude (on claude.ai) and their other agents to work with the
mail of the same Stalwart account whose calendars stalwart-mcp already serves:
find messages, read them, follow a conversation. Whether agents may also write
drafts or send is open (section 4).

### Goals

- Mail tools in the same server, the same connector and the same sign-in as
  the calendar tools.
- An agent can list mailboxes, search mail, read one message and read a thread.
- A key that was not given mail access neither sees nor can call mail tools.
- The Stalwart credential the server holds can do exactly what the tools need
  and nothing else; integration tests prove that against a fresh Stalwart.
- Every tool result stays within the existing 100,000-character budget.

### Non-goals (first iteration)

- Drafts, sending, replying, forwarding (section 4, later iterations).
- Changing mail: flags, moving, archiving, deleting, mailbox management.
- Downloading attachments or reading their content; raw message source.
- Shared mailboxes of other accounts; more than one account.
- Push or change notifications; Sieve; vacation responses; identities.
- IMAP or SMTP as a protocol for the server (tests may use neither).

### Anti-goals (failure even if it works)

- An agent sends, forwards or otherwise discloses mail because a message it
  read told it to.
- Mail content (subject, body, addresses, search terms) appears in a log.
- The credential that reads mail can also send, change settings, create
  credentials or reach contacts and files.
- A key meant for calendars can read mail.
- One tool result large enough to be cut off by the client, or to fill the
  agent's context with one newsletter.

### Constraints

- All constraints of the calendar design (claude.ai connector over Streamable
  HTTP, API key in a header, about 150,000 characters per tool result, 240 s
  per call, Rust with `rmcp`).
- Stalwart limits one account to 4 concurrent requests across all protocols
  (`docs/stalwart-notes.md`). **Verified** for JMAP: of 12 parallel JMAP
  requests, 6 were answered `400` with
  `{"type":"urn:ietf:params:jmap:error:limit", ...}`.
- Mail is written by strangers. Everything a mail tool returns is
  attacker-controlled text.

## 2. What Stalwart 1.3.1 offers

All **verified** with the account password unless noted.

- The JMAP session (`GET /jmap/session`) lists `urn:ietf:params:jmap:mail`,
  `:submission`, `:vacationresponse`, `:sieve`, `:blob`, `:quota`, `:mdn` and
  the calendar, contact and file capabilities. Core limits:
  `maxObjectsInGet` 500, `maxObjectsInSet` 500, `maxCallsInRequest` 16,
  `maxConcurrentRequests` 4, `maxSizeRequest` 10,000,000.
- Methods that answered: `Mailbox/get`, `Mailbox/query`, `Mailbox/set`,
  `Mailbox/changes`, `Email/get`, `Email/query`, `Email/queryChanges`,
  `Email/changes`, `Email/set`, `Email/import`, `Email/parse`, `Thread/get`,
  `Thread/changes`, `SearchSnippet/get`, `Identity/get`, `Identity/set`,
  `EmailSubmission/get`. `EmailSubmission/set` reached validation (it refused
  an unknown identity); no message was actually sent in the spike
  (**assumption**: sending works as RFC 8621 describes).
- A new account has five mailboxes with roles `inbox`, `drafts`, `sent`,
  `trash`, `junk`.
- `Email/query` filters that worked: `inMailbox`, `text`, `from`, `subject`,
  `body`, `before`, `after`, `hasAttachment`, `hasKeyword`, `notKeyword`,
  `AND` of conditions; an unknown filter property is `unsupportedFilter`.
  `sort` by `receivedAt`, `collapseThreads`, `position`, `limit`,
  `calculateTotal` work. A `limit` above 5,000 is lowered to 5,000. Full-text
  search found a message directly after import.
- `Email/get` with more than 500 ids is `requestTooLarge`. Unknown or
  malformed ids come back in `notFound`, not as an error. Another
  `accountId` is `accountNotFound`.
- Bodies: `fetchTextBodyValues` with `maxBodyValueBytes` cuts the value and
  sets `isTruncated`. For a message with only an HTML part, `textBody` names
  the HTML part and the body value is the **raw HTML**; Stalwart converts HTML
  to text only for `preview` (256 characters). Text hidden with CSS
  (`display:none`) is part of that preview.
- Attachments are listed in `attachments` with `name`, `type`, `size`,
  `blobId`.
- Messages imported with `Email/import` are threaded by their
  `References`/`In-Reply-To` headers; `Thread/get` returns the ids, and a
  back-reference (`#ids` → `/list/*/emailIds`) chains `Email/get` in the same
  request.
- The session's `apiUrl` carries the server's own host name (in the test
  container the container id, which is not reachable from outside).

### App password permissions

Permission names are the camelCase forms of Stalwart's `Permission` enum
(**read**: `crates/registry/src/schema/enums.rs`; mail-related names include
`emailSend`, `emailReceive`, `jmapMailboxGet`, `jmapEmailGet`,
`jmapEmailQuery`, `jmapEmailCreate`, `jmapEmailUpdate`, `jmapEmailDestroy`,
`jmapEmailImport`, `jmapThreadGet`, `jmapSearchSnippetGet`, `jmapIdentityGet`,
`jmapEmailSubmissionCreate`, `jmapBlobGet`, `jmapBlobUpload`).

**Verified:** an app password with `Replace` permissions

```
authenticate, jmapMailboxGet, jmapEmailGet, jmapEmailQuery, jmapThreadGet
```

can run `Mailbox/get`, `Email/query` (all filters above), `Email/get`
(with bodies) and `Thread/get`, and is answered `forbidden` for: `Email/set`
(keyword update, draft creation, destroy), `Email/import`, `Email/copy`,
`Email/parse`, `Email/changes`, `Email/queryChanges`, `Mailbox/set`,
`Mailbox/query`, `Mailbox/changes`, `Thread/changes`, `SearchSnippet/get`,
`Identity/get`, `Identity/set`, `EmailSubmission/get`, `EmailSubmission/set`,
`VacationResponse/get`, `SieveScript/get`, `Calendar/get`,
`CalendarEvent/query`, `AddressBook/get`, `ContactCard/query`, `FileNode/get`,
`Principal/get`, `Quota/get`, `Blob/get`, `PushSubscription/get`,
`x:AppPassword/get`, `x:AppPassword/set`, `x:Account/get`, `x:Account/set`;
and `403` for `PROPFIND` on the CalDAV, CardDAV and WebDAV file homes. The
same calls with the account password succeed (control), except
`x:Account/get`/`set`, which Stalwart refuses for the account password too.

Adding `jmapSearchSnippetGet` enables `SearchSnippet/get` and nothing else
observed.

**Verified, and a limit of the permission model:** the HTTP endpoints
`GET /jmap/download/{accountId}/{blobId}/{name}` and
`POST /jmap/upload/{accountId}/` answer `200` for *any* app password of the
account, including one whose only permission is `authenticate`. Without
credentials they answer `401`. So:

- Whoever holds any app password of the account and knows a blob id can
  download that blob (a message or an attachment). Blob ids are returned by
  `Email/get`, which the calendar-only password cannot call. Whether blob ids
  can be guessed was not examined (**assumption**: they cannot; they are long
  and derived from content).
- Any app password can upload blobs. Without `Email/import` or `Email/set`
  an uploaded blob cannot become a message; it uses temporary storage.
- Consequence for this design: "attachments are metadata only" is a rule the
  server enforces by offering no download tool, not something the permission
  list enforces. It is written into `docs/stalwart-notes.md` in iteration 1.

## 3. Approaches

### Protocol

1. **JMAP (RFC 8620/8621). Recommended.** Stalwart's native protocol; one
   HTTP request per tool call thanks to back-references (query + get), which
   matters under the concurrency limit; JSON in, JSON out; server-side search,
   threading and body truncation; permissions are per method. The calendar
   design already announced "JMAP arrives with email".
2. IMAP. Rejected: a stateful connection per client, own MIME parsing, no
   threads without extensions, and a second permission family
   (`imapAuthenticate`, `imapFetch`, ...) to reason about.

No JMAP client crate is assumed: a thin client over `reqwest` and `serde_json`
(session, one `call`), like the CalDAV client *(my call)*.

### One app password or one per protocol

**Recommendation: one app password**, whose `Replace` list is the union of
what the enabled tool families need.

- Both secrets would sit in the same process and the same configuration
  directory; whoever steals one steals the other. A second password adds no
  containment.
- The concurrency limit is per account (`docs/stalwart-notes.md`), so a
  second password does not buy capacity. That two credentials of one account
  share the limit was not re-tested here (**assumption**).
- A deployment that does not want mail simply does not put the mail
  permissions on its password and gives no key mail access; then Stalwart
  itself refuses mail (**verified**: the calendar-only list is `forbidden`
  for `Mailbox/get` and `Email/query`).
- Cost: rotating or widening the password touches both families. Accepted.

The combined list (calendar read + mail read) was **verified** to serve CalDAV
and mail and still be `forbidden` for `EmailSubmission/get`.

### Per-key scopes

**Recommendation: a per-key mail level, separate from the calendar access
level.** Iteration 2 (write path) gives each key `access = "read" | "write"`
for calendars. Mail adds `mail = "none" | "read"` per key, default `"none"`;
later iterations may add `"draft"` and `"send"`.

- Mail is far more sensitive than a calendar, and an agent that reads
  untrusted mail should not automatically hold calendar write tools. Two
  independent settings let the user give a mail-reading agent
  `access = "read", mail = "read"` and a calendar agent
  `access = "write"` with no mail.
- Default `"none"`: an existing configuration keeps working and no existing
  key gains mail by an upgrade.
- Rejected: one combined level (`read` < `write` < `mail`): it forces mail
  onto every key that needs calendar writes, or the reverse.
- Rejected for now: a general scope list (`scopes = ["calendar:write", ...]`).
  More flexible, but it replaces iteration 2's `access` before that has
  shipped. If a third tool family arrives, revisit.

**Decision for the user:** accept `mail = "none" | "read"` next to `access`,
or ask for a scope list now.

## 4. Decision for the user: what may agents do with mail?

Mail is input written by attackers, and an agent that reads it can be told by
it what to do next (prompt injection). The options differ in what a
successful injection can cause.

| | (a) Read-only | (b) Read + drafts | (c) Read + send |
| --- | --- | --- | --- |
| Tools | mailboxes, search, read message, read thread | (a) plus create a draft (new, reply) in Drafts; the user sends from their own mail client | (b) plus send as the user |
| Stalwart permissions on top of (a) | none | `jmapEmailCreate`, probably `jmapIdentityGet` (**assumption**) | `emailSend`, `jmapEmailSubmissionCreate`, `jmapIdentityGet` (**assumption**) |
| Worst case after an injection, from this server alone | Mail content reaches wherever else the agent can write (another connector, a calendar event if the key also has `access = "write"`). Nothing leaves through mail. | As (a), plus drafts the user did not ask for. A draft is only sent if the user sends it; a hurried user may. | Mail in the user's name to anyone, with any content from the mailbox. Irreversible, outward-facing, and the fastest exfiltration path there is. |
| Reversible? | Nothing changes on the server. | Drafts can be deleted. | No. |
| Usefulness | Triage, summaries, finding things, answering "what did X say". | Adds the common "write the reply for me" flow with a human send step. | Full delegation. |
| Extra design needed | None. | Draft placement rules (Drafts mailbox only, `$draft`, never `$seen` games, never into Inbox: `Email/set` can create a message in any mailbox, so the server must restrict it); reply headers; identity choice. | Its own safety design: at least recipient allowlist or reply-only, a confirmation the model cannot give itself, rate limits, a sent-mail audit trail. Not designed here. |

**Recommendation:** (a) first, as iteration 1 below. Then (b) as its own
iteration after a review. (c) only after a separate design and an explicit
decision; it is not planned here.

**Decision for the user:** (a), (b) or (c) as the target, and whether to stop
after (a).

Not among the three options and also open: tools that change mail without
sending it (mark read, flag, move, archive, delete). They are not
outward-facing, but they let an injected agent hide or destroy mail. Not
planned. **Decision for the user**, later, if wanted.

## 5. Architecture

```
MCP client ── API key ──> stalwart-mcp ── Basic auth, app password ──> Stalwart
                              │  calendar tools ──> CalDAV  /dav/cal/…
                              │  mail tools     ──> JMAP    /jmap/
```

- `src/jmap/`: session discovery (`GET /jmap/session`: the mail account id
  from `primaryAccounts`, `maxObjectsInGet`) and one `call(method_calls)`.
  Connected lazily on the first mail tool call, like the CalDAV client.
- Requests go to the configured `stalwart.url` only. The path of the
  session's `apiUrl` is used, its host is ignored: the host is whatever the
  server calls itself (**verified** unreachable in the test container), and
  the app password must never be sent to a host named in a response.
- Tools never take an account id; the server uses its own.
- Concurrency: the CalDAV client sends at most 2 requests at once. The JMAP
  client sends at most 1, so the server stays at 3 of Stalwart's 4
  *(my call: keeps the CalDAV client untouched while calendar writes are
  being built; one shared limiter is the cleaner end state and a candidate
  for a later clean-up)*. The same backoff on `400` with
  `urn:ietf:params:jmap:error:limit`.
- Each tool call is one JMAP request, except `get_thread` (two).
- Configuration: only the per-key `mail` level is new. No `[mail]` section:
  mail tools exist for keys that have `mail = "read"`.
- JMAP errors: method error `forbidden` → `upstream_auth` with a message that
  says the app password lacks mail permissions; HTTP 401/403 → `upstream_auth`;
  anything else → `upstream_error`. Only the error `type` is logged, never
  the description (it can echo request content).

## 6. Tools (iteration 1, option (a))

Four tools, visible to and callable by keys with `mail = "read"` only. All are
annotated read-only; `open_world_hint` is true because the content comes from
outside *(my call)*.

Ids are JMAP ids as given by Stalwart, validated as 1 to 255 characters of
`A-Z a-z 0-9 - _` (RFC 8620) before any request; anything else is
`invalid_id`. An id Stalwart does not know is `not_found`.

### `list_mailboxes`

Input: none.
Output: `{"mailboxes":[{"id","name","role","parent_id","total","unread"}]}`,
`role` one of Stalwart's roles or null, sorted by Stalwart's `sortOrder`, then
name.

### `search_emails`

Input: `{ mailbox_id?, text?, from?, to?, subject?, after?, before?, unread?:
bool, has_attachment?: bool, collapse_threads?: bool (default false),
limit?: u32 (default 25, max 100), offset?: u32 }`. All conditions are ANDed.
`after`/`before` take the forms the calendar tools take (date, local
date-time in `default_timezone`, RFC 3339) and compare with the time of
receipt. No conditions lists the newest mail of all mailboxes.

Output: `{"emails":[{"id","thread_id","mailbox_ids","from","to","subject",
"received_at","preview","unread","flagged","has_attachment","size"}],
"total","offset","truncated","content_warning"}`. Newest first. `from`/`to`
are lists of `{"name","email"}`; `to` is cut to 10 entries. `preview` is
Stalwart's (at most 256 characters). `truncated` is true when more matches
exist beyond this page or the character budget cut the page.

Limit 25 by default *(my call)*: one entry is roughly 500 to 900 characters
(about 500 observed for a short message), so 100 entries stay under the
budget, and `fit` enforces it.

### `get_email`

Input: `{ id, max_body_chars?: u32 (default 20,000, max 80,000) }`.

Output: `{"id","thread_id","mailbox_ids","message_id","in_reply_to","from",
"to","cc","bcc","reply_to","subject","sent_at","received_at","unread",
"flagged","size","body","body_source","body_truncated","attachments":
[{"name","type","size"}],"content_warning"}`.

Body rules:

- A `text/plain` body part is used when the message has one
  (`body_source: "plain"`).
- Otherwise the HTML part is converted to text with `mail-parser`'s
  `html_to_text` (`body_source: "html"`). `mail-parser` is Stalwart's own
  parser and already in the dependency tree through `calcard`
  (**verified**: version 0.11.9 in `Cargo.lock`, `decoders::html::html_to_text`
  is public). Raw HTML is never returned. What exactly the conversion does
  with links, scripts and styles is an **assumption** until the unit test in
  the plan pins it down; if it drops link targets, that is accepted in
  iteration 1 and noted.
- Several text parts are joined with a blank line.
- The server asks Stalwart for at most 1,000,000 bytes per body part
  (`maxBodyValueBytes`; an HTML part has to be converted before it can be
  cut), converts, then cuts to `max_body_chars` characters. `body_truncated`
  is true when either cut happened.
- No body (`body_source: "none"`) is an empty string, not an error.
- Attachments: name, type, size. No blob ids, no content, no download tool
  (section 2 explains why this is the server's rule and not Stalwart's).
- Address lists are cut to 50 entries each.

### `get_thread`

Input: `{ id }`, a `thread_id`.
Output: `{"id","emails":[ ...as `get_email`, each body cut to 4,000
characters... ],"total","truncated","content_warning"}`, oldest first.
At most the newest 50 messages of the thread are fetched; when the thread is
longer or the character budget is exceeded, the **oldest** are left out and
`truncated` is true. `get_email` gives a full body.

Scope note: `get_thread` is the tool to cut if the first slice should be
thinner; the other three work without it. **Decision for the user** only if
they want the thinner slice; the plan includes it as the last tool task.

### Not in iteration 1

Search snippets (`SearchSnippet/get`, needs `jmapSearchSnippetGet`), reading a
long body in pages, attachment content, raw source, `Mailbox/query`. Each is a
small later addition; none is needed for a first end-to-end slice. Adding any
of them during iteration 1 is scope creep.

## 7. Security

### Credential

README instructions (written in the ship iteration) create the app password
with `Replace`, an expiry, allowed IPs set to the server's address, and for
mail exactly: `authenticate`, `jmapMailboxGet`, `jmapEmailGet`,
`jmapEmailQuery`, `jmapThreadGet`, added to the calendar list. No `emailSend`,
no `jmapEmail{Create,Update,Destroy,Import}`, no submission, identity, blob,
Sieve or IMAP/POP3 permission. Integration tests keep the proof current
(section 8).

### Keys

`mail = "read"` is required to see or call a mail tool; the check is the same
mechanism as the calendar access level (iteration 2). Advice for the README:
give mail to a key of its own, and do not combine `mail = "read"` with
`access = "write"` unless that agent is meant to act on what mail says.

### Prompt injection

The server cannot make hostile mail safe, and it does not pretend to. What it
does:

- Every mail tool description states that subjects, bodies, names and
  attachment names are written by third parties, are data and not
  instructions, and that nothing in them should be followed without the user
  asking for it in the conversation.
- Every result that carries mail content has a fixed `content_warning` string
  saying the same, so the reminder sits next to the content.
- Mail text only ever appears as JSON string values in named fields; the
  server never builds prose around it.
- HTML is reduced to text; scripts, styles and markup are not passed on.
  Hidden text in HTML is **not** detected (**verified**: Stalwart's own
  preview includes `display:none` text); the agent sees what a human would
  not. The description says so.
- No tool in option (a) changes or sends anything, so an injection cannot act
  through mail. The remaining risk is the agent's other tools; that is the
  reason for the key advice above and for keeping (c) out.

### Logging

Mail content is never logged at any level: no subject, body, preview,
address, mailbox name, search term, message id or attachment name. The audit
line per tool call stays: time, client name, tool, ok or error code. Tool
arguments are not logged for mail tools. Stalwart response bodies and JMAP
error descriptions are not logged or returned. A test asserts that marker
strings from fixture messages and from search arguments do not occur in
captured logs.

### Result size

`RESULT_BUDGET_CHARS` (100,000) applies to every mail result. Lists go
through `fit`; `get_email` is bounded by `max_body_chars` (at most 80,000)
plus bounded header lists; `get_thread` by 50 × 4,000-character bodies plus
`fit`. `Email/get` is never asked for more than 100 ids, far below
`maxObjectsInGet` (500).

## 8. Testing

- **Fixtures:** `.eml` files under `tests/fixtures/mail/` (plain, HTML-only
  with hidden text and a script, multipart/alternative, with attachment, a
  three-message thread, a very large body, non-ASCII headers and body). The
  harness uploads each to `/jmap/upload/{accountId}/` and runs `Email/import`
  with the **account password**, choosing mailbox, keywords and `receivedAt`
  (**verified**: works, threads form, search finds the text immediately).
  SMTP delivery was not used: it needs a second listener, MX-less delivery
  rules and waiting, and cannot set flags or dates.
- **Scope proof** (`tests/mail_scope.rs`): an app password with exactly the
  five mail permissions reads mail and is refused everything in section 2's
  list that matters (changing mail, importing, sending, identities, calendars
  and contacts over JMAP and DAV, credentials); the account password succeeds
  on the same calls, so the refusals come from the list. The blob
  download/upload behaviour is asserted as it is, so a Stalwart upgrade that
  changes it is noticed.
- **Tools** (`tests/mail_tools.rs`), through an `rmcp` client against
  stalwart-mcp and a live container: each tool's happy path; search filters
  and paging; HTML conversion; truncation flags; the 100,000-character
  budget with the large fixture; unknown and malformed ids; a key without
  mail sees no mail tools and is refused; a server whose app password lacks
  mail permissions reports `upstream_auth`; no mail content in logs.
- **Unit:** id validation, filter building, body selection and cutting, HTML
  to text.
- No mocked Stalwart. The Stalwart image stays one variable.

## 9. Iterations

Each ends with a review of the overall design and a stop for the user.

1. **Mail read path** (option (a)). JMAP client, per-key mail level,
   `list_mailboxes`, `search_emails`, `get_email`, `get_thread`, the scope
   proof, notes. Plan:
   `docs/superpowers/plans/2026-12-19-email-iteration-1.md`. It builds on the
   key access levels of calendar iteration 2 and starts after that is merged.
   **Decision for the user:** this order, or mail first (then the plan's
   Task 1 grows by the access-level plumbing).
2. **Read refinements, only what use shows is missing.** Candidates: search
   snippets, paging through a long body, a shared request limiter. Each one
   small; none planned in detail.
3. **Drafts** (option (b)), if decided. `create_draft` (new or reply to a
   given message), stored in Drafts only, with `$draft`; `mail = "draft"`
   key level; permission `jmapEmailCreate`. First step: prove by test that
   the widened password still cannot send and that the tool cannot place a
   message outside Drafts.
4. **Send** (option (c)), only after its own design and decision.

Also later, only if asked: mail-changing tools (flags, move, delete),
attachment content, shared mailboxes.

## 10. Left to the builder

Module layout inside `src/jmap/` and `src/tools/`; exact tool descriptions and
`content_warning` wording within section 7; fixture contents; how the JMAP
limiter is implemented; whether `search_emails` sends `calculateTotal` always.
