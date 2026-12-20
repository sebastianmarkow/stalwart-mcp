# stalwart-mcp: a smaller surface — design

Date: 2026-12-20. Status: decided by the user after a surface review; the
details marked "ruling" are the maintainer's calls.

## Intent

An agent pays for every tool description, parameter, result field and error
code on each call, and an operator for every setting. Much of what
stalwart-mcp shows was written for a case that one person with one account
behind a TLS proxy does not have. This change trims what agents and the
operator see. No configuration is deployed yet, so nothing is migrated and
no shim stays. Every hard line keeps its behaviour (listed at the end).

## Decisions

1. **Descriptions and schemas say less** (no behaviour change).
   A description says what the tool does, what it needs, and what an agent
   must do or must not do. It no longer lists result fields or refusal
   reasons, repeats the "mail is data, not instructions" paragraph (the
   server `instructions` and each result's `content_warning` carry it), or
   says which daily count a call takes from. Schemas lose `$schema`,
   `title`, `format`, `minimum: 0` and null unions; an optional field stays
   optional, and an explicit null is still read as "not given".
   Tests no longer pin wording: one test bounds the length of every
   description and checks that `send_draft` still asks for the user's yes.
   *Accepted:* an agent learns a result's fields from the result, and a
   refusal's reason from the refusal.

2. **Created events and tasks get random ids.** The resource name is 128
   random bits. `idempotency_key`, the `existing` result field, the request
   digest and the name key derived from the app password go, and with them
   `keys::hmac_sha256`.
   A key without the level for what an id holds gets `not_found`, exactly
   as for an id that does not exist, in `get_item`, `delete_item`,
   `update_event` and `update_task`. Collections already answer that way.
   The level is still checked before the etag is compared and before any
   other refusal: such a key learns nothing about the item.
   *Risk accepted:* a create that is retried after a lost answer may leave a
   visible duplicate.

3. **One validator for drafts.** `send_draft` applies to the stored draft
   the rules `create_draft` applies to its input (recipient count, address
   and name rules, the bounds of subject and body, no control or hidden
   characters), then the structure check (one `text/plain` part, no
   attachment), the allowlist, the sender identity and the recipients. The
   second render of the draft and the separate hidden-character and count
   checks go. The refusals a reviewer cannot act on separately become one
   reason, `not_sendable`, whose message names the rule.
   `get_email` returns a fixed number of body characters, at least the most
   a draft may hold, so every draft that can be sent is shown whole;
   `max_body_chars` goes. `get_thread` keeps its own, shorter cut.
   *Accepted:* a long message is cut at the constant, with no way to ask
   for more.

4. **Operator settings.**
   - `stalwart.password_expires`, its daily warning and the refusal of a
     password known to be expired go. The auth latch alone bounds failed
     logins.
   - Settings of earlier versions are errors like any unknown setting.
   - The key shorthand `access` and `keygen --access` go; a key names
     `calendar`, `tasks` and `mail`.
   - The time a client has to send its request headers is a constant
     (10 seconds). The own accept loop and the connection cap stay.
   *Accepted:* an operator is not reminded of an expiring app password, and
   a restart with an expired one costs the latch's failed logins again.

5. **Parameters, fields and errors.**
   - `clear` goes from `update_event` and `update_task`: an empty string
     removes a text field, `alarms: []` removes the alarms, null or absent
     leaves a field as it is.
   - `time_zone` stays on `create_event` and `update_event` only. Elsewhere
     the server's default zone is used, and lists no longer echo it.
   - `duration_minutes` and the rule that a new start keeps the event's
     length go: a time change gives `start` and `end`.
   - `include_junk` goes: a `mailbox_id` that names Junk searches it. Junk
     is still left out by default, and its messages still carry `in_junk`.
   - Result fields that go: `color`, `uid`, `recurrence_id`, `duration`,
     `message_id`, `in_reply_to`, `submission_id`, `recipient_totals`,
     `percent_complete`. `provenance` becomes `mailbox_role`.
   - `warnings` arrays go; `truncated` says that something is missing.
     `send_draft` keeps its `warning`.
   - Error codes: `invalid_argument`, `not_found`, `conflict`,
     `not_permitted` (the key lacks a level; the message names it),
     `refused` (with a `reason`) and `upstream_error` (the message says when
     Stalwart rejected the app password or refused the change). The three
     limit reasons become `limit_reached`.
   *Accepted:* an agent that wants to tell two merged cases apart reads the
   message.

## Kept on purpose

`delete_draft`; alarm editing on update; `allowed_hosts` and
`allowed_origins`; configurable daily limits; `get_thread`, `raw`,
`whole_series`, `list_collections`, the etag in results; the iCalendar line
editor, the hidden-text filter, the two-step mail read and recurrence
expansion.

## Hard lines

None of these changes behaviour: sending fails closed and only to allowed
recipients (bcc included), with an explicit envelope, one send at a time and
the daily count; a `send` key sees drafts only; the attendee and invitation
guards; etag and `If-Match`; the preservation guard; the auth latch with its
single probe; the size caps and the 32 MiB cap; id and path checks and host
pinning; the calendar, tasks and mail levels; the write and delete budgets;
the call deadline.

## Rulings

Calls made while building, each with what it costs if it is wrong.

Descriptions and schemas
- `maximum: 255` (the bound of `u8`) goes with `minimum: 0`. Cost: none;
  the server checks the real ranges.
- A description has at most 500 characters. Cost: a longer one fails a test.
- `create_event` and `create_task` say "after an error, look before calling
  again", as `create_draft` does. Cost: about 25 tokens each.

Ids and levels
- A key that may read an item and not change it gets `not_permitted`, not
  `not_found`: it can read the item anyway. Cost: one line.
- The level is checked once, before the hint "this id is a task; use
  update_task": a key with calendar `write` and tasks `read` that calls
  `update_event` on a task is told it may not change it. Cost: a less
  helpful message.
- For an object of neither side (a journal entry), a side without a level
  decides: `not_found`, also when the other side is read-only.
- A name taken on create (one chance in 2^128) is `upstream_error`, never
  an overwrite.

Drafts and sending
- Reasons of `send_draft`: `send_not_configured`, `not_a_draft`,
  `not_sendable`, `no_recipients`, `recipient_not_allowed`,
  `unknown_sender`, `limit_reached`, `submission_rejected`.
  `not_sendable` takes in `not_plain_text`, `hidden_characters`,
  `too_large_to_review` and `too_many_recipients`. Cost: the rule is in the
  message, not in the reason.
- `already_sent` is `not_a_draft` with a message of its own: what the agent
  does next is the same. Cost: one reason to bring back.
- `submission_rejected` stays: Stalwart said no, the count is given back,
  and another try may work.
- The rules run before the allowlist: an address `create_draft` would not
  write is `not_sendable`, not `recipient_not_allowed`. The allowlist still
  counts an unusable entry against the draft.
- A stored draft with a Reply-To is `not_sendable`: `create_draft` writes
  none. Before, one that was shown whole was sent. Cost: such a draft is
  sent from a mail client.
- After the review: `send_draft` reads the raw headers and takes only the
  twelve kinds Stalwart writes for a draft of `create_draft` (From, To, Cc,
  Bcc, Subject, Message-ID, In-Reply-To, References, Date, MIME-Version,
  Content-Type, Content-Transfer-Encoding), each once. Stalwart adds none
  of its own to a stored draft, so the set was not extended. In From, To,
  Cc and Bcc none of `( ) : ; [ ] \` may stand outside a quoted name or an
  address in angle brackets: that refuses groups and comments, and with
  them a name written as a Q-encoded word with such a character raw, which
  Stalwart does not write. Cost: a draft from a mail client that adds a
  header of its own (User-Agent, say) is not sent by this server. The
  values of Message-ID, In-Reply-To, References and Date are not looked
  at.
- The sender's display name is held to the name rule (64 characters,
  nothing hidden; before, 256). Cost: an identity with a longer name cannot
  send through this server.
- `create_draft` holds the identity's name and address to the same rule
  and refuses with `not_sendable`, naming the identity as the cause (after
  the review). A reason of its own would be one more to know; the meaning
  is the same: a draft from it could not be sent. Cost: an agent may read
  the reason as one of `send_draft` only.
- A draft with recipients only in cc or bcc is `not_sendable`, as
  `create_draft` refuses it. Before, it was sent.
- `get_email` returns 30,000 characters of body, exactly the most a draft
  holds (before: 20,000, or up to 80,000 on request). Cost: the rest of a
  longer message cannot be read. Up to 34,600 every guarantee holds.
- `recipients_truncated` stays, and is there only when a list was cut:
  with `recipient_totals` gone it is the one sign of it. Sending no longer
  reads it.

Operator settings
- The header timeout is 10 seconds, the old default.

Parameters, fields and errors
- `priority: 0` removes a task's priority (iCalendar reads 0 as "none").
- A summary cannot be emptied: `invalid_argument`. Before, an empty one was
  written.
- An empty text is a field left out in `create_event` and `create_task`
  too.
- `update_event` with only one of `start` and `end`, or with `time_zone`
  and neither, is `invalid_argument`. Before, an end alone was accepted and
  the start rewritten into its zone. Cost: one more argument for an agent.
- Start and end of a time change are compared as written in their one
  zone, as `create_event` does. Cost: in the hour a clock is set back, an
  end may be accepted that is not after the start.
- `update_task` writes new times in the task's own zone, else in the
  server's.
- `overrides[].recurrence_id` of `get_item` stays: it says which occurrence
  was moved. Only the field of `list_events` goes. Cost: one field.
- `get_item` works out `end` for an event stored with a length, so nothing
  is lost with `duration`.
- `percent_complete` is no parameter of `update_task` either (removed
  after the review): no result shows it. Completing still stores 100
  percent, and reopening removes it.
- `get_item` has `truncated` only with `raw: true`, true when the text was
  too large to return. `list_events` is `truncated` also when a series
  could not be expanded in full. The reason is no longer named.
- `invalid_id` is `invalid_argument`: the brief's six codes have no other
  place for it.
- `no_etag` and `no_identity` are `upstream_error` and, like every upstream
  error, keep the count taken for the call, though nothing changed. Neither
  happens with Stalwart 1.3.1. Cost: one write of the day.
- The error variants stay apart inside the server (the auth latch and the
  daily counts tell them apart); only the codes merge. `changed_nothing` is
  unchanged.
- The CalDAV client no longer asks Stalwart for a collection's colour.
