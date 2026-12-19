# Stalwart notes

What stalwart-mcp relies on in Stalwart. Version: 1.3.1
(`stalwartlabs/stalwart:v1.3.1`, digest in `tests/support/stalwart.rs`).

Provenance: **[T]** a test in this repo checks it against a live container;
**[R]** checked by an independent review on a 1.3.1 container or in Stalwart's
source at tag v1.3.1, not re-checked by a test here.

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
| 412, empty body | stale `If-Match`, or `If-None-Match: *` on an existing name | `conflict` [T] |
| 412 with `<D:error>` (`supported-calendar-data`, `max-resource-size`, `valid-calendar-data`, …) | invalid or oversized data | `invalid_argument` naming the condition [T] |
| 403 with `<D:error>` (`no-uid-conflict`, `supported-calendar-component`, …) | UID changed or taken, wrong component for the calendar, too many attendees | `invalid_argument` naming the condition [T] |
| 403 without a body | permission missing | `upstream_forbidden` |
| 409 | collection missing | `not_found` |
| 507 | over quota | `invalid_argument` |
| 503 with `Retry-After` | store contention | retried |

Limits on a fresh server [R]: `maxICalendarSize` 524288 bytes, `maxAttendees`
100, `maxAttachmentsSize` 5242880, DAV `maxRequestSize` 26214400.

### Result truncation

A REPORT stops at `x:WebDav` `maxResults` (default 2000) [R]. Stalwart then
adds a response for the collection with status 507 and
`<D:number-of-matches-within-limits/>`; stalwart-mcp turns it into
`truncated: true` and a warning [T: parsing].

## App password

Minimum set, enough for every tool [T]: `authenticate`, `davCalPropFind`,
`davCalGet`, `davCalQuery`, `davCalPut`, `davCalDelete`. Not granted:
`calendarSchedulingSend`, principal search and sync (`davPrincipalList` would
list all accounts if an administrator enabled directory queries [R]), and
everything outside CalDAV calendars.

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
  calling Stalwart for 15 minutes after a 401 [T].
- Stalwart's blob endpoints (`/jmap/download/…`, `/jmap/upload/…`) ignore the
  permission list: any app password of the account can fetch a blob whose id
  it knows [R]. The calendar-only password cannot list mail, so it cannot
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

## Concurrency and rate limits

Stalwart allows 4 concurrent requests per account (`maxConcurrentRequests`),
shared by every credential and protocol of the account [T]. A request over the
limit gets `400` `application/problem+json` with
`{"type":"urn:ietf:params:jmap:error:limit","limit":"maxConcurrentRequests"}`
[T]. A slot is held while a request body uploads [R]. stalwart-mcp sends at
most 2 requests at once, holds no slot while backing off, and retries a refused
one (50 ms doubling to 1.6 s, with jitter). Separately, 1000 authenticated HTTP
requests per minute per account are allowed; more get 429 [R].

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
passed the end of the range, up to 1,048,576; a cut series yields a warning.
DST gap times move forward, fold times take the earlier offset (RFC 5545); a
`TZID` that is neither an IANA/Windows name nor recognisable from its
`VTIMEZONE` is shown as wall time without an offset [T].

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
