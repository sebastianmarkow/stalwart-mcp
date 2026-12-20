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
| mail `send` | + `send_draft` |

Every level is `none` unless the key says otherwise, and a key has to grant
something.

The calendar and the tasks level are apart: a key with `tasks = "write"` and
no calendar level manages task lists and never sees an event, and the other
way round. `list_collections`, `get_item` and `delete_item` work for both
kinds, so they look at what is stored: a key gets, changes and deletes only
items of a kind it has the level for. Anything else is `not_found` for it,
as an id that does not exist is (`not_permitted` where it may read and not
change), and `list_collections` shows it only the collections that hold
such items. A calendar that holds events and tasks appears for a tasks key
as holding tasks. Tasks are mostly your own notes, while calendars carry other
people's invitations: a tasks key reads far less text written by strangers.

The mail levels are a ladder: `write` includes `read`, and `send` is `write`
plus `send_draft`. A `send` key can therefore read mail that strangers wrote
and send mail, in one agent. Two things guard that: mail goes only to the
recipients you allow (`send_allowed_recipients`), and each send is confirmed
by a person where the client can ask one (see
[Send confirmation](#send-confirmation)). If you would rather keep reading
and sending apart, use two keys in two conversations (in claude.ai: two
connectors): give the one that reads and drafts `write`, and use the `send`
key only to review and send.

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
  (client, draft id, submission id, number of recipients, whether a person
  confirmed it; the result names no submission id) and each refusal
  for the allowlist, the cap or a missing confirmation a warning; neither
  holds addresses or subjects.
- **A person confirms each send, where the client can ask one:** see
  [Send confirmation](#send-confirmation). Where it cannot, the client's
  own approval of the tool call is all there is.
- **What is sent is what could be reviewed:** `send_draft` holds a stored
  draft to what `create_draft` writes, whoever wrote the draft. It checks:
  - the headers as stored: only From, To, Cc, Bcc, Subject, Message-ID,
    In-Reply-To, References, Date, MIME-Version, Content-Type and
    Content-Transfer-Encoding, each at most once (no Reply-To, Sender,
    Resent or X- header, no second Subject or To), and no group or comment
    in an address header;
  - the body: one plain text, no HTML version, no attachment;
  - the rules of `create_draft`: at least one To, at most 50 recipients,
    names of at most 64 characters, a subject of at most 1,000 and a body
    of at most 30,000, and no character a reader cannot see (zero-width
    and bidirectional controls, tag characters, stray variation selectors,
    piles of combining marks; emoji with their selector and joiners are
    fine).

  Anything else is refused as `not_sendable`, with the rule it breaks.
  `get_email` returns the first 30,000 characters of a body, so it shows
  sender, recipients, subject and text of every draft that can be sent in
  full. Not checked, and not shown: what the Message-ID, In-Reply-To,
  References and Date headers say, and the parameters of Content-Type.
- **Drafts stay drafts:** `create_draft` writes into the Drafts mailbox only,
  `delete_draft` destroys nothing but drafts, and `update_email` neither
  changes drafts nor moves anything into Drafts.
- **Logs** never contain keys, passwords, or mail content.
- **Limits per key:** by default a key may make 300 writes a day (creating
  and changing events, tasks, drafts and mail) and 50 deletes and moves
  into Trash or Junk a day; more are refused with the reason
  `limit_reached`, as a send over the daily cap is. Set `limits` in the
  config. Reads are not counted.
- **Six error codes:** `invalid_argument`, `not_found`, `conflict`,
  `not_permitted` (the key lacks a level; the message names it), `refused`
  (the server will not do it; with a stable `reason`) and `upstream_error`
  (Stalwart could not be reached, rejected the app password or refused the
  change; the message says which).
- **Size:** results stay under about 100,000 characters. claude.ai accepts
  about 150,000 per tool result; Claude Code saves results over 50,000
  characters to a file that Claude reads when it needs them.

## Quick start

### 1. Create the Stalwart app password

Create it for the account the agents should use, with `Replace` permissions.
The server holds one app password for all keys, so it needs the rows for
every level any of your keys has. The mail rows add up: `send` includes
`write`, which includes `read`.

| For | Permissions |
| --- | --- |
| calendars and tasks | `authenticate`, `davCalPropFind`, `davCalGet`, `davCalQuery`, `davCalPut`, `davCalDelete` |
| mail `read` | `authenticate`, `jmapMailboxGet`, `jmapEmailGet`, `jmapEmailQuery`, `jmapThreadGet` |
| mail `write` | the `read` row and `jmapEmailCreate`, `jmapEmailUpdate`, `jmapEmailDestroy`, `jmapIdentityGet` |
| mail `send` | the `read` and `write` rows and `emailSend`, `jmapEmailSubmissionCreate` |

Do **not** add `calendarSchedulingSend`. Give it an expiry (`expiresAt`) and
note the date yourself: the server does not know it and does not warn.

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
stalwart-mcp keygen --name claude-ai --calendar write --tasks write
stalwart-mcp keygen --name task-agent --tasks write     # tasks only
stalwart-mcp keygen --name planner --calendar write --tasks read
stalwart-mcp keygen --name mail-reader --mail read      # mail only
```

`--calendar` and `--tasks` take `none`, `read` or `write`. It
prints the key once (give it to the client) and the `[[keys]]` entry for
the config (only the hash is stored), and refuses a key that would grant
nothing. To allow sending, give a key `--mail send` **and** configure the
allowlist:

```toml
[mail]
send_allowed_recipients = ["*@example.com", "friend@example.org"]  # or ["*"]
send_limit_per_day = 20
```

Entries are exact addresses, `*@domain` (that domain, not its subdomains) or
`"*"` for anyone; matching ignores ASCII case only, so a look-alike letter
from another alphabet does not match. The daily count is kept in memory:
it starts again when the server restarts.

#### Send confirmation

The server speaks MCP specification 2026-07-28 and the older versions on the
same endpoint. When a `send_draft` call says that its client can show a form
(MCP elicitation), the call sends nothing. It returns a form for the person:

```
Send this email?
From: alice@example.com
To: bob@example.com
Cc: (none)
Bcc: (none)
Subject: Lunch on Friday
Body:
Hello Bob, ...
(continues)
```

with one checkbox, "Send this email now". The form shows addresses (not
display names) and as much of the body as fits in 4,000 characters; read the
whole draft with `get_email` first if it is longer. The mail goes out only
when the answer comes back with the box ticked, within 10 minutes, for the
draft as it was shown. Every other check (allowlist, daily cap, the rules
for drafts) runs again at that moment. Declining, closing the form, an
unticked box, a late answer, a changed draft, a restart of the server in
between, or no answer at all: nothing is sent, and the agent is told
`refused` with the reason `not_confirmed`. A draft whose sender, recipients
and subject do not fit in the form whole is not sent through such a client
(`not_sendable`).

What each client does:

| Client | What happens on `send_draft` |
| --- | --- |
| claude.ai chat (web, desktop, mobile) | According to [Claude's documentation](https://claude.com/docs/connectors/building/elicitation.md) it shows the form when it connects on 2026-07-28. Not tested here. |
| Claude Code, interactive | According to the same page it shows the form. Not tested here. |
| Claude Code headless (`claude -p`), version 2.1.346 | Says it can show forms and answers each one with `cancel` at once: `send_draft` is always refused as `not_confirmed`, nothing is sent. Observed. |
| A client on an older specification version, or one that declares no form elicitation | Is not asked. The mail is sent on the client's own approval of the tool call, as before. |

The server cannot tell whether a person really saw the form: it acts on the
answer the client sends. So keep `send_draft` on "ask before each use" in
every client, whether it shows the form or not.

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
above all `send_draft`, to ask before each use; the confirmation form comes
on top of that, it does not replace it.

### 6. Connect Claude Code

```sh
claude mcp add --transport http stalwart https://mcp.example.com/mcp \
  --header "Authorization: Bearer $STALWART_MCP_KEY"
```

## Using it safely

Tool results contain text other people wrote: mail, invitations, shared
calendars. The server marks it as untrusted, leaves out text a reader cannot
see (hidden HTML, invisible characters) and skips Junk unless its mailbox
is named, but no
filter reliably stops an instruction hidden in a message. What protects you
is what each key can do:

- Give each use its own key with the lowest levels it needs. An agent that
  only reads mail needs no `send`; an agent that keeps your task lists needs
  no calendar level.
- A `send` key reads mail and sends mail. A message from a stranger can ask
  the agent to send something; what stands in the way is the allowlist, the
  confirmation form and your client's "ask before each use". If that is not
  enough for you, read and draft with a `write` key, and send from a `send`
  key in a separate chat (in claude.ai, a second connector) that you use
  for nothing else.
- Keep the write tools, and above all `send_draft`, on "ask before each use",
  and read what you approve: in the client's own prompt and in the
  confirmation form. The form shows the start of a long body, not all of it.
- Do not give an agent that reads mail web browsing or web fetch tools in the
  same chat: a fetched URL can carry your data out.
- Keep `send_allowed_recipients` short; avoid `"*"`.
- The tools say nothing about whether a sender is who it claims to be (no
  SPF, DKIM or DMARC results). Treat every message as written by a stranger.

## Operations

- **Rotating a key:** `keygen` a new one, add it, update the client, remove the
  old entry, restart.
- **Rotating the app password:** create a new one, replace the file, restart,
  then delete the old one in Stalwart.
- **Failed logins get you banned:** Stalwart bans an address after 100 failed
  logins a day, for every client behind it, until an administrator lifts it.
  After Stalwart rejects the app password (wrong or expired), stalwart-mcp
  stops calling it for 30 minutes; fix the password and restart. Each
  restart with a rejected password costs up to 3 failed logins again, so do
  not restart in a loop.
- **Usage log:** every tool call writes one line, with no content of the
  call: the key's name (`client`), `tool`, `outcome` (`ok`, or the error code,
  and for a refusal its `reason`), `duration_ms`, `result_bytes`, `truncated`,
  `items` (the entries of a list or search result, when it has one), `params`
  (the names of the arguments given, sorted, never their values) and, for
  `send_draft`, `confirmation` (`asked`, `confirmed`, `declined` or
  `not_available`). The usage line never has argument values, ids, addresses,
  subjects, bodies, summaries, keys or passwords. The server keeps no
  conversation, so calls can be put in order only per key and by time.
  Other lines are audit and warning lines: those for writes, for a send
  asked for and for a mail sent carry opaque ids (the item, the draft, the
  submission), which tie a send to its draft, and a few warnings carry an
  event's UID or href. They never carry content: no addresses, subjects,
  bodies, summaries, keys or passwords. Example, as text:

  ```
  INFO stalwart_mcp::mcp: tool call client="claude-ai" tool="search_emails" outcome="ok" duration_ms=212 result_bytes=18304 truncated=false items=25 params="from,text"
  ```

- **Log format:** the log goes to standard output as text. Set
  `log_format = "json"` for one JSON object per line, for every line, with the
  fields of each event in the object `fields`:
  `jq 'select(.fields.message == "tool call") | .fields | {client, tool, outcome, duration_ms}'`.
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
  `create_draft` and `update_email` (a move into Trash or Junk costs one
  write and one delete). An update replaces what was stored and
  Stalwart keeps no copy, so the count bounds how much a key can overwrite
  in a day. A call that changed nothing (bad input, a stale etag, a
  refusal) is not counted; one whose outcome is unknown stays counted. The
  counts are kept in memory: they start again when the server restarts.
- **Invitations are read-only.** Items with attendees are never changed or
  deleted by the tools.
- **Recurring events:** a single occurrence cannot be edited or skipped; the
  whole series can (with `whole_series: true`) unless it has exceptions.
- **Changing an item:** a field left out or null stays; an empty text
  removes a text field, `alarms: []` the alarms, `priority: 0` the
  priority. A new time for an event names `start` and `end` together.
- **Time zones:** ranges, all-day and floating times are read in
  `default_timezone`. Only `create_event` and `update_event` take a
  `time_zone`, for the event itself.
- **`truncated`** is the one sign that a result is incomplete: a page was
  cut, Stalwart returned only part, a series could not be expanded in
  full, or a raw text was too large to return.
- **The app password reaches files by id:** Stalwart's blob download and
  upload endpoints ignore its permission list, so it can fetch any blob of the
  account whose id it knows. `jmapEmailDestroy` (mail write) lets it destroy
  any email; the server uses it only on drafts.
- Mail bodies are plain text (HTML converted); no attachments in drafts, no
  forwarding. A reply draft quotes nothing and names no recipients by itself.
- **`send_draft` cannot see the user.** It asks the agent to show the draft
  and get a yes first, and it asks the client for a confirmation form where
  the client says it has one. Whether a person saw either is up to the
  client: set the tool to ask before each use. A client without forms sends
  on that approval alone.
- **Unattended runs cannot confirm.** A client that says it shows forms and
  has nobody to answer them gets `not_confirmed` for every `send_draft`;
  Claude Code with `-p` (2.1.346) is one. There is no setting to switch the
  confirmation off.
- Repeating a `create_event` or `create_task` call makes a second item:
  each gets a random id. After an error an agent has to look before it
  calls again.
- Repeating a `create_draft` call writes a second draft: each draft gets a
  random `Message-ID` and none is looked for first. After an error, look in
  Drafts before calling again; a draft too many is deleted with
  `delete_draft`.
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
