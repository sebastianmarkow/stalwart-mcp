# Operations

## Upgrading

Pull the new image and restart. Configuration changes, if any, are listed
under each version in the [changelog](../CHANGELOG.md), together with changes
to what the tools return.

## Rotating a key

Run `keygen` for a new key, add its entry to the configuration, update the
client, remove the old entry and restart.

## Rotating the app password

Create a new app password, replace the password file, restart, then delete
the old password in Stalwart.

## Failed logins

Stalwart bans an address after 100 failed logins a day, for every client
behind it, until an administrator lifts the ban. When Stalwart rejects the app
password (wrong or expired), stalwart-mcp stops calling Stalwart for 30
minutes and then tries once. Fix the password and restart. Each restart with a
rejected password costs up to 3 more failed logins, so don't restart in a
loop.

## Concurrency

Stalwart allows 4 concurrent requests per account, shared with your other
clients. The server uses at most 3 and retries when Stalwart is busy.

## Logs

Logs go to standard output. Every tool call writes one line without any
content of the call:

| Field | Meaning |
| --- | --- |
| `client` | the key's name |
| `tool` | the tool called |
| `outcome` | `ok`, or the error code; `reason` for refusals; `cancelled` when the client disconnected before anything changed |
| `duration_ms`, `result_bytes` | time and size of the result |
| `truncated`, `items` | whether the result was cut, and how many entries a list returned |
| `params` | names of the arguments given, never their values |
| `confirmation` | for `send_draft`: `asked`, `confirmed`, `declined` or `not_available` |

```
INFO stalwart_mcp::mcp: tool call client="claude-ai" tool="search_emails" outcome="ok" duration_ms=212 result_bytes=18304 truncated=false items=25 params="from,text"
```

Audit lines for writes and sends carry ids (item, contact, draft, submission),
which tie a send to its draft. An event's or task's id is its collection and
the name it is stored under. Some warnings carry an event's UID or href. No
log line contains names, addresses, subjects, bodies, summaries, keys or
passwords.

Control characters inside a line are written as escapes, so one event is
always one line. With `log_format = "json"`, each line is a JSON object with
the event's fields under `fields`:

```sh
jq 'select(.fields.message == "tool call") | .fields | {client, tool, outcome}'
```

## Health check

`GET /healthz` answers `ok` without a key.

## Verifying an image

Release images carry a build provenance attestation:

```sh
gh attestation verify oci://ghcr.io/sebastianmarkow/stalwart-mcp:0.6.1 \
  -R sebastianmarkow/stalwart-mcp
```
