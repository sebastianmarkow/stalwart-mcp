# stalwart-mcp mail write and send: design

Date: 2026-12-19. Status: decided by the maintainer working autonomously for
the user ("a fully working MCP for Stalwart emails, tasks, calendars ... build
it like a product MVP"). Extends `2026-12-19-email-design.md` (read path) with
its options (b) drafts and (c) send, and with organising mail.

## Intent

Agents can triage mail (mark read, flag, move, move to trash), write drafts
(new and replies), and, only where the user enabled it for a key, send a draft.
Sending is outward-facing and irreversible, so it is the most guarded tool in
the server.

## Mail levels per key

`mail = "none" | "read" | "write" | "send"` (default `none`).

| Level | Tools |
| --- | --- |
| `read` | `list_mailboxes`, `search_emails`, `get_email`, `get_thread` |
| `write` | the `read` tools, plus `create_draft`, `delete_draft`, `update_email` |
| `send` | **drafts only:** `search_emails` and `get_email` restricted to the drafts mailbox, `delete_draft`, `send_draft` |

**`send` does not include reading the inbox** (decided 2026-12-19 after the
prompt-injection research: the "lethal trifecta" of private data, untrusted
content and an outbound channel in one agent is the attack every source names;
the only reliable control is not combining them). The workflow is two keys:
an agent with a `write` key reads mail and prepares drafts; the user, or an
agent in a separate session with a `send` key, reviews drafts and sends them.
In claude.ai that means two connectors, used in different chats. A `send` key
asking for a non-draft gets `refused` (`not_a_draft`); its `search_emails`
always searches the drafts mailbox.

## Tools

- `create_draft { to, cc?, bcc?, subject?, body, reply_to_email_id?, idempotency_key? }`
  - Plain-text body only. `From` is the account's default identity
    (`Identity/get`); the draft goes into the mailbox with role `drafts` with
    keywords `$draft` and `$seen`, nowhere else.
  - A reply sets `In-Reply-To` and `References` from the original and
    `Re: <subject>` when no subject is given.
  - Retry-safe like the calendar creates: a key derived from the request (or
    from `idempotency_key`) becomes the draft's `Message-ID`
    (`<hex@domain of the From address>`); an existing draft in the drafts
    mailbox with that Message-ID is returned with `existing: true`. Not a
    custom header: an `X-` header would go out with the sent mail.
  - Returns the draft as `get_email` does, plus `existing`.
- `delete_draft { id }` destroys an email only if it has `$draft` and sits in
  the drafts mailbox; anything else is `refused` (`not_a_draft`).
- `update_email { id, unread?, flagged?, move_to_mailbox_id?, move_to_trash? }`
  changes keywords and mailboxes. Moving to trash replaces all mailboxes with
  the trash mailbox; nothing is destroyed. Drafts cannot be moved (use
  `delete_draft`).
- `send_draft { id }` sends an existing draft:
  1. The key has `mail = "send"`, else `mail_not_enabled`.
  2. `[mail] send_allowed_recipients` is configured, else `refused`
     (`send_not_configured`). Entries are exact addresses or `*@domain`;
     `"*"` allows anyone and has to be written explicitly.
  3. The email is a draft in the drafts mailbox (`not_a_draft`).
  4. Every recipient (`to`, `cc`, `bcc`) is allowed (`recipient_not_allowed`,
     naming the count, not the addresses), at most 50 recipients.
  5. Sends today (UTC, per server process) are below `send_limit_per_day`
     (default 20) (`send_limit_reached`).
  6. `EmailSubmission/set` with the identity whose address is the draft's
     `From`; on success the email moves to the sent mailbox and loses
     `$draft`.
  7. One audit log line: client, draft id, submission id, recipient count.
     No addresses or subjects. Refusals for the allowlist or the daily cap log
     a WARN line (client, reason, count) so an operator sees attempts.
  - Annotations: destructive, not idempotent, open world. The description
    tells the agent to show the user the draft and get an explicit yes first.
    The README tells users to set this tool to "ask every time" in their
    client; the server cannot see the user.

## Decisions added before implementation (2026-12-19)

Made by the maintainer while preparing the build; each closes a gap the text
above left open.

- **Explicit envelope.** `send_draft` builds the envelope itself: `mailFrom`
  is the identity's address, `rcptTo` is exactly the recipient list that
  passed the allowlist. It never sends `envelope: null`, so what was checked
  is what goes out (with null, RFC 8621 section 7.5 derives recipients from the
  headers itself). A draft whose `From` matches no identity is `refused`
  (`unknown_sender`); one without recipients is `refused` (`no_recipients`).
- **Bcc.** RFC 8621 section 7.5: "The server MUST remove any Bcc header
  field present on the message during delivery." A test checks bob's copy of
  a message with a Bcc has none. If Stalwart keeps it, `create_draft` rejects
  `bcc` and `send_draft` refuses drafts that carry one (`has_bcc`).
- **One send at a time.** `send_draft` holds a process-wide lock across the
  checks and the submission, so two concurrent calls for one draft send it
  once (the second sees `not_a_draft`). The daily count is taken before the
  submission and given back only when Stalwart rejects the submission; a
  timeout or transport error keeps it counted.
- **Input bounds.** At most 50 recipients in `to`, `cc` and `bcc` together;
  subject at most 1,000 characters; names at most 64; body at most 30,000
  characters (amended after review: the most `get_email` can always return in
  full, so a reviewer sees all of it; `send_draft` refuses any draft it could
  not show in full, `too_large_to_review`). Characters a reader cannot see are
  refused in drafts and before sending (`hidden_characters`).
  Addresses need exactly one `@`, no white space, at most 254 characters.
  Control characters are refused in addresses, names and the subject, and in
  the body except line feed and tab (`invalid_argument`).
- **Allowlist matching.** Case-insensitive over the whole address; `*@domain`
  matches that domain only, not its subdomains; no IDN normalisation (list
  both forms if needed).
- **`update_email` never moves into the drafts mailbox** (`refused`,
  `drafts_mailbox`): a moved message would sit among drafts without being one.
- **A `send` key's `search_emails`** searches the drafts mailbox only; a
  `mailbox_id` naming another mailbox, or `include_junk`, is `refused`
  (`drafts_only`).

## Stalwart permissions (app password `Replace` list)

| Level | Adds |
| --- | --- |
| `read` | `jmapMailboxGet`, `jmapEmailGet`, `jmapEmailQuery`, `jmapThreadGet` |
| `write` | `jmapEmailCreate`, `jmapEmailUpdate`, `jmapEmailDestroy`, `jmapIdentityGet` |
| `send` | `emailSend`, `jmapEmailSubmissionCreate` |

Names read in Stalwart's v1.3.1 source (`crates/registry/src/schema/enums.rs`).
The server holds one app password with the union for the highest level any
key uses; the per-key level is enforced by the server. A test proves for each
level that the password cannot do what the next level adds.

`jmapEmailDestroy` lets the password destroy any email; the server only uses
it on drafts. Stated in the README.

## Anti-goals

- Mail is sent without the key's `send` level, without a configured
  allowlist, or to a recipient outside it.
- A draft lands anywhere but the drafts mailbox, or a non-draft is destroyed.
- Mail content (addresses, subjects, bodies) reaches the log.

## Testing

Against the pinned Stalwart 1.3.1 with a second account `bob@example.com`:
sending to bob is delivered locally and checked in bob's inbox; sending to an
address outside the allowlist is refused before any submission. Permission
gate per level as in the read path.

## Left out (later, if asked)

HTML bodies, attachments in drafts, forwarding, permanent deletion, Sieve,
vacation replies, scheduled send, confirmation through MCP elicitation.
