# Stalwart notes

What stalwart-mcp relies on in Stalwart. The tests run against 1.3.2
(`stalwartlabs/stalwart:v1.3.2`, digest in `tests/support/stalwart.rs`) and
pass against 1.3.1 as well (`STALWART_IMAGE`).

Provenance: **[T]** a test in this repo checks it against a live container;
**[R]** checked by an independent review on a 1.3.1 container or in Stalwart's
source at tag v1.3.1, not re-checked by a test here; **[O]** observed on a
1.3.1 test container while building, with no test that pins it.

## A fresh server for tests

`tests/support/stalwart.rs` does this for every test container [T]:

1. `docker create` the image with `STALWART_RECOVERY_ADMIN=admin:<random>` and
   the loopback port mapping `127.0.0.1::8080`. The entrypoint is wrapped in
   `timeout 900` so a container left behind by a crashed test process stops by
   itself; `--rm` deletes it.
2. Copy a minimal `/etc/stalwart/config.json` into it before starting:
   `{"@type":"RocksDb","path":"/var/lib/stalwart/"}`, with mode 0644
   (`docker cp` keeps the mode; Stalwart runs as uid 2000 and exits with
   "Permission denied" on a 0600 file [R]). Without this file Stalwart starts
   in bootstrap mode (setup through the web UI only).
3. Start it and poll `GET /jmap/session` as `admin` until it answers 200. With
   a configuration file and `STALWART_RECOVERY_ADMIN` set, the server starts
   normally (not in recovery mode); the HTTP listener on 8080 serves JMAP and
   CalDAV. It logs a warning that the recovery administrator is set.
4. As `admin`, one JMAP request with `urn:stalwart:jmap`: `x:Domain/set`
   create `{"name": "example.com"}`, then `x:Account/set` create two users
   (`alice`, `bob`) with `"roles": {"@type": "User"}` and a random password.
5. As alice, `x:AppPassword/set` create `{"description": ..., "expiresAt":
   <RFC 3339>, "permissions": {"@type": "Replace", "permissions": {...}}}`.
   The response holds the generated `secret` (40 characters) once. An account
   may hold at most five app passwords, expired ones included [R].
6. Poll `PROPFIND` depth 0 on the calendar home with the app password until 207.

Settings changed at runtime over `x:WebDav/set` took effect only after a
restart [R].

## CalDAV

- Discovery: `/.well-known/caldav` → 307 to `/dav/cal`. Principal
  `/dav/pal/alice%40example.com/`, calendar home
  `/dav/cal/alice%40example.com/`; a new account has one calendar,
  `default/` [T].
- Permission names in JSON are camelCase forms of Stalwart's `Permission`
  enum (`DavCalGet` → `davCalGet`).
- **Stalwart re-serialises every object it stores** [R]: what GET and REPORT
  return is its own writer's output, not the bytes a client sent (RRULE parts
  reordered, `VALUE=` moved last, repeated parameters merged, commas escaped in
  unknown TEXT values, …). Unknown components and properties are kept.
- ETags are strong and quoted (`"688791886"`); a REPORT `getetag` equals the
  GET `ETag`. Unquoted or `W/` forms get 412 [R], so stalwart-mcp normalises
  the caller's etag and always sends the quoted form [T].
- PUT returns an `ETag` on create and change; it is missing when the stored
  view differs from the submission or nothing changed, so stalwart-mcp falls
  back to a GET [R].
- Stalwart sets neither `SEQUENCE` nor `DTSTAMP` on CalDAV writes outside
  scheduling; stalwart-mcp maintains them [R].

### Write refusals

| Stalwart answers | Means | stalwart-mcp returns |
| --- | --- | --- |
| 412, empty body | stale `If-Match` | `conflict` [T] |
| 412, empty body | `If-None-Match: *` on an existing name (a create; names are twelve random letters and digits, 71 bits) | nothing is overwritten [T]; the client reports a conflict, and `create_event` and `create_task` try one other name before they return `upstream_error` [T] |
| 412 with `<D:error>` (`supported-calendar-data`, `max-resource-size`, `valid-calendar-data`, …) | invalid or oversized data | `invalid_argument` naming the condition [T] |
| 403 with `<D:error>` (`no-uid-conflict`, `supported-calendar-component`, …) | UID changed or taken, wrong component for the calendar, too many attendees | `invalid_argument` naming the condition [T] |
| 403 without a body | permission missing | `upstream_error` ("Stalwart refused this change") |
| 409 | collection missing | `not_found` |
| 507 | over quota | `invalid_argument` |
| 503 with `Retry-After` | store contention | retried |

Limits on a fresh server [R]: `maxICalendarSize` 524288 bytes, `maxAttendees`
100, `maxAttachmentsSize` 5242880, DAV `maxRequestSize` 26214400.

### Result truncation

A REPORT stops at `x:WebDav` `maxResults` (default 2000) [R]. Stalwart then
adds a response for the collection with status 507 and
`<D:number-of-matches-within-limits/>`; stalwart-mcp turns it into
`truncated: true` and a warning [T].

The limit counts what matches the query. `list_tasks` therefore asks for tasks
by status, so that completed ones do not use up the limit of the open ones
[T: `tests/task_limit.rs`]:

- `text-match` on `STATUS` works, also with `negate-condition`, and ignores
  case. It matches only a task that has a `STATUS`; `is-not-defined` finds the
  others. Open tasks take these two queries.
- A series matches when any of its components does, so each task's own status is
  checked again.
- `maxResults` is read when the settings are loaded: a change over JMAP takes
  effect after `x:Action/set` with `ReloadSettings`.

## App password

Minimum set, enough for every tool [T]: `authenticate`, `davCalPropFind`,
`davCalGet`, `davCalQuery`, `davCalPut`, `davCalDelete`. Not granted:
`calendarSchedulingSend`, principal search and sync (`davPrincipalList` would
list all accounts if an administrator enabled directory queries [R]), and
everything outside CalDAV calendars.

- The `davCal*` permissions cover every calendar object, VEVENT and VTODO
  alike: the one app password of the tests reads and writes both [T]. They
  are one per WebDAV method (`DavCalGet`, `DavCalPut`, `DavCalDelete`, …);
  none names a component [R: the `Permission` enum in
  `crates/registry/src/schema/enums.rs` at v1.3.1]. An app password cannot
  be limited to events or to tasks; stalwart-mcp enforces a key's calendar
  and tasks levels itself [T: `tests/levels.rs`].
- One calendar object holds one kind: a PUT with a VEVENT and a VTODO is
  refused (412, `valid-calendar-object-resource`) [T]. A VJOURNAL or a
  VFREEBUSY alone is stored [T: VJOURNAL; O: VFREEBUSY]; stalwart-mcp gives
  such an object only to keys with both levels.
- `Replace` is intersected with the account's own permissions and cannot
  exceed them; creating one with permissions the account lacks is refused [R].
- `davCalDelete` also deletes whole non-default calendars (DELETE on a
  collection, no `If-Match` needed) [R]. Permissions cannot withhold that;
  stalwart-mcp refuses collection hrefs itself [T].
- The account's own password can read each app password's permission list,
  `expiresAt` and `allowedIps` (`x:AppPassword/query` + `/get`, secret
  masked); the app password itself cannot [R].
- `expiresAt` gives 401 from the moment of expiry; an `allowedIps` mismatch
  gives 403 [R]. **Every failed authentication counts toward Stalwart's ban:
  `authBanRate` 100 per day, ban period unset (until an administrator lifts
  it), for every client from that address** [R]. stalwart-mcp therefore stops
  calling Stalwart for 30 minutes after a 401 or 403, for CalDAV and JMAP
  alike. After the pause exactly one request is sent to find out; the others
  are refused until it has been accepted, and a rejected one starts the pause
  again [T: `tests/auth_latch.rs`]. A wrong password thus costs at most 3
  failed logins when it is first met (the requests in flight) and then one
  per pause, 48 a day. That is under the ban rate only as long as little else
  fails from the same address: each restart of stalwart-mcp forgets the pause
  and can add 3 more. The server does not know when the app password
  expires: the pause is all that bounds the failed logins of an expired one.
- Stalwart's blob endpoints (`/jmap/download/…`, `/jmap/upload/…`) ignore the
  permission list: any app password of the account can fetch a blob whose id
  it knows [T]. The calendar-only password cannot list mail, so it cannot
  learn mail blob ids, but "a stolen server exposes only calendars" holds only
  as far as blob ids stay unknown.

### Go/no-go: the app password is calendar-only

`tests/app_password_scope.rs` [T]: with the `Replace` list, Stalwart answers
`forbidden` to JMAP `Mailbox/get` and `Email/query` and to `x:AppPassword/set`,
and 403 to a PUT into another account's calendar; the account password reads
mail and an `Inherit` app password is not refused. Result: **go**. (The
`x:Account/set` refusal has no positive control: the account password is
refused too [R].)

### Scheduling

alice `PUT`s an event she organises with bob as attendee [T]: with alice's own
password the invitation reaches bob (the control); with the app password the
PUT is accepted (201) and nothing reaches bob. The control uses a date 30
days ahead: Stalwart sends nothing for events that have ended [R].

- `SCHEDULE-AGENT=CLIENT/NONE` is honoured; `Schedule-Reply: F` suppresses
  scheduling on DELETE only [R].
- An event with attendees stored without scheduling has no schedule tag; a
  later edit by a client that may schedule sends invitations then [R]. One more
  reason the tools refuse items with attendees.
- A VALARM whose `SUMMARY` or `DESCRIPTION` contains `@email` is treated as an
  email alarm [R]; alarms stalwart-mcp writes say `Reminder`.

## Contacts over CardDAV

RFC 6352. Checked with 1.3.2 and 1.4.0; `tests/contacts_tools.rs` holds the
tests.

- **Discovery.** `/.well-known/carddav` redirects to `/dav/card/`, which answers
  any login that Stalwart accepts, also one without a permission for contacts
  [O]. A fresh account has one address book, `default`.
- **Permissions** [O]: `davCardPropFind`, `davCardGet` and `davCardQuery` to
  read, `davCardPut` and `davCardDelete` to change. Each of them is needed.
- **Two kinds of 403** [O]. Without the permission a request gets an empty
  403, which does not count as a failed login: after 130 in a row the account
  still answered. A login that is refused (an `allowedIps` mismatch, or no
  `authenticate`) gets a 403 with a JSON problem, and after about 100 of them
  the address is blocked. The contacts client pauses every tool only after the
  second kind [T]; the CalDAV client does so after either.
- **A stored card is not kept as text.** Stalwart parses it and writes it out
  for each request: as vCard 4.0, or as 3.0 for `Accept: text/vcard;
  version=3.0` [T]. Types are merged (`TYPE=CELL,VOICE,pref`), a photo becomes a
  `data:` URI. Groups (`item1.TEL` with `item1.X-ABLabel`), `X-` lines and their
  parameters stay. A card read, changed in one line and stored again comes
  back with only that line changed [T]. One malformed line was found that is
  not: of two `PREF` on a line, the second storing keeps one [O].
- **Of two cards in one text the first is stored** [O].
- **Birthdays without a year** are 1604 with `X-APPLE-OMIT-YEAR=1604` when they
  come from an Apple device; the parameter stays [T]. `update_contact` writes
  them the same way.
- **Search.** Every contact written is in the next `addressbook-query` [T].
  `address-data` with `prop` elements returns those lines only; 500 contacts
  took 4 ms [O]. Above `maxResults` (2,000) the answer is cut and has a 507 for
  the address book [O]. A `text-match` found 11 (1.3.2) and 1 (1.4.0) of 111
  contacts it should have found [O], so `search_contacts` does not use it.
- **Conditions hold.** In 100 races each between two `PUT`s and between a
  `DELETE` and a `PUT`, with `If-Match`, never were both accepted [O].
- **Errors** [O]: a UID another card has is 403 `no-uid-conflict`, a card above
  524,288 bytes 412 `max-resource-size`, and text that is no vCard 412
  `supported-address-data`.
- **JMAP for Contacts was tried and dropped.** On 1.3.2 `ContactCard/set`
  deleted a labelled `ORG` and `TITLE` with any change, and a `TEL` whose own
  label was replaced by a type; 1.4.0 did not [O]. On both, `ifInState` let a
  `PUT` with `If-Match` be overwritten in 2 to 3 of 100 races [O].
- How Apple's Contacts shows a changed card was **not tested**.

## Mail over JMAP

The mail tools use JMAP (RFC 8620/8621) with the same app password as CalDAV.
`list_mailboxes`, `search_emails`, `get_email` and `get_thread` only read;
`create_draft`, `delete_draft`, `organize_email` and `send_draft` are under
"Writing and sending" below.

### Session

- `GET /jmap/session` with Basic auth. stalwart-mcp keeps
  `primaryAccounts["urn:ietf:params:jmap:mail"]` (the account id) and the
  **path** of `apiUrl` [T]. Core limits on a fresh server:
  `maxObjectsInGet` 500, `maxCallsInRequest` 16, `maxConcurrentRequests` 4,
  `maxSizeRequest` 10,000,000 [O].
- `apiUrl` names the host the server calls itself (in a container, its id),
  which a client may not be able to reach [O]. stalwart-mcp joins the path
  onto the configured URL, never sends the app password to a host named in a
  response, and does not follow redirects [T]. Like the CalDAV client it
  sends nothing over plain http when the configured URL is https [T].
- **The session depends on the credential** [T]: `primaryAccounts` and
  `accountCapabilities` list only the capabilities the credential has
  permissions for. A calendar-only app password gets a session without a
  mail account, so stalwart-mcp reports `upstream_error` ("missing a
  permission") before any mail method is called. `capabilities` at the top
  level lists everything regardless.
- A 401 or 403 trips the same pause as for CalDAV (above): no JMAP request is
  sent while it lasts [T]. A method refused as `forbidden` and a session
  without a mail account do not: those are successful logins [T].
- Response bodies are read up to 32 MiB, like CalDAV's [T].
- JMAP sends one request at a time and retries the `maxConcurrentRequests`
  refusal like CalDAV, so the server uses at most 3 of the account's 4 slots
  [T].

### App password for mail

On top of the calendar set, exactly [T]: `jmapMailboxGet`, `jmapEmailGet`,
`jmapEmailQuery`, `jmapThreadGet` (and `authenticate`).

`tests/mail_scope.rs` [T]: a password with only these reads mailboxes,
searches (`Email/query`), reads messages with bodies and threads. It is
answered with the method error `forbidden` for

- changing mail: `Email/set` (keyword, create a draft, destroy),
  `Email/import`, `Mailbox/set`;
- sending: `Identity/get`, `Identity/set`, `EmailSubmission/get`,
  `EmailSubmission/set`;
- other data: `Calendar/get`, `CalendarEvent/query`, `AddressBook/get`,
  `ContactCard/query`, `FileNode/get`, `SieveScript/get`,
  `VacationResponse/get`;
- credentials: `x:AppPassword/get`, `x:AppPassword/set`;

and with 403 for `PROPFIND` on the CalDAV, CardDAV and file homes. The
account password runs the same calls without being refused (the control), and
the calendar-only password is `forbidden` for `Email/get`. Result: **go**.

**Limit of this proof:** it covers JMAP and DAV over HTTP. Whether a password
with these permissions is refused on IMAP, POP3, ManageSieve and SMTP
submission is **not tested here** (the test container opens only the HTTP
listener). The list holds none of the permissions those protocols have of
their own (such as `imapAuthenticate`, `imapFetch`, `emailSend`, named in
the email design from Stalwart's source), so a refusal is expected; treat it
as unverified until a
test or a manual check against a server with those listeners confirms it.

**Blob endpoints are not covered by permissions** [T]:
`GET /jmap/download/{accountId}/{blobId}/{name}` and
`POST /jmap/upload/{accountId}/` answer 200 for the mail password and for the
calendar-only password alike, and 401 without credentials. Whoever holds any
app password of the account and knows a blob id can fetch that blob (a whole
message or an attachment). So "attachments are metadata only" is a rule
stalwart-mcp keeps by returning no blob ids and offering no download; the
permission list does not enforce it. An uploaded blob cannot become a message
without `Email/import` or `Email/set`.

### Reading

- A new account has mailboxes with the roles `inbox`, `drafts`, `sent`,
  `trash`, `junk` [T].
- `Email/query` filters used: `inMailbox`, `text`, `from`, `to`, `subject`,
  `after` (inclusive), `before` (exclusive), `hasAttachment`, `hasKeyword`,
  `notKeyword`, under `AND`; `sort` by `receivedAt`, `collapseThreads`,
  `position`, `limit`, `calculateTotal`; `Email/get` chained with a
  back-reference in the same request [T]. With `collapseThreads`, `total`
  counts threads [T]. `inMailboxOtherThan` with the Junk mailbox's id keeps
  Junk out of a search [T]; `search_emails` does that unless asked otherwise,
  and marks Junk messages `in_junk`. Which mailbox is Junk, and which has the
  role a call names, is read with a `Mailbox/get` of its own and kept for a
  minute. A search reads the mailboxes once more along with the matches and, if
  a role has moved since, asks again; `organize_email` reads them anew before
  each change.
- **Search lags behind delivery** [T: the test setup has to wait]: Stalwart
  indexes a new message for search in the background. Right after an import,
  filters on `text`, `from`, `to` and `subject` missed it (about 100 ms
  later they found it), while an unfiltered query and the mailbox, keyword
  and attachment filters saw it at once.
- **How text matches** [T, on 1.3.2 and 1.4.0, with Stalwart's built-in search
  index]. A condition on `text`, `from`, `to` or `subject` matches whole words
  without regard to case: `sket` does not find `Sketch`. All words of the value
  have to be there, in any order, for `text` in any of its fields; there is no
  "or" and no exclusion. A word next to `.`, `-`, `@`, `_` or `/` stands for
  itself, so `shop` finds `mail-shop.example`.
  - A value that is one word and ends in `*` matches the start of a word
    (`sket*`). In `text` that works for one of several words too, in the other
    three it finds nothing then, and neither does `no-rep*`. A `*` anywhere else
    does nothing.
  - `text` and `subject` also match other forms of a word by its stem
    (`invoice` and `invoices`; `Haus` and `Häuser` in a message Stalwart takes
    for German); `from` and `to` do not.
  - Double quotes around the value of `subject` or `text` ask for the words in
    exactly this order and form. For names and addresses the order stays free.
  - Accents count: `muller` does not find `Müller`.
  - `text` covers the sender, To, Cc, Bcc, the subject, the body (with text
    hidden by CSS, which the tools do not show) and the content of text
    attachments, but not the names of attachments or other headers.

  With PostgreSQL, MySQL, Elasticsearch or Meilisearch as the search store,
  that store does the matching
  ([Stalwart's documentation](https://stalw.art/docs/storage/fts)); not tested.
- `Email/query` with `inMailbox` of an unknown id answers an empty result, not
  an error [O]; `search_emails` reads the mailboxes in the same request, for
  their names and to return `not_found` [T].
- An unknown id in `Email/get` comes back in `notFound`, not as an error [T].
- **`Thread/get` accepts a message id** [O]: asked for a message's id it
  answers with that message's thread under the id asked for, with nothing in
  `notFound`. `get_thread` checks the `threadId` of the messages it gets and
  returns `not_found` otherwise [T].
- Messages imported with `Email/import` are threaded by `References` /
  `In-Reply-To`, also when a reply is stored before the message it answers,
  and a thread's `emailIds` are oldest first by `receivedAt` whatever the
  order of import [T]. `get_thread` relies on that to pick the newest 50 of a
  longer thread and sorts what it returns by time of receipt itself.
- Bodies: with `fetchTextBodyValues`, a message that has only an HTML part
  gets that part in `textBody`, and its body value is the **raw HTML**; a
  `multipart/alternative` message gets its plain part there and its HTML
  part in `htmlBody` (`fetchHTMLBodyValues`) [T]. **stalwart-mcp reads the
  HTML side when a message has one** (`body_source: "html"`): it is what a
  person reading the message is shown, so a plain side saying something else
  would otherwise be all the agent sees. The plain side of such a message is
  not shown. Stalwart lists every HTML part of a `multipart/alternative` in
  `htmlBody` (and every plain part in `textBody`) [T]; a mail client shows
  the last alternative it can (RFC 2046), so stalwart-mcp reads the
  `bodyStructure` and keeps, within one `multipart/alternative`, only the
  last branch of the kind in use. Parts outside an alternative are all read. A draft
  that is not one plain text part (a second version, HTML, an attachment)
  is not sent at all (`not_sendable`) [T]. Stalwart turns HTML
  into text only for `preview` (at most 256 characters), and that preview
  includes text hidden with CSS (`display:none`) [O]. stalwart-mcp therefore
  does not pass that preview on: `search_emails` fetches the first 32,768
  bytes of each text part and makes its own from the visible text [T]. Body
  values arrive with LF line ends [T]. `maxBodyValueBytes` cuts a value and
  sets `isTruncated`; stalwart-mcp asks for at most 1,000,000 bytes per
  part in `get_email`, 128,000 in `get_thread` and 32,768 in `search_emails`,
  and cuts after converting.
- **One message can make an answer larger than the 32 MiB stalwart-mcp
  reads** [T: `tests/mail_bombs.rs`]: `fetchTextBodyValues` returns a value
  for every text part, each up to `maxBodyValueBytes`, and JSON writes a
  control character in six bytes and a quote in two. A 5.8 MB message of 175
  parts of U+0001, a 17 MB one of 520 parts of quotes, or a conversation of
  50 replies of 128 KB each took `search_emails`, `get_thread` and
  `get_email` down with it. Stalwart accepts messages of 100 MB over SMTP
  [R]. So the tools read in two steps:
  1. the messages without body values (`bodyProperties`: `partId`, `type`,
     `name`, `size`), which says how many text parts each has;
  2. the values, in one request, with `maxBodyValueBytes` set so that all
     values together are at most 4 MiB (24 MiB at six bytes each): 4 MiB
     divided by the number of values, and never more than the tool wants.
  A message with more than 1,000 text parts is shown without text and with
  `too_large: true`; on a page or in a thread (more than one message in the
  call) the limit is 20 parts, the number that is converted of a message
  anyway, and `get_email` still reads such a message. Should an answer still be too large (headers alone can
  be: very many parts, recipients or attachments), each message is asked
  for alone, and one that is too large by itself is marked `too_large:
  true`, at worst as an entry of nothing but its id
  [T, against a stand-in]. The same holds for drafts; `send_draft` refuses a
  draft whose text was not read whole (`not_sendable`) [T]. `send_draft`
  checks a stored draft with the function `create_draft` checks its input
  with (`check_text` in `src/tools/mail_write.rs`); body values arrive with
  LF line ends, so a draft another mail client wrote with CRLF passes [T].
- Converting a message to text runs on a thread for blocking work, not on
  a runtime thread, and one call converts at most the 4 MiB it asked for,
  as long as Stalwart honours `maxBodyValueBytes` (it does [T]); behind
  that stands the 32 MiB cap on an answer. The share is equal for every value of the call. With at most 20
  parts per message, a value on a full page of 100 messages gets at least
  about 2 KB and one in a thread of 50 about 4 KB, and that only when every
  message has 20 parts: one message of many parts cannot shorten what is
  read of its neighbours [T, against a stand-in].
  In a debug build 4 MiB of markup take about half a second [O].
- Encoded-word headers (subject, display names) arrive decoded [T].
- Attachments are listed in `attachments` with `name`, `type`, `size` and a
  `blobId`; stalwart-mcp passes on the first three [T].

### HTML to text

stalwart-mcp reads the markup itself, the way a browser's tokenizer does, and
writes out the text [T: unit tests in `src/mailtext.rs`]:

- Tags, attributes, comments and the content of `<style>`, `<script>`, `<title>`
  and `<template>` are dropped.
- **Link targets are dropped**: of `<a href="…">text</a>` only `text` stays.
- Entities are decoded (with the table of `mail-parser`, the parser Stalwart
  itself uses). White space becomes one space, also in `<pre>`.
- `<br>` ends a line. Every block (`div`, `p`, `li`, `tr`, headings and so on, and
  an element with an inline `display` of `block` and the like) stands on lines
  of its own; the cells of a row are a space apart. Other elements set nothing
  apart, so `<b>H</b>ello` stays one word.
- A `<` that starts no tag is text.

Compared with the `innerText` of headless Chrome on 4,000 random pages: the same
words on 3,972; on the others a hidden block stood between two words, which are
set apart here and not there [O]. Not set apart: the children of a flex or
grid container that are no blocks themselves, and neighbouring `inline-block`
elements (Chrome does not either).

Until 0.5.0 the last step was `mail-parser`'s `html_to_text`. It writes nothing
between two cells or blocks, and drops the space after an element that starts
a line: `<b>Robin</b> left a comment` became `Robinleft a comment` [R, T].

### Text a reader cannot see

A mail can hold text that its reader is not shown, to give an agent orders.
Nothing of what is hidden is passed on, as far as the markup itself says so
[T: `src/mailtext.rs`]. Left out are

- elements with the `hidden` attribute, or with an inline `style` (the first
  one of a tag) that says `display:none`, `visibility:hidden` or `collapse`, a
  `font-size` of zero (also as `font:0/0 a`), a `max-height` of zero, or an
  `opacity` of zero or less. The style is read through character references,
  CSS escapes and comments; zero may be written `0`, `+0`, `0e0`, `0px`,
  `0em`, `calc(0px)`; of several declarations the last valid one counts unless
  an earlier one is `!important`. A style value over 8 KiB is not read and
  counts as hiding;
- elements a browser never renders: `script`, `style`, `title`, `template`,
  `iframe`, `noembed`, `noframes`, `canvas`, `video`, `audio`, `datalist`,
  `dialog` without `open`, and `desc` and `metadata` (SVG);
- comments, including what a browser reads as one (`<!x …>`, `<?x …>`, `</`
  before anything but a letter), and all attribute text.

A hidden element without an end tag hides the rest, as in a browser.

**Text that is shown again inside a hidden element.** `font-size` and
`visibility` are inherited, so an element inside can set its own: layouts made
with MJML, as many newsletters are, put every column in `font-size:0px` and
give each text a size [T: `tests/fixtures/mail/mjml.eml`]. Such text is read
when its nearest declared size is a fixed one above zero, or its nearest
`visibility` is `visible`, and nothing around it hides for good. A relative
size (`2em`, `120%`, `larger`) stays zero. `display:none`, `opacity`,
`max-height` and the `hidden` attribute cannot be undone from inside.

What shows text is read more strictly than what hides it [T]. Only elements
whose tags stand for what they look like are followed (`div`, `span`, `p`,
table parts, lists, headings, links and the like), and only while the tags
nest cleanly; at the first other tag, all of the outer hidden element stays
out. A style that holds a CSS escape, a block (`[ ]`, `{ }`), white space CSS
does not know, or a character reference other than for a quote or `&` can hide
but not show. Compared with headless Chrome on generated styles, layouts and
stray tags [O].

From every mail text and from calendar text stalwart-mcp also removes [T:
`src/text.rs`]:

- control characters other than line feed and tab;
- every code point with the Unicode property Default_Ignorable_Code_Point
  (Unicode 17.0.0, `DerivedCoreProperties.txt`): zero-width characters, the
  soft hyphen, invisible operators, fillers, bidirectional controls,
  variation selectors, tag characters, shorthand and musical format
  controls, and the unassigned code points reserved for more (all of
  U+E0000 to U+E0FFF);
- four more that show nothing: U+FFF9 to U+FFFC, the blank braille pattern
  U+2800, and the Egyptian hieroglyph format controls U+13430 to U+1343F;
- combining marks (general categories Mn and Me, Unicode 17.0.0) beyond the
  fourth in a row.

Two of them stay where emoji are written with them: one presentation
selector (U+FE0E, U+FE0F) directly after an emoji (U+1F000 to U+1FAFF,
U+2600 to U+27BF) or after a keycap base (`0`-`9`, `#`, `*`), and a zero-width
joiner (U+200D) between two emoji. Everywhere else they go. The draft tools
refuse what this removes, by the same function, so a draft holds exactly
what `get_email` shows of it [T].

**What no character check closes:** a selector on an emoji or digit and a
joiner between two emoji that do not join each carry a bit; spaces of
different widths, the choice of words, punctuation and line breaks carry
more. An agent that wants to encode data in a mail it may send can. The
bound on that is who the mail can go to: `mail.send_allowed_recipients`.
Emoji outside the two blocks above (arrows, `▶`, `™`) lose their selector
when read and are refused with it in a draft.

**Not detected:** text hidden by a style sheet or class, by a colour equal to
the background, by position or clipping, by a tiny non-zero size, by a CSS
function that cannot be evaluated (`var()`, `min()`), in a closed `details`,
in an element that shows its text only as a fallback or in its place
(`object`, `progress`, `rp`, a stray `option`), in images, or after a hidden
element whose tags are nested wrongly (`<span hidden><div></span>text</div>`).
The removal lowers the risk; it is no guarantee, and the tools say so.

**Hidden from the agent although a reader sees it** (the safe side): what
follows a hidden `p`, `li` or `td` whose end tag is left out (a browser closes
those at the next one); an element whose inline style is larger than 8 KiB;
text in a zero-size element whose own size comes from the `font` shorthand or
`<font size>`; and what overflows a `max-height` of zero that does not clip.
Removing joiners outside emoji also breaks some Persian and Indic shaping in
what the agent reads, and such text cannot be written into a draft.

### Where a message comes from

`get_email` and `get_thread` give each message its `mailbox_role` (the
role of the mailbox it is filed in; `junk` wins) and nothing that would
vouch for the sender.

What a message's `Authentication-Results` headers say (SPF, DKIM, DMARC) is
not reported. Reading them was removed: an account on the same server can
submit a message with such a header and a `Received` line of its own making,
Stalwart adds neither to local submissions, and imported mail keeps whatever
headers it came with [R]. The report was only sound on a server with one
account and no imported mail, and an agent that is shown "DMARC pass" may
trust the content more than it should. An imported message keeps the headers
it came with [T]; mail delivered locally after a JMAP submission gets no
`Authentication-Results` header [O].

### App passwords for writing and sending

On top of the read set [T]:

| Mail level | Adds |
| --- | --- |
| `write` | `jmapEmailCreate`, `jmapEmailUpdate`, `jmapEmailDestroy`, `jmapIdentityGet` |
| `send` | the `write` set, plus `emailSend`, `jmapEmailSubmissionCreate` |

`tests/mail_write_scope.rs` [T]:

- The **write** password creates a draft (`Email/set` create), changes
  keywords, destroys the draft and reads the identities. `EmailSubmission/set`
  is `forbidden` for it, with and without an envelope; nothing is delivered
  and the draft stays one. Result: **go**, a `write` password cannot send.
- The **send** password submits; the second account has the message.
- Both are `forbidden` for `Mailbox/set`, `Identity/set`,
  `EmailSubmission/get`, `EmailSubmission/query` and `Email/import`, for the
  calendar, contact, file, Sieve and vacation methods and for
  `x:AppPassword/get` and `/set`, and get 403 for `PROPFIND` on the DAV
  homes. The account password runs all of them (the control).
- The read password is `forbidden` for everything `write` adds (the three
  `Email/set` operations and `Identity/get`).
- `jmapEmailDestroy` covers every email, not only drafts: that
  `delete_draft` destroys nothing else is stalwart-mcp's rule [T].
- Which of the two send permissions gates `EmailSubmission/set` was not
  separated: the tests only use both together.
- Not tested, as for the read password: IMAP, POP3 and SMTP submission with
  these passwords (the test container opens only HTTP). `emailSend` is, by
  its name, what SMTP submission would ask for.

### Writing and sending

- **Capability:** `Identity/get` and `EmailSubmission/set` need
  `urn:ietf:params:jmap:submission` in `using`. stalwart-mcp names it in
  every request; a password without the permissions is not refused for that
  (the read suite runs with it) [T].
- **Identity:** a fresh account has one identity without anyone creating it:
  its own address, name `""` [T]. `create_draft` writes `From` from the first
  identity listed; `send_draft` sends only drafts whose single `From` address
  is an identity's (compared without regard to case) [T].
- **Creating a draft** [T]: `Email/set` create with `mailboxIds`, `keywords`
  (`$draft`, `$seen`), `from`, `to`, `cc`, `bcc`, `subject`, `messageId`,
  `inReplyTo`, `references`, `textBody` and `bodyValues`. A property set to
  `null` (say `cc: null`) is refused with `invalidProperties`; absent
  properties are fine. `messageId` is given and returned without angle
  brackets. Stalwart writes exactly these headers: From, To, Subject,
  Message-ID, Date, MIME-Version, Content-Type, Content-Transfer-Encoding,
  plus Cc, Bcc, In-Reply-To and References when given; no `X-` header.
  A reply with `inReplyTo`/`references` joins the original's thread.
- **A stored draft can hold more than JMAP shows** [T: `tests/mail_send.rs`]:
  of two `Subject` or `To` headers `Email/get` reports the last, of two
  `From` headers one that passes for the account's, `replyTo` is `[]` when
  a second `Reply-To` is an empty group, a group name
  (`"text": Bob <bob@example.com>;`) and a comment are dropped from the
  parsed address, and `Sender`, `Resent-*`, `Disposition-Notification-To`
  and `X-` headers are not among the parsed properties at all. Stalwart
  submits the message as stored, so all of it is delivered. `send_draft`
  therefore reads the raw `headers` and sends only a draft whose header
  names are among the twelve above, each once, and whose `From`, `To`, `Cc`
  and `Bcc` values have no `( ) : ; [ ] \` outside a quoted name or an
  address in angle brackets. Stalwart writes a name as a quoted string or
  as a base64 encoded word, so `create_draft`'s own drafts pass [T].
- **A draft's `Message-ID`** is 128 random bits at the domain of `From`.
  `create_draft` does not look for an earlier draft of the same request: a
  repeated call writes a second draft.
- Messages can carry `Message-ID` headers of any size: 520 ids of about 900
  characters in one folded header are stored as 520 `messageId` values, and
  about 75 such messages in one answer exceed 32 MiB [R].
- **`Email/query` cannot find a message by its `Message-ID`** [O]: the
  filter `{"header": ["Message-ID", <id>]}` (with or without angle brackets,
  or with the header name alone) and `{"text": <id>}` answer with an empty
  list and no error, for an indexed message that `{"header": ["Subject",
  ...]}` finds.
- **A second mail with a known `Message-ID` is not delivered again** [R]:
  the review sent two messages with the same id to the same local account;
  the submission was accepted and one copy arrived. With ids of their own
  both arrive [T].
- **Submitting** [T]: `EmailSubmission/set` create with `identityId`,
  `emailId` and an explicit `envelope` (`mailFrom`, `rcptTo`, each
  `{email, parameters: null}`). `EmailSubmission/get` (account password)
  returns the envelope as sent [T], `undoStatus` `pending` and then `final`,
  and a `deliveryStatus` per recipient [O].
- **`onSuccessUpdateEmail` works** [T]: `{"#s": {"mailboxIds": {<sent>:
  true}, "keywords/$draft": null}}` moves the draft to Sent and removes the
  keyword. Its implicit `Email/set` response carries the submission's call
  id and comes right after it; an `Email/get` later in the same request sees
  the moved message [T]. stalwart-mcp checks that, and otherwise updates the
  message itself (tested against a stand-in; Stalwart always moved it).
- **Stalwart does not stop a second submission of the same email** [O]: two
  concurrent `EmailSubmission/set` calls for one draft were both accepted
  (two submission ids, two copies). stalwart-mcp sends one at a time and the
  second call finds no draft [T].
- **Bcc** [T]: a recipient named only in `Bcc` (and in `rcptTo`) gets the
  message; neither that copy nor the `To` recipient's has a `Bcc` header
  (RFC 8621 section 7.5). The copy in Sent keeps it.
- **Local delivery** [T]: mail to another account of the same server arrives
  in its inbox within 5 seconds. The delivered
  copy has `Return-Path`, `Delivered-To`, `X-Spam-Status` and two
  `DKIM-Signature` headers (Ed25519 and RSA, selectors Stalwart made itself)
  on top of the draft's headers, and no `Authentication-Results` header [O].
  Delivery to other servers is not tested.
- `x:AppPassword/set` was once answered with the method error
  `serverUnavailable` while other requests wrote to the same account [O];
  cause not established. The tests create their app passwords before any
  other traffic.
- **`ifInState` on `Email/set`** [T]: `delete_draft` destroys with the
  `state` of the `Email/get` that showed it a draft; Stalwart accepts that
  and destroys. The refusal (`stateMismatch`, a method error) is tested
  against a stand-in only. The state is the account's, so any other mail
  change in between refuses the destroy; stalwart-mcp checks and tries
  eight times.
- `organize_email` [T]: patching `keywords/$seen` and `keywords/$flagged`
  leaves other keywords alone; replacing `mailboxIds` moves a message, also
  into a mailbox created a moment ago and into and out of Trash.

### Send confirmation (MCP elicitation)

Not about Stalwart, but about the other side of `send_draft`: the MCP
client. Here **[T]** is a test in this repo against stalwart-mcp, with
rmcp's client or with the JSON-RPC messages written out; **[O]** was
observed once with a real Claude client and is pinned by no test. What
carries neither mark is from Claude's documentation
(<https://claude.com/docs/connectors/building/elicitation.md>) and was not
observed.

- **Versions** [T: `tests/protocol.rs`]: `server/discover` answers with
  `supportedVersions` 2026-07-28 and the older ones, without asking Stalwart
  anything; `initialize` still serves 2025-11-25, 2025-06-18 and 2025-03-26
  from the same endpoint. Over HTTP a 2026-07-28 request needs the headers
  `MCP-Protocol-Version` and `Mcp-Method`, a `tools/call` also `Mcp-Name`;
  rmcp answers 400 without them.
- **Who is asked** [T: `tests/mail_send_policy.rs`]: a `send_draft` call
  whose own `_meta` names 2026-07-28 and whose
  `io.modelcontextprotocol/clientCapabilities` holds `elicitation` with
  `form` (or the empty object, which means forms). A call with `url` alone,
  with no `elicitation`, or of an older version is not asked and sends as
  before. What a client declared in `initialize` does not count: rmcp
  refuses an `input_required` result for a request below 2026-07-28.
- **The question** [T]: the result is `{"resultType": "input_required",
  "inputRequests": {"confirm_send": {"method": "elicitation/create",
  "params": {"mode": "form", "message": ..., "requestedSchema": {"type":
  "object", "properties": {"send": {"type": "boolean", "title": "Send this
  email now"}}}}}}, "requestState": ...}`. The boolean is not `required` and
  has no default. The message is at most 4,000 UTF-16 code units; the
  result with the state stays far below 32 KiB. All send checks ran before
  it, nothing is counted and nothing is sent.
- **The answer** [T]: the client calls again with `inputResponses`
  (`{"confirm_send": {"action": "accept", "content": {"send": true}}}`,
  the bare result, no wrapper) and the `requestState` it was given. Only
  `accept` with `send: true` and a state that is intact, issued by this
  process to this key for this draft, younger than 10 minutes, unused, and
  for a draft whose sender, recipients, subject and body are still the ones
  shown, sends. All checks run again under the send lock. Everything else
  is `refused` / `not_confirmed`; a call that carries a state or responses
  never falls back to sending without a confirmation.
- **The state** [T: unit tests in `src/tools/mail_confirm.rs`]:
  `v1.<draft id>.<expiry>.<nonce>.<SHA-256 of the draft>.<HMAC-SHA256>`,
  under a key made when the process starts. It holds no text of the draft.
  A confirmation is good for one submission, whatever became of it.
- **A draft cannot change under its id** (RFC 8621: a message is
  immutable but for mailboxes and keywords), so "changed in between" is
  deleted and rewritten, sent, or moved. After a delete Stalwart gave the
  next draft another id (`eaaaaab`, then `iaaaaac`) [O]; the digest in the
  state covers the case where an id comes back.
- **rmcp's client** [T: `tests/mail_send_confirm.rs`] on 2026-07-28 with a
  handler that declares form elicitation answers the `input_required`
  result through that handler and repeats the call by itself; one mail
  arrives.
- **Claude Code 2.1.346 headless (`claude -p`)** [O, against a stand-in MCP
  server that logged the requests]: it starts with `server/discover`, sends
  every request on 2026-07-28, and declares `"elicitation": {"form": {},
  "url": {}}` on `tools/call` although nobody can answer. To an
  `input_required` result it replied at once (the whole run took under 5
  seconds) with a second `tools/call` carrying the `requestState` and
  `{"confirm_send": {"action": "cancel"}}`. So `send_draft` from `claude
  -p` is always `not_confirmed`: fail-closed, and it means unattended runs
  cannot send.
- **claude.ai and interactive Claude Code**: said to show forms on
  2026-07-28 when the call declares `elicitation`; to render `message` as
  one paragraph of plain text (the line breaks of the form may not show);
  to possibly leave an unticked boolean out or send `false`; to give about
  90 seconds to answer (up to four minutes) and then send `cancel` or
  nothing. None of this was observed here: how claude.ai shows the form,
  and whether it connects to this server on 2026-07-28 at all, is untested.

### Fixtures for tests

`TestStalwart::import_email` [T]: with the account password, `POST
/jmap/upload/{accountId}/` (`Content-Type: message/rfc822`) returns a
`blobId`; `Email/import` with `mailboxIds`, `keywords` and `receivedAt` stores
it and returns the message's `id`, `threadId` and `blobId`. No SMTP is
involved, so nothing here says how Stalwart treats mail on delivery (spam
filing, the headers it adds). `wait_until_searchable` then polls a text search until the message
is indexed.

## Concurrency and rate limits

Stalwart allows 4 concurrent requests per account (`maxConcurrentRequests`),
shared by every credential and protocol of the account [T]. A request over the
limit gets `400` `application/problem+json` with
`{"type":"urn:ietf:params:jmap:error:limit","limit":"maxConcurrentRequests"}`
[T]. A slot is held while a request body uploads [R]. stalwart-mcp sends at
most 3 requests at once (2 over CalDAV, 1 over JMAP), holds no slot while backing off, and retries a refused
one (50 ms doubling to 1.6 s, with jitter). Both clients recognise the refusal
by that JSON problem, not by its status alone. Separately, 1000 authenticated HTTP
requests per minute per account are allowed; more get 429 [R]. stalwart-mcp
does not limit its calls per minute: a tool call is several requests, so a
count of calls would not hold that limit, and a 429 is not a failed login and
leads to no ban. It counts writes and deletes per key and day instead.

## Recurring events

Stalwart honours CalDAV `<C:expand>`, but returns every occurrence in UTC:
all-day dates become midnight UTC and floating times become UTC [T]. So
stalwart-mcp expands recurrences itself, with the crates.io `calcard` 0.3.14,
reading floating and all-day times in the requested time zone.

**`calcard` 0.3.14 is not Stalwart's library** [R]: Stalwart 1.3.1 uses an
unpublished in-tree `calcard` 1.3.1 (licence `AGPL-3.0-only OR
LicenseRef-SEL`), and the two parse and write differently. 0.3.14 escapes
commas and semicolons in URI values and decodes UTF-8 base64 attachments when
it writes. stalwart-mcp therefore uses it only to read; edits splice content
lines into the stored text and refuse the write if any other line changed [T].

Stalwart's `time-range` filter considers only the first
`maxRecurrenceExpansions` occurrences of a series (`x:Calendar`, **3000** by
default, computed when the object is written) [T]. stalwart-mcp sends two
queries per collection and merges them: the range (widened by two days for
floating and all-day times) and every object with an `RRULE`
(`<C:prop-filter name="RRULE"/>`) [T]. `maxExpandedQueryDuration` applies to
JMAP only [R].

Expansion starts at 1,024 iterations and grows fourfold until the series has
passed the end of the range, up to 262,144; a cut series, or one with a rule
`calcard` rejects, makes `list_events` say `truncated: true`.
DST gap times move forward, fold times take the earlier offset (RFC 5545); a
`TZID` that is neither an IANA/Windows name nor recognisable from its
`VTIMEZONE` is shown as wall time without an offset [T].

`calcard` expands a rule in local time and drops the `Z` of a date-time instead
of converting it [T]: an `UNTIL` in UTC ended a series too early east of UTC
and too late west of it, and a series that starts in UTC was read in the
default zone. stalwart-mcp converts both before it expands [T]. Stalwart's own
`time-range` filter may have the same fault [not tested]; the second query
covers it.

`UNTIL` is stored in the form of the start (RFC 5545, 3.3.10): a date for an
all-day event, UTC for a timed one, where a date given includes that whole day
[T]. A rule that ends before the event starts is `invalid_argument`. A series
that is moved keeps its last day; one with several occurrences a day keeps its
`UNTIL` as it is [T].

## Deleted items

Not archived on a fresh server [R]: `archiveDeletedEventsFor` is an Enterprise
feature (licence plus setting) and is `null` by default; a deleted item answers
404. `delete_item` is permanent and returns the deleted text [T].

## Status of the design's untested points

| Point | Result |
| --- | --- |
| Bootstrapping a fresh server | Settled (above). |
| Calendar-only app password | Go; no invitations are sent; blob endpoints are not gated. |
| Recurrence expansion | Client-side; long series fetched by RRULE filter. |
| Round trip keeps unknown data | Not with `calcard` 0.3.14 re-serialisation; line splicing does. |
| PUT with attendees | Accepted; nothing sent with the app password; tools refuse such items. |
| Retention of deleted events | None without Enterprise archiving. |
| Mail-read app password (email design) | Go: five permissions read mail and nothing else; blob endpoints are not gated. |
| HTML bodies (email design) | Raw HTML from Stalwart; converted here; link targets lost; elements hidden inline removed, other hidden text not detected. |
| Mail password on IMAP/POP3/SMTP | Not tested (HTTP only in the test container). |
| Search directly after import (email design) | Not immediate: indexed in the background. |
| Write app password cannot send (email write design) | Go: `EmailSubmission/set` is `forbidden` for it. |
| Bcc removed on delivery (email write design) | Yes, from every delivered copy; no `has_bcc` fallback needed. |
| `onSuccessUpdateEmail` (email write design) | Works; verified in the same request. |
| Write and send passwords on IMAP/POP3/SMTP | Not tested (HTTP only in the test container). |
| Sending to other servers | Not tested (local delivery only). |
| Send confirmation, server side (anthropic-style design) | Tested: asked only on 2026-07-28 with form elicitation; only a valid, timely, explicit yes for the unchanged draft sends. |
| Send confirmation in claude.ai and interactive Claude Code | Not tested: from Claude's documentation only. |
| Send confirmation with `claude -p` | Observed once (2.1.346): declares forms, answers `cancel`; nothing is sent. |
