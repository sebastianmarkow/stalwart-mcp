# Security model

stalwart-mcp sits between an AI agent and one Stalwart account. Agents read
text written by other people (mail, invitations, shared calendars), so the
design assumes an agent can be steered by what it reads. The protection is in
what each key may do, enforced by the server, not in filtering content.

## Keys

- One long random key per client, stored only as a SHA-256 hash.
- Sent in `Authorization: Bearer <key>` (or the bare key), `X-Api-Key` or
  `X-Auth-Token`; never in the URL.
- Each key has a calendar, a tasks, a contacts and a mail level (see the
  [README](../README.md#key-levels)). A key sees and can call only the tools
  its levels allow.
- Stalwart's calendar permissions cover events and tasks alike, so the
  separation between them is enforced by this server, per tool and per stored
  item. An item of a kind the key has no level for is `not_found` for it.

## Stalwart permissions

The server logs in with a Stalwart *app password*, never with the account
password. Create it with `Replace` permissions. One app password serves all
keys, so give it the rows for every level any of your keys has:

| For | Permissions |
| --- | --- |
| calendars and tasks | `authenticate`, `davCalPropFind`, `davCalGet`, `davCalQuery`, `davCalPut`, `davCalDelete` |
| contacts `read` | `authenticate`, `davCardPropFind`, `davCardGet`, `davCardQuery` |
| contacts `write` | the `read` row, plus `davCardPut`, `davCardDelete` |
| mail `read` | `authenticate`, `jmapMailboxGet`, `jmapEmailGet`, `jmapEmailQuery`, `jmapThreadGet` |
| mail `write` | the `read` row, plus `jmapEmailCreate`, `jmapEmailUpdate`, `jmapEmailDestroy`, `jmapIdentityGet` |
| mail `send` | the `read` and `write` rows, plus `emailSend`, `jmapEmailSubmissionCreate` |

Don't add `calendarSchedulingSend`: without it, the app password sends no
invitations. Give the password an expiry and note the date; the server
doesn't track it.

Creating one over JMAP, logged in as the account (this example grants the
calendar row; add the mail permissions you need to the same object):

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

Stalwart shows the secret only once. An account can hold at most five app
passwords, expired ones included.

## Changes to calendars and tasks

- **No lost edits.** Updates and deletes need the `etag` from the agent's
  read. If the item changed in the meantime, the call fails with `conflict`
  and nothing is overwritten.
- **A create never replaces anything.** A new event or task is stored under
  a fresh random name, on the condition that no item has that name. If one
  does, the server tries one other name and then gives up.
- **One item per call.** There are no batch writes: an approval of a tool
  call covers one change, one deletion or one send.
- **Ids can't leave the account.** An id is the item's collection and name
  in plain text (`default/dentist`). One that would lead anywhere else (dot
  segments, encoded separators, a query, another account's path) is refused
  before a request is sent to Stalwart. Each item has exactly one id: a
  second spelling of its name, such as `%61` for `a` or `%c3` for `%C3`, is
  refused too, so what a result echoes and what the log records is always
  the id the server gave out.
- **Nothing else changes.** An edit replaces only the lines it changes in the
  stored item; alarms, attachments, links and app-specific data stay byte for
  byte, and the write is refused if anything else would differ.
- **Invitations are read-only.** Items with attendees are never changed or
  deleted, so nobody is notified behind your back.
- **Recurring series.** Moving or deleting a whole series needs
  `whole_series: true`. A series with moved or removed occurrences can't be
  retimed.
- **Deletes are permanent.** Stalwart without its Enterprise archive keeps no
  copy, and this server keeps no user data between calls. An agent that may
  need an item again reads it first with `get_item` and `raw: true`.

## Changes to contacts

- **No lost edits.** Updates and deletes need the `etag` from `get_contact`.
  If anyone changed the contact in the meantime, the call fails with
  `conflict`; Stalwart checks it once more as it stores the change.
- **Nothing else changes.** Only the lines of the fields you name are
  rewritten, and the time of the last change. Everything else, such as a photo
  or an app's own fields, stays as it is.
- **Changes reach your devices.** A changed or deleted contact changes or goes
  on every phone that syncs it. Deletes are permanent.
- **Contacts and mail in one key.** A key that reads mail and changes contacts
  lets a message try to replace someone's address or number. Keep
  `update_contact` on "ask before each use", or give contacts a key of their
  own. Contacts don't widen `send_allowed_recipients`.

## Mail

- **Drafts stay drafts.** `create_draft` writes into the Drafts mailbox only,
  `delete_draft` destroys only drafts, and `organize_email` neither changes
  drafts nor moves anything into Drafts.
- **Mail is never edited.** `organize_email` marks, flags and moves a message
  that is not a draft, in Sent as in the inbox; no tool changes what a
  message says.
- **Sending is fail-closed.** `send_draft` needs the key's `send` level, and:
  - an allowlist (`send_allowed_recipients`) that covers every recipient
    (to, cc and bcc; at most 50). Without an allowlist nothing is sent.
    Entries are exact addresses, `*@domain` (that domain only) or `"*"`;
    matching ignores ASCII case only;
  - a draft from the account's own address;
  - room in the daily cap (`send_limit_per_day`, default 20, all keys
    together).

  The server sends one message at a time, to exactly the recipients it
  checked.
- **What is sent is what could be reviewed.** A stored draft, whoever wrote
  it, must satisfy what `create_draft` enforces:
  - only the headers From, To, Cc, Bcc, Subject, Message-ID, In-Reply-To,
    References, Date, MIME-Version, Content-Type and
    Content-Transfer-Encoding, each once;
  - one plain-text body, with no HTML version and no attachment;
  - 1 to 50 recipients, names up to 64 characters, a subject up to 1,000 and a
    body up to 30,000 characters;
  - no characters a reader can't see (zero-width and bidirectional controls,
    tag characters, stray variation selectors, piles of combining marks).
    Emoji with their selectors and joiners are fine.

  Anything else is refused as `not_sendable`, naming the rule it breaks.
  `get_email` shows up to 30,000 characters of a body, so every sendable draft
  can be read in full.

### Send confirmation

The server speaks MCP specification 2026-07-28 and older versions on the same
endpoint. When the client says it can show forms (MCP elicitation),
`send_draft` first returns a form for the person instead of sending. The form
shows from, to, cc, bcc and subject, as much of the body as fits in 4,000
characters, and a "Send this email now" checkbox. The mail goes out only when
the box comes back ticked, within 10 minutes, for the draft as shown, and
every other check passes again at that moment. Anything else (declining, no
answer, a changed draft, a restart in between) sends nothing and returns
`refused` with the reason `not_confirmed`.

| Client | Behaviour |
| --- | --- |
| claude.ai, Claude Code (interactive) | Per [Claude's documentation](https://claude.com/docs/connectors/building/elicitation.md), the form is shown. Not yet verified with this server. |
| Claude Code headless (`claude -p`) | Cancels every form: `send_draft` is always refused, nothing is sent. |
| Clients without form support or on older protocol versions | Not asked; the mail is sent on the client's own approval of the tool call. |

The server can't tell whether a person actually saw the form. Keep
`send_draft` on "ask before each use" in every client.

## Prompt injection

Results that carry other people's text start with a `content_warning`, text a
reader can't see (hidden HTML, invisible characters) is removed, and Junk is
left out of searches unless asked for. None of this reliably stops an
instruction hidden in a message, so:

- Give each client the lowest levels it needs. For the strongest separation,
  read and draft with a `write` key, and send from a `send` key in a separate
  conversation that does nothing else.
- Keep the tools that change data on "ask before each use", and read what you
  approve. The confirmation form shows only the start of a long body.
- Don't give an agent that reads mail web browsing or fetch tools in the same
  conversation; a fetched URL can carry data out.
- Keep `send_allowed_recipients` short; avoid `"*"`.
- The tools don't tell you whether a sender is who they claim to be. Treat
  every message as written by a stranger.
- An agent that may send can still hide data in visible text (word choice,
  spacing, emoji selectors). No character check prevents that; the allowlist
  bounds where it can go.

## Limits

- Each key may make 300 writes and 50 deletes (including moves into Trash or
  Junk) a day by default; more are refused with `limit_reached`. Set `limits`
  in the configuration. Counts are kept in memory and reset on restart.
- At most 256 connections are open at once. One without a request that has a
  valid key is closed after 10 seconds, or cut off after 20 if the client does
  not go along. Limiting requests per address is up to the reverse proxy.
- After Stalwart rejects the app password, the server stops calling it for 30
  minutes, to stay well below Stalwart's ban threshold of 100 failed logins a
  day per address. Fix the password and restart, and don't restart in a loop.
- Stalwart's blob endpoints ignore the app password's permission list, so the
  password can fetch any blob of the account whose id it knows.
  `jmapEmailDestroy` lets it destroy any email; the server uses it only on
  drafts.
- Logs never contain keys, passwords, or the content of mail or contacts (see
  [operations](operations.md#logs)).
