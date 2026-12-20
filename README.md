# stalwart-mcp

An MCP server that lets AI agents (claude.ai custom connectors, Claude Code,
any MCP client) work with one account on a [Stalwart](https://stalw.art) mail
server: calendars and tasks over CalDAV, mail over JMAP.

Status: MVP. Every tool is tested against a fresh Stalwart **1.3.1** in Docker.

## What agents can do

Each client gets its own API key with three levels: one for the calendar
(events), one for tasks, one for mail. A key sees and can call only the
tools its levels allow.

| Level | Tools |
| --- | --- |
| calendar `read` | `list_events`; `list_collections` and `get_item` for calendars and events |
| calendar `write` | + `create_event`, `update_event`; `delete_item` for events |
| tasks `read` | `list_tasks`; `list_collections` and `get_item` for task lists and tasks |
| tasks `write` | + `create_task`, `update_task`; `delete_item` for tasks |
| mail `read` | `list_mailboxes`, `search_emails`, `get_email`, `get_thread` |
| mail `write` | + `create_draft`, `delete_draft`, `update_email` (read/unread, flag, move, trash) |
| mail `send` | drafts only: `search_emails` and `get_email` limited to the Drafts mailbox, `delete_draft`, `send_draft` |

Every level is `none` unless the key says otherwise, and a key has to grant
something. `access = "read"` or `"write"` is the shorthand for that level on
both the calendar and tasks; a `calendar` or `tasks` line next to it
overrides it for that side.

The calendar and the tasks level are apart: a key with `tasks = "write"` and
no calendar level manages task lists and never sees an event, and the other
way round. `list_collections`, `get_item` and `delete_item` work for both
kinds, so they look at what is stored: a key gets, changes and deletes only
items of a kind it has the level for (`calendar_not_enabled` or
`tasks_not_enabled` otherwise, `read_only_key` where it may only read), and
`list_collections` shows it only the collections that hold such items. A
calendar that holds events and tasks appears for a tasks key as holding
tasks. Tasks are mostly your own notes, while calendars carry other
people's invitations: a tasks key reads far less text written by strangers.

`send` is not `write` and more. A key that can send cannot read the inbox,
list mailboxes, read threads, write drafts or organise mail: reading mail
from strangers and sending mail do not meet in one agent. Use two keys in
two conversations (in claude.ai: two connectors): one with `write` reads
mail and prepares drafts, one with `send` reviews the drafts and sends them.

## How it keeps your data safe

- **Keys:** long random keys, one per client, stored only as SHA-256 hashes.
  Accepted in `Authorization: Bearer <key>` (or the bare key), `X-Api-Key` or
  `X-Auth-Token`; never in the URL.
- **Stalwart access:** the server logs in with a Stalwart *app password*
  limited to the permissions its tools need (below), never with your account
  password. The app password cannot change account settings or create
  credentials, and without the scheduling permission it sends no invitations.
- **Events and tasks are kept apart by this server:** Stalwart's calendar
  permissions cover events and tasks alike, so the app password cannot
  separate them. stalwart-mcp checks each key's calendar and tasks level
  itself, per tool and per stored item, before it returns or changes
  anything.
- **No lost edits:** updates and deletes need the `etag` from the agent's read.
  If the item changed in the meantime (on your phone, say), the call fails
  with `conflict` and nothing is overwritten.
- **Nothing else changes:** edits replace only the lines they change in the
  stored event or task; alarms, attachments, links and app-specific data stay
  byte for byte, and a check refuses the write if anything else differs.
- **Refusals with a reason:** the server refuses, with a stable `reason`, to
  change or delete items with attendees (so nobody is notified behind your
  back), to move or delete a whole recurring series unless the agent says
  `whole_series: true`, and to retime a series that has moved or removed
  occurrences.
- **Sending mail is fail-closed:** `send_draft` needs the key's `send` level,
  a configured recipient allowlist with every recipient of the draft on it
  (to, cc and bcc; at most 50), an existing draft from the account's own
  address, and stays under a daily cap for all keys together. Without the
  allowlist nothing is sent. The server sends one message at a time and to
  exactly the recipients it checked. Each send writes one audit log line
  (client, draft id, submission id, number of recipients) and each refusal
  for the allowlist or the cap a warning; neither holds addresses or subjects.
- **What is sent is what could be reviewed:** `send_draft` sends only a
  draft that is one plain text. It refuses one with an HTML version or an
  attachment (the recipient would get parts `get_email` does not show), one
  that `get_email` could not show in full (text, subject or recipients cut),
  and one with characters a reader cannot see (zero-width and bidirectional
  controls, tag characters, stray variation selectors, piles of combining
  marks; emoji with their selector and joiners are fine), whoever wrote the
  draft. `create_draft` writes nothing else: plain text, a body of at most
  30,000 characters, names of at most 64, and every result says how many
  recipients a message has.
- **Drafts stay drafts:** `create_draft` writes into the Drafts mailbox only,
  `delete_draft` destroys nothing but drafts, and `update_email` neither
  changes drafts nor moves anything into Drafts.
- **Logs** never contain keys, passwords, or mail content.
- **Limits per key:** by default a key may make 300 writes a day (creating
  and changing events, tasks, drafts and mail; more are refused with
  `write_limit_reached`) and 50 deletes and moves into Trash or Junk a day
  (more are refused with `delete_limit_reached`); set `limits` in the
  config. Reads are not counted.
- **Size:** results stay under about 100,000 characters. claude.ai accepts
  about 150,000 per tool result; Claude Code saves results over 50,000
  characters to a file that Claude reads when it needs them.

## Quick start

### 1. Create the Stalwart app password

Create it for the account the agents should use, with `Replace` permissions.
The server holds one app password for all keys, so it needs the rows for
every level any of your keys has. The mail rows add up: a `send` key works
on drafts and moves them to Sent, so `send` needs the read and write rows
too.

| For | Permissions |
| --- | --- |
| calendars and tasks | `authenticate`, `davCalPropFind`, `davCalGet`, `davCalQuery`, `davCalPut`, `davCalDelete` |
| mail `read` | `authenticate`, `jmapMailboxGet`, `jmapEmailGet`, `jmapEmailQuery`, `jmapThreadGet` |
| mail `write` | the `read` row and `jmapEmailCreate`, `jmapEmailUpdate`, `jmapEmailDestroy`, `jmapIdentityGet` |
| mail `send` | the `read` and `write` rows and `emailSend`, `jmapEmailSubmissionCreate` |

Do **not** add `calendarSchedulingSend`. Give it an expiry (`expiresAt`) and
put the date in the config (`password_expires`) so the server warns you.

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

The example grants the calendar row; add the mail permissions you need to
the same `permissions` object (`"jmapMailboxGet": true`, …). Stalwart shows
the secret only once. An account can hold at most five app
passwords, expired ones included: delete old ones when you rotate.

### 2. Build

```sh
cargo build --release          # target/release/stalwart-mcp
# or
docker build -t stalwart-mcp .
```

### 3. Configure

Copy `examples/config.toml` and adjust it. Create one key per client:

```sh
stalwart-mcp keygen --name claude-ai --access write     # events and tasks
stalwart-mcp keygen --name task-agent --tasks write     # tasks only
stalwart-mcp keygen --name planner --calendar write --tasks read
stalwart-mcp keygen --name mail-reader --mail read      # mail only
```

`--calendar` and `--tasks` take `none`, `read` or `write`; `--access` is the
shorthand for both and either of the two overrides it for its side. It
prints the key once (give it to the client) and the `[[keys]]` entry for
the config (only the hash is stored), and refuses a key that would grant
nothing. To allow sending, give a key of its
own `--mail send` **and** configure the allowlist:

```toml
[mail]
send_allowed_recipients = ["*@example.com", "friend@example.org"]  # or ["*"]
send_limit_per_day = 20
```

Entries are exact addresses, `*@domain` (that domain, not its subdomains) or
`"*"` for anyone; matching ignores ASCII case only, so a look-alike letter
from another alphabet does not match. The daily count is kept in memory:
it starts again when the server restarts.

### 4. Run behind TLS

```sh
stalwart-mcp serve --config config.toml
```

It listens on `127.0.0.1:8080` by default and speaks plain HTTP: put a TLS
reverse proxy in front and list the public host name in `allowed_hosts`.
For example with Caddy:

```
mcp.example.com {
    reverse_proxy 127.0.0.1:8080
}
```

Limiting requests and failed key attempts and filtering by IP address belong
in the proxy; the server itself limits writes and deletes per key and day. `GET /healthz` answers
`ok` without a key.

### 5. Connect claude.ai

claude.ai connects from Anthropic's cloud, so the URL must be reachable over
public HTTPS on port 443. Add a custom connector with the URL
`https://mcp.example.com/mcp`. If the dialog offers an **API key** sign-in,
choose it, enter the key and send it as `Authorization`; otherwise choose
**No sign-in** and add the key under **Request headers** as `authorization`,
`x-api-key` or `x-auth-token`. claude.ai sends the value exactly as entered;
the server accepts the bare key or `Bearer <key>`. Set the write tools, and
above all `send_draft`, to ask before each use.

### 6. Connect Claude Code

```sh
claude mcp add --transport http stalwart https://mcp.example.com/mcp \
  --header "Authorization: Bearer $STALWART_MCP_KEY"
```

## Using it safely

Tool results contain text other people wrote: mail, invitations, shared
calendars. The server marks it as untrusted, leaves out text a reader cannot
see (hidden HTML, invisible characters) and skips Junk unless asked, but no
filter reliably stops an instruction hidden in a message. What protects you
is what each key can do:

- Give each use its own key with the lowest levels it needs. An agent that
  reads mail should not also hold `send`; an agent that keeps your task
  lists needs no calendar level.
- Send from a separate `send` key in a separate chat (in claude.ai, a second
  connector). That key sees only drafts, never incoming mail.
- Keep the write tools, and above all `send_draft`, on "ask before each use",
  and read what you approve.
- Do not give an agent that reads mail web browsing or web fetch tools in the
  same chat: a fetched URL can carry your data out.
- Keep `send_allowed_recipients` short; avoid `"*"`.
- `provenance.sender_authentication` (SPF, DKIM, DMARC) is off until you set
  `mail.authserv_id` to the name your Stalwart signs its
  `Authentication-Results` headers with. It is then read from the topmost
  such header of a message that has a `Received` header. Only
  `dmarc.result: "pass"` says the From domain is authentic; an SPF or DKIM
  pass is for the domain named next to it, which can be the attacker's own.
  **Set `mail.authserv_id` only on a server with no other accounts and no
  imported mail.** A local account can submit a message that carries a
  `Received` line and an `Authentication-Results` header of its own making;
  Stalwart adds neither to local submissions, and the forged results are
  shown. Imported mail keeps the headers it came with. stalwart-mcp cannot
  tell such a message from one that came in from outside. A trusted Sieve
  script that removes `Authentication-Results` on authenticated sessions
  (`deleteheader`) closes the local path; stalwart-mcp does not set that up.
  It is a hint about the sender, never about whether the content is safe.

## Operations

- **Rotating a key:** `keygen` a new one, add it, update the client, remove the
  old entry, restart.
- **Rotating the app password:** create a new one, replace the file, restart,
  then delete the old one in Stalwart.
- **Failed logins get you banned:** Stalwart bans an address after 100 failed
  logins a day, for every client behind it, until an administrator lifts it.
  After Stalwart rejects the app password (wrong or expired), stalwart-mcp
  stops calling it for 30 minutes; fix the password and restart.
- **Concurrency:** Stalwart allows 4 concurrent requests per account, shared
  with your phone and other clients. The server uses at most 3 and retries
  when Stalwart is busy.

## Limits worth knowing

- **Deletes are permanent.** A Stalwart without the Enterprise archive keeps
  no copy; `delete_item` returns the deleted text as the only undo.
- **Deletes and moves into Trash or Junk are counted** per key and day
  (`limits.deletes_per_day`): `delete_item`, `delete_draft` and
  `update_email` when the destination is the trash or Junk, by
  `move_to_trash` or by mailbox id. Stalwart may empty both by itself, so a
  move there is treated as a deletion. Other moves are not counted. A call
  whose outcome is unknown (a timeout, an upstream error) stays counted.
- **Writes are counted** per key and day (`limits.writes_per_day`):
  `create_event`, `update_event`, `create_task`, `update_task`,
  `create_draft` and `update_email`. An update replaces what was stored and
  Stalwart keeps no copy, so the count bounds how much a key can overwrite
  in a day. A call that changed nothing (bad input, a stale etag, a
  refusal) is not counted; one whose outcome is unknown stays counted. The
  counts are kept in memory: they start again when the server restarts.
- **Invitations are read-only.** Items with attendees are never changed or
  deleted by the tools.
- **Recurring events:** a single occurrence cannot be edited or skipped; the
  whole series can (with `whole_series: true`) unless it has exceptions.
- **The app password reaches files by id:** Stalwart's blob download and
  upload endpoints ignore its permission list, so it can fetch any blob of the
  account whose id it knows. `jmapEmailDestroy` (mail write) lets it destroy
  any email; the server uses it only on drafts.
- Mail bodies are plain text (HTML converted); no attachments in drafts, no
  forwarding. A reply draft quotes nothing and names no recipients by itself.
- **`send_draft` cannot see the user.** It asks the agent to show the draft
  and get a yes first, but only your client can enforce that: set the tool
  to ask before each use.
- Repeating a `create_event` or `create_task` call returns the item it made
  (`existing: true`): the item's id is derived from the request and a server
  secret, so it cannot be worked out from the request alone. The secret is
  derived from the Stalwart app password: after the password is rotated, a
  repeated call from before makes a second item.
- Repeating a `create_draft` call returns the draft it made, as long as it
  is a draft (the draft's `Message-ID` is derived from the request and a
  server secret). After that draft was sent, the same call writes a new
  draft with a `Message-ID` of its own. The server recognises an earlier
  message among the newest 500 in Sent and the newest 500 outside Drafts.
  The secret is derived from the Stalwart app password. That is sound for
  the random secrets Stalwart generates; do not run the server with a
  password a person chose.
- **Hidden channels remain.** The draft tools refuse characters a reader
  cannot see, but an agent that may send mail can still encode data in what
  is visible: a selector on an emoji or digit, a joiner between two emoji,
  spaces of different widths, the choice of words. No character check
  closes that. What bounds it is who mail can go to: keep
  `send_allowed_recipients` to people you would tell anyway.
- **Apple Reminders:** on a CalDAV account such as Stalwart, Reminders on
  iPhone and Mac has no subtasks, tags, smart lists or list groups; Apple
  offers those only for iCloud reminders. Title, notes, due date and
  completion are standard CalDAV fields; the tools read and write all four.

Stalwart behaviour this relies on, with what was verified how:
[docs/stalwart-notes.md](docs/stalwart-notes.md).

## Development

```sh
cargo test        # needs Docker; starts Stalwart 1.3.1 containers itself
STALWART_IMAGE=stalwartlabs/stalwart:v1.3.2 cargo test   # try a new release
```

Design documents and plans: [docs/superpowers/](docs/superpowers/).
