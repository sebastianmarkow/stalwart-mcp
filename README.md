# stalwart-mcp

An MCP server that lets Claude (claude.ai custom connectors, Claude Code, or
any MCP client) work with one account on your own
[Stalwart](https://stalw.art) mail server: calendars and tasks over CalDAV,
mail over JMAP. Every client gets its own key with its own levels, and the
server enforces them.

It is tested against Stalwart **1.3.1**, in Docker. Other versions are
untested.

**Status (0.2.0).** Calendars and tasks have been used through a claude.ai
custom connector against a real deployment and verified end to end there
(2026-12-21). Mail and the send confirmation form have not been verified
through claude.ai yet; they are covered by the tests and the evaluations
against Stalwart in Docker. [CHANGELOG.md](CHANGELOG.md) lists what changed
since 0.1.0, including the result shapes that broke; to report a
vulnerability, see [SECURITY.md](SECURITY.md).

## Features

A key has three levels, one for the calendar (events), one for tasks and one
for mail. Each is `none` unless the key says otherwise, and a key has to grant
something. A key sees and can call only the tools its levels allow.

| Level | Tools |
| --- | --- |
| calendar `read` | `list_events`; `list_collections` and `get_item` for calendars and events |
| calendar `write` | + `create_event`, `update_event`; `delete_item` for events |
| tasks `read` | `list_tasks`; `list_collections` and `get_item` for task lists and tasks |
| tasks `write` | + `create_task`, `update_task`; `delete_item` for tasks |
| mail `read` | `list_mailboxes`, `search_emails`, `get_email`, `get_thread` |
| mail `write` | + `create_draft`, `delete_draft`, `update_email` (read/unread, flag, move, trash) |
| mail `send` | + `send_draft` |

The calendar and the tasks level are apart: a key with `tasks = "write"` and
no calendar level never sees an event, and the other way round. The tools that
work for both kinds (`list_collections`, `get_item`, `delete_item`) look at
what is stored, and anything of a kind the key has no level for is
`not_found` for it. That matters because tasks are mostly your own notes,
while calendars carry other people's invitations. The mail levels are a
ladder: `write` includes `read`, and `send` includes `write`.

### What results look like

Results are JSON, made to cost an agent few tokens:

- **Absent means unset.** A result has no field that is null or empty. The
  flags and counts are always there, and so is the list of a list tool, even
  when it is empty. `truncated` (and `total` on lists) says whether you have
  everything.
- **Lists are short, `get_item` and `get_email` are full.** A list row has
  what it takes to choose an item, with the `id` and the `etag` a change
  needs.
- **A recurring event is described once.** `list_events` has one row per
  occurrence. An event listed once has all its fields in its row. One listed
  several times has `id`, `start`, `end` and `summary` per row and the rest
  once, under its id in `items`. A location, status or description is there
  only when all of its occurrences listed share it; otherwise each row has
  its own:

  ```json
  {"content_warning": "...",
   "events": [
     {"id": "c3RhbmR1cA", "start": "2027-03-01T09:00:00+01:00", "end": "2027-03-01T09:15:00+01:00", "summary": "Standup", "time_zone": "Europe/Berlin"},
     {"id": "ZGVudGlzdA", "start": "2027-03-02T10:00:00+01:00", "end": "2027-03-02T11:00:00+01:00", "summary": "Dentist", "time_zone": "Europe/Berlin",
      "collection_id": "ZGVmYXVsdC8", "etag": "\"41\"", "location": "Main Street 1", "has_attendees": false},
     {"id": "c3RhbmR1cA", "start": "2027-03-08T09:00:00+01:00", "end": "2027-03-08T09:15:00+01:00", "summary": "Standup", "time_zone": "Europe/Berlin"}],
   "items": {"c3RhbmR1cA": {"collection_id": "ZGVmYXVsdC8", "etag": "\"17\"", "recurrence_rule": "FREQ=WEEKLY;BYDAY=MO", "recurring": true, "has_attendees": false}},
   "total": 3, "truncated": false}
  ```
- **A write says what it did, not everything it knows.** Creating or changing
  an event or task returns its `id`, the new `etag` and its core fields as
  stored; a change also names the fields that `changed`:

  ```json
  {"content_warning": "...", "id": "ZGVudGlzdA", "etag": "\"42\"", "summary": "Dentist",
   "start": "2027-03-02T11:00:00+01:00", "end": "2027-03-02T12:00:00+01:00",
   "time_zone": "Europe/Berlin", "changed": ["start", "end"]}
  ```

  `create_draft` returns the draft's id, sender, recipients and subject, and
  `update_email` its id and what `changed`.
- **A conversation is read once.** In `get_thread` the history a later
  message quotes at its end is left out and the message says
  `quoted_trimmed`. That happens only when the quoted lines are in an
  earlier message of the same result; any other quoted block stays.
  `get_email` returns a message whole.
- **Tasks in a range.** `list_tasks` takes `due_after` (inclusive) and
  `due_before` (exclusive): Monday to the next Monday is "due this week". A
  task due on a date is due until that day ends.

## Security model

- **Keys.** Long random keys, one per client, stored only as SHA-256 hashes.
  Accepted in `Authorization: Bearer <key>` (or the bare key), `X-Api-Key` or
  `X-Auth-Token`; never in the URL.
- **The app password.** The server logs in to Stalwart with an *app password*
  limited to the permissions its tools need ([step 1](#1-create-the-stalwart-app-password)),
  never with your account password. It cannot change account settings or
  create credentials, and without the scheduling permission it sends no
  invitations.
- **Levels are enforced by this server.** Stalwart's calendar permissions
  cover events and tasks alike, so the app password cannot separate them.
  stalwart-mcp checks each key's levels itself, per tool and per stored item,
  before it returns or changes anything.
- **No lost edits.** Updates and deletes need the `etag` from the agent's read.
  If the item changed in the meantime (on your phone, say), the call fails
  with `conflict` and nothing is overwritten.
- **Nothing else changes.** An edit replaces only the lines it changes in the
  stored event or task; alarms, attachments, links and app-specific data stay
  byte for byte, and a check refuses the write if anything else differs.
- **Invitations are read-only.** Items with attendees are never changed or
  deleted by the tools, so nobody is notified behind your back. Moving or
  deleting a whole recurring series needs `whole_series: true`, and a series
  that has moved or removed occurrences cannot be retimed. Refusals carry a
  stable `reason`.
- **Drafts stay drafts.** `create_draft` writes into the Drafts mailbox only,
  `delete_draft` destroys nothing but drafts, and `update_email` neither
  changes drafts nor moves anything into Drafts.
- **Sending is fail-closed.** `send_draft` needs the key's `send` level and:
  - an allowlist of recipients (`send_allowed_recipients`) with every
    recipient of the draft on it (to, cc and bcc; at most 50). Without the
    allowlist nothing is sent;
  - an existing draft from the account's own address;
  - a daily cap for all keys together (`send_limit_per_day`, default 20);
  - a draft that passes the validator below.

  The server sends one message at a time, to exactly the recipients it
  checked.
- **What is sent is what could be reviewed.** `send_draft` holds a stored
  draft, whoever wrote it, to the rules of `create_draft`: only the headers
  From, To, Cc, Bcc, Subject, Message-ID, In-Reply-To, References, Date,
  MIME-Version, Content-Type and Content-Transfer-Encoding, each once (no
  Reply-To, Sender or X- header); one plain-text body, no HTML, no attachment;
  1 to 50 recipients, names up to 64 characters, a subject up to 1,000 and a
  body up to 30,000; and no character a reader cannot see (zero-width and
  bidirectional controls, tag characters, stray variation selectors, piles of
  combining marks; emoji with their selector and joiners are fine). Anything
  else is refused as `not_sendable`, with the rule it breaks. `get_email`
  shows the first 30,000 characters of a body, so it shows every sendable
  draft in full. Not checked: what the Message-ID, In-Reply-To, References and
  Date headers say.
- **A person confirms each send, where the client can ask one.** See below.
- **Limits per key.** By default a key may make 300 writes a day (creating
  and changing events, tasks, drafts and mail) and 50 deletes and moves into
  Trash or Junk a day; more are refused with the reason `limit_reached`.
  Reads are not counted. Set `limits` in the configuration. The counts are
  kept in memory and start again when the server restarts.
- **Content-free logs.** The log never has keys, passwords or mail content
  ([Operations](#operations) says what it does have).
- **Six error codes.** `invalid_argument`, `not_found`, `conflict`,
  `not_permitted` (the key lacks a level), `refused` (with a stable `reason`)
  and `upstream_error` (Stalwart could not be reached, rejected the app
  password or refused the change).

### Send confirmation

The server speaks MCP specification 2026-07-28 and the older versions on the
same endpoint. When a `send_draft` call says its client can show a form (MCP
elicitation), the call sends nothing and returns a form for the person: from,
to, cc, bcc, subject, as much of the body as fits in 4,000 characters, and one
checkbox, "Send this email now". The mail goes out only when the answer comes
back with the box ticked, within 10 minutes, for the draft as it was shown;
every other check runs again at that moment. Declining, an unticked box, a late
answer, a changed draft, a restart in between or no answer: nothing is sent,
and the agent is told `refused` with the reason `not_confirmed`. A draft whose
sender, recipients and subject do not fit in the form whole is not sent through
such a client (`not_sendable`).

| Client | What happens on `send_draft` |
| --- | --- |
| claude.ai chat (web, desktop, mobile) | According to [Claude's documentation](https://claude.com/docs/connectors/building/elicitation.md) it shows the form when it connects on 2026-07-28. Not tested here. |
| Claude Code, interactive | According to the same page it shows the form. Not tested here. |
| Claude Code headless (`claude -p`), version 2.1.346 | Says it can show forms and answers each one with `cancel` at once: `send_draft` is always refused as `not_confirmed`, nothing is sent. Observed. |
| A client on an older specification version, or one that declares no form elicitation | Is not asked. The mail is sent on the client's own approval of the tool call. |

The server cannot tell whether a person really saw the form: it acts on the
answer the client sends. So keep `send_draft` on "ask before each use" in
every client, whether it shows the form or not. There is no setting that
switches the confirmation off, so unattended runs cannot send.

## Quick start

You need a Stalwart server with an account for the agents, and a public host
name with TLS for this server.

### 1. Create the Stalwart app password

Create it for the account the agents should use, with `Replace` permissions.
The server holds one app password for all keys, so it needs the rows for every
level any of your keys has. The mail rows add up: `send` includes `write`,
which includes `read`.

| For | Permissions |
| --- | --- |
| calendars and tasks | `authenticate`, `davCalPropFind`, `davCalGet`, `davCalQuery`, `davCalPut`, `davCalDelete` |
| mail `read` | `authenticate`, `jmapMailboxGet`, `jmapEmailGet`, `jmapEmailQuery`, `jmapThreadGet` |
| mail `write` | the `read` row and `jmapEmailCreate`, `jmapEmailUpdate`, `jmapEmailDestroy`, `jmapIdentityGet` |
| mail `send` | the `read` and `write` rows and `emailSend`, `jmapEmailSubmissionCreate` |

Do **not** add `calendarSchedulingSend`. Give the password an expiry
(`expiresAt`) and note the date yourself: the server does not know it and does
not warn.

Over JMAP, logged in as the account (shell, replace the values):

```sh
cat > app-password.json <<'JSON'
{"using": ["urn:ietf:params:jmap:core", "urn:stalwart:jmap"],
 "methodCalls": [["x:AppPassword/set", {"create": {"p": {
   "description": "stalwart-mcp",
   "expiresAt": "2027-06-30T00:00:00Z",
   "permissions": {"@type": "Replace", "permissions": {
     "authenticate": true, "davCalPropFind": true, "davCalGet": true,
     "davCalQuery": true, "davCalPut": true, "davCalDelete": true}}}}}, "0"]]}
JSON
curl -s -u you@example.com -H 'Content-Type: application/json' \
  --data @app-password.json https://mail.example.com/jmap/ \
  | python3 -c 'import json,sys; print(json.load(sys.stdin)["methodResponses"][0][1]["created"]["p"]["secret"])' \
  > stalwart-app-password
chmod 600 stalwart-app-password
```

The example grants the calendar row; add the mail permissions you need to the
same object. Stalwart shows the secret only once. An account can hold at most
five app passwords, expired ones included.

### 2. Run it

**With Docker.** The image is `ghcr.io/sebastianmarkow/stalwart-mcp`, with the
tags `0.2.0`, `0.2` and `latest`. It is built for `linux/amd64` only. It reads
`/etc/stalwart-mcp/config.toml` and runs as user 10001, so that user has to be
able to read the mounted files.

Put the configuration ([step 3](#3-configure-keys)) and the password file in one
directory, set `listen = "0.0.0.0:8080"` (inside the container, it must not be
loopback) and `password_file = "stalwart-app-password"` (paths are relative to
the configuration file), and start it:

```sh
docker run -d --name stalwart-mcp --restart unless-stopped \
  -p 127.0.0.1:8080:8080 \
  -v ./config.toml:/etc/stalwart-mcp/config.toml:ro \
  -v ./stalwart-app-password:/etc/stalwart-mcp/stalwart-app-password:ro \
  ghcr.io/sebastianmarkow/stalwart-mcp:0.2
```

**From source.** Needs a Rust toolchain (1.89 or newer; CI uses 1.100):

```sh
cargo build --release          # target/release/stalwart-mcp
target/release/stalwart-mcp serve --config config.toml
```

or build the image with `docker build -t stalwart-mcp .`.

### 3. Configure keys

Copy [`examples/config.toml`](examples/config.toml) and adjust it: the
Stalwart URL and user, `default_timezone`, `allowed_hosts` (the public host
name, as the reverse proxy passes it on) and the keys. Create one key per
client:

```sh
stalwart-mcp keygen --name claude-ai --calendar write --tasks write
stalwart-mcp keygen --name task-agent --tasks write     # tasks only
stalwart-mcp keygen --name planner --calendar write --tasks read
stalwart-mcp keygen --name mail-reader --mail read      # mail only
# with Docker:
docker run --rm ghcr.io/sebastianmarkow/stalwart-mcp:0.2 keygen --name claude-ai --calendar write
```

`--calendar`, `--tasks` and `--mail` take their levels (`--mail` also
`send`). `keygen` prints the key once (give it to the client) and the
`[[keys]]` entry for the configuration, which holds only the hash. It refuses
a key that would grant nothing.

To allow sending, give a key `--mail send` **and** set the allowlist:

```toml
[mail]
send_allowed_recipients = ["*@example.com", "friend@example.org"]  # or ["*"]
send_limit_per_day = 20
```

Entries are exact addresses, `*@domain` (that domain, not its subdomains) or
`"*"` for anyone. Matching ignores ASCII case only, so a look-alike letter from
another alphabet does not match.

### 4. Put a TLS proxy in front

The server speaks plain HTTP and listens on `127.0.0.1:8080` unless you
configure otherwise. Put a TLS reverse proxy in front and list the public host
name in `allowed_hosts`. With Caddy:

```
mcp.example.com {
    reverse_proxy 127.0.0.1:8080
}
```

Rate limits and IP filtering belong in the proxy. `GET /healthz` answers `ok`
without a key.

### 5. Connect claude.ai

claude.ai connects from Anthropic's cloud, so the URL must be reachable over
public HTTPS on port 443. Add a custom connector with the URL
`https://mcp.example.com/mcp`. If the dialog offers an **API key** sign-in,
choose it, enter the key and send it as `Authorization`; otherwise choose
**No sign-in** and add the key under **Request headers** as `authorization`,
`x-api-key` or `x-auth-token`. claude.ai sends the value exactly as entered;
the server accepts the bare key or `Bearer <key>`. Set the write tools, and
above all `send_draft`, to ask before each use; the confirmation form comes on
top of that, it does not replace it.

### 6. Connect Claude Code

```sh
claude mcp add --transport http stalwart https://mcp.example.com/mcp \
  --header "Authorization: Bearer $STALWART_MCP_KEY"
```

## Using it safely

Tool results contain text other people wrote: mail, invitations, shared
calendars. The server marks it as untrusted, leaves out text a reader cannot
see (hidden HTML, invisible characters) and skips Junk unless its mailbox is
named, but no filter reliably stops an instruction hidden in a message. What
protects you is what each key can do:

- Give each use its own key with the lowest levels it needs.
- A `send` key reads mail and sends mail, so a stranger's message can ask the
  agent to send something. What stands in the way is the allowlist, the
  confirmation form and your client's "ask before each use". For more, read and
  draft with a `write` key, and send from a `send` key in a separate chat (in
  claude.ai, a second connector) that you use for nothing else.
- Keep the write tools, above all `send_draft`, on "ask before each use", and
  read what you approve. The form shows the start of a long body, not all of it.
- Do not give an agent that reads mail web browsing or fetch tools in the same
  chat: a fetched URL can carry your data out.
- Keep `send_allowed_recipients` short; avoid `"*"`.
- The tools say nothing about whether a sender is who it claims to be (no SPF,
  DKIM or DMARC results). Treat every message as written by a stranger.

## Operations

- **Rotating a key:** `keygen` a new one, add it, update the client, remove the
  old entry, restart.
- **Rotating the app password:** create a new one, replace the file, restart,
  then delete the old one in Stalwart.
- **Failed logins pause the server.** Stalwart bans an address after 100 failed
  logins a day, for every client behind it, until an administrator lifts it.
  After Stalwart rejects the app password (wrong or expired), stalwart-mcp
  stops calling it for 30 minutes; fix the password and restart. Each restart
  with a rejected password costs up to 3 failed logins again, so do not restart
  in a loop.
- **Usage log.** Every tool call writes one line with no content of the call:
  the key's name (`client`), `tool`, `outcome` (`ok`, or the error code, and
  for a refusal its `reason`), `duration_ms`, `result_bytes`, `truncated`,
  `items` (the entries of a list or search result, when it has one), `params`
  (the names of the arguments given, sorted, never their values) and, for
  `send_draft`, `confirmation` (`asked`, `confirmed`, `declined` or
  `not_available`). It never has argument values, ids, addresses, subjects,
  bodies, summaries, keys or passwords.

  ```
  INFO stalwart_mcp::mcp: tool call client="claude-ai" tool="search_emails" outcome="ok" duration_ms=212 result_bytes=18304 truncated=false items=25 params="from,text"
  ```

  Other lines are audit and warning lines. Those for writes, for a send asked
  for and for a mail sent carry opaque ids (the item, the draft, the
  submission), which tie a send to its draft; a few warnings carry an event's
  UID or href. They never carry content: no addresses, subjects, bodies,
  summaries, keys or passwords.
- **Log format.** The log goes to standard output as text, with control
  characters in a line (a newline in a client-chosen request id, say) written
  as escapes such as `\n`: one event is one line. Set `log_format = "json"`
  for one JSON object per line, with the fields of each event in `fields`:
  `jq 'select(.fields.message == "tool call") | .fields | {client, tool, outcome}'`.
- **Concurrency.** Stalwart allows 4 concurrent requests per account, shared
  with your other clients. The server uses at most 3 and retries when Stalwart
  is busy.
- **Verifying an image.** Images carry a build provenance attestation:

  ```sh
  gh attestation verify oci://ghcr.io/sebastianmarkow/stalwart-mcp:0.2.0 -R sebastianmarkow/stalwart-mcp
  ```

## Limits worth knowing

- **Deletes are permanent.** A Stalwart without the Enterprise archive keeps no
  copy, and neither does this server: it holds no user data between calls.
  `delete_item` says what it removed (kind, title, start or due date) and
  returns no text. An agent that may need the item again reads it first with
  `get_item` and `raw: true`.
- **What counts toward the limits.** Deletes: `delete_item`, `delete_draft`
  and `update_email` into Trash or Junk (Stalwart may empty both, so a move
  there is a deletion). Writes: `create_event`, `update_event`, `create_task`,
  `update_task`, `create_draft` and `update_email` (a move into Trash or Junk
  costs one write and one delete). A call that changed nothing (bad input, a
  stale etag, a refusal) is not counted; one whose outcome is unknown stays
  counted.
- **Recurring events.** A single occurrence cannot be edited or skipped; the
  whole series can (with `whole_series: true`) unless it has exceptions.
- **Time zones.** Ranges, all-day and floating times are read in
  `default_timezone`; `create_event` and `update_event` take a `time_zone` for
  the event itself.
- **Size.** Results stay under about 100,000 characters. `truncated` is the one
  sign that a result is incomplete.
- **The app password reaches files by id.** Stalwart's blob download and upload
  endpoints ignore its permission list, so it can fetch any blob of the account
  whose id it knows. `jmapEmailDestroy` (mail write) lets it destroy any email;
  the server uses it only on drafts.
- **Mail is plain text.** HTML is converted; no attachments in drafts, no
  forwarding. A reply draft quotes nothing and names no recipients by itself.
- **`send_draft` cannot see the user.** Whether a person saw the draft or the
  form is up to the client: set the tool to ask before each use. A client
  without forms sends on that approval alone; a client that shows forms and
  has nobody to answer them (Claude Code with `-p`, 2.1.346) gets
  `not_confirmed` every time.
- **Repeating a create call makes a second item** (or draft). After an error
  an agent has to look before it calls again; a draft too many is deleted with
  `delete_draft`.
- **Hidden channels remain.** The draft tools refuse characters a reader cannot
  see, but an agent that may send mail can still encode data in what is
  visible: a selector on an emoji or digit, a joiner between two emoji, spaces
  of different widths, the choice of words. No character check closes that.
  What bounds it is who mail can go to: keep `send_allowed_recipients` to
  people you would tell anyway.
- **Apple Reminders.** On a CalDAV account such as Stalwart, Reminders on
  iPhone and Mac has no subtasks, tags, smart lists or list groups; Apple
  offers those only for iCloud reminders. Title, notes, due date and completion
  are standard CalDAV fields; the tools read and write all four.

What this relies on in Stalwart, and how each point was verified:
[docs/stalwart-notes.md](docs/stalwart-notes.md).

## Development

```sh
cargo test        # needs Docker; starts Stalwart 1.3.1 containers itself
STALWART_IMAGE=stalwartlabs/stalwart:v1.3.2 cargo test   # try a new release
```

The evals (`cargo test --test evals -- --ignored --nocapture`) run Claude Code
headless against a real Stalwart and need a logged-in `claude`; they are not
part of `cargo test`. Each run writes `evals/report.md` (not tracked; email
addresses outside the example domains are redacted); after reading it, keep a
run with `cp evals/report.md evals/baseline.md`.

CI runs format, clippy, the tests and `cargo audit`. To release, set the
version in `Cargo.toml` and push a tag `vX.Y.Z` that matches it. The release
workflow checks the tag against the crate version, runs CI, pushes the image
with its provenance attestation to `ghcr.io`, and creates the GitHub release.

The design documents and plans the code was built from are in
[docs/superpowers/](docs/superpowers/): background for contributors, not
documentation of how to use the server.

## Licence

MIT, see [LICENSE](LICENSE). The Unicode data tables used for character
checks are under the Unicode licence, see [LICENSE-UNICODE](LICENSE-UNICODE).
