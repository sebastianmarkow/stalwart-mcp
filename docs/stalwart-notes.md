# Stalwart notes

What stalwart-mcp relies on in Stalwart, checked against a running server.
Version: 1.3.1 (`stalwartlabs/stalwart:v1.3.1`, digest in
`tests/support/stalwart.rs`).

## A fresh server for tests

`tests/support/stalwart.rs` does this for every test container:

1. `docker create` the image with `STALWART_RECOVERY_ADMIN=admin:<random>` and
   the loopback port mapping `127.0.0.1::8080`. The entrypoint is wrapped in
   `timeout 900` so a container left behind by a crashed test process stops by
   itself; `--rm` deletes it.
2. Copy a minimal `/etc/stalwart/config.json` into it before starting:
   `{"@type":"RocksDb","path":"/var/lib/stalwart/"}`. Without this file
   Stalwart starts in bootstrap mode (setup through the web UI only).
3. Start it and poll `GET /jmap/session` as `admin` until it answers 200.
   With a configuration file and `STALWART_RECOVERY_ADMIN` set, the server
   starts normally (not in recovery mode) and the HTTP listener on 8080 serves
   JMAP and CalDAV. It logs a warning that the recovery administrator is set.
4. As `admin`, one JMAP request with `urn:stalwart:jmap`:
   `x:Domain/set` create `{"name": "example.com"}`, then `x:Account/set` create
   `{"@type": "User", "name": "alice", "domainId": "#d",
   "roles": {"@type": "User"},
   "credentials": {"0": {"@type": "Password", "secret": "<random>"}}}`.
5. As the account (its password), `x:AppPassword/set` create
   `{"description": ..., "expiresAt": <RFC 3339>,
   "permissions": {"@type": "Replace", "permissions": {"<name>": true, ...}}}`.
   The response holds the generated `secret` (40 characters) once.
6. Poll `PROPFIND` depth 0 on the calendar home with the app password until 207.

A fresh container answers in about one second. At start Stalwart downloads its
web UI bundle from GitHub; tests do not depend on it.

## CalDAV

- Discovery: `/.well-known/caldav` → 307. Principal:
  `/dav/pal/alice%40example.com/`. Calendar home:
  `/dav/cal/alice%40example.com/`. A new account has one calendar,
  `/dav/cal/alice%40example.com/default/`.
- Permission names in JSON are camelCase forms of Stalwart's `Permission`
  enum (`DavCalGet` → `davCalGet`).

## App password permissions

`authenticate`, `davCalPropFind`, `davCalGet`, `davCalQuery`,
`davCalMultiGet`, `davPrincipalList`, `davPrincipalMatch`,
`davPrincipalSearch`, `davPrincipalSearchPropSet`, `davExpandProperty`,
`davSyncCollection`, and for writes `davCalPut`, `davCalDelete`. Not granted:
`calendarSchedulingSend` and everything outside CalDAV calendars.

### Scheduling with the app password (1.3.1)

`tests/app_password_scope.rs`: alice `PUT`s an event she organises with bob as
attendee. With alice's own password the invitation reaches bob (email or
calendar object with that UID, within 5 s): the control. With the app password
above (no `calendarSchedulingSend`) the `PUT` is accepted (201) and nothing
reaches bob. So a write through the server cannot send invitations even if a
tool guard failed.

## Go/no-go: the app password is calendar-only (1.3.1)

`tests/app_password_scope.rs`, against a live container. With the `Replace`
list above, Stalwart answers `forbidden` to JMAP `Mailbox/get` and
`Email/query`, to `x:AppPassword/set` (no new credentials) and to
`x:Account/set` (no account changes), and 403 to a CalDAV `PUT`. The account's
own password reads mail, and an app password with `Inherit` permissions is not
refused, so the refusals come from the permission list. Result: **go**.

No way was found to read a credential's effective permissions back (the JMAP
session lists the server's capabilities, not the credential's), so
`calendarSchedulingSend` is checked by behaviour in iteration 2, when the
password gets write permissions.

## Concurrency limit

Stalwart allows 4 concurrent requests per account by default
(`maxConcurrentRequests` in the JMAP session) and applies it to CalDAV too.
A request over the limit gets `400` with a JMAP problem body
`{"type":"urn:ietf:params:jmap:error:limit","limit":"maxConcurrentRequests"}`.
The limit is shared by every client of the account, so stalwart-mcp sends at
most 2 requests at once and retries a refused one with backoff (50 ms doubling
to 1.6 s, with jitter). Test: `parallel_calls_stay_within_stalwart_concurrency_limit`.

## Recurring events

Stalwart honours CalDAV `<C:expand>`, but returns every occurrence in UTC:
all-day dates become midnight UTC and floating times become UTC, so the
original form is lost. stalwart-mcp therefore expands recurrences itself with
`calcard` (Stalwart's own library), reading floating and all-day times in the
requested time zone.

Stalwart's `time-range` filter only looks at the first
`maxRecurrenceExpansions` occurrences of a series (`x:Calendar` setting,
**3000** by default; the limit exists since CVE-2025-59045). A daily series
older than about eight years, or an hourly one older than four months, is not
returned for a later range. stalwart-mcp therefore sends two queries per
collection and merges them: the range (widened by two days for floating and
all-day times) and every object with an `RRULE`
(`<C:prop-filter name="RRULE"/>`, supported by Stalwart). Test:
`long_series_beyond_stalwart_expansion_limit_is_listed`.

`calcard` expands by count from the first occurrence. stalwart-mcp starts at
1,024 iterations and grows them fourfold until the series has passed the end
of the range, up to 1,048,576; when that cap cuts a series the result carries
a `warnings` entry naming it. Occurrences in a DST gap are moved forward, in a
fold they take the earlier offset (RFC 5545), and a `TZID` that is neither an
IANA/Windows name nor recognisable from its `VTIMEZONE` is reported as local
wall time without an offset.

## Invitations stored by an attendee

A `PUT` (account password) of an event whose `ORGANIZER` is someone else and
which lists the account as `ATTENDEE` is accepted (201). For the app password
the scheduling check above shows nothing is sent.

## Status of the design's untested points after iteration 1

| Point | Result |
| --- | --- |
| Bootstrapping a fresh server for tests | Settled, see "A fresh server for tests". |
| Calendar-only app password | Go, see "Go/no-go"; scheduling checked by behaviour: nothing is sent. |
| Recurrence expansion | Client-side with `calcard`, see "Recurring events". |
| `calcard` keeps unknown properties on a round trip | Open: needed for writes, checked first in iteration 2. Reads return the stored text unchanged (`get_item` with `raw`). |
| Stalwart on PUT with attendees | Accepted; with the app password no invitation is sent. |
| Retention of deleted events | Open (iteration 2, with delete). |
