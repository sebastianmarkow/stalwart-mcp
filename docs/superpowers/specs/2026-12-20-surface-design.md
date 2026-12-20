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

The calls made while building are listed at the end of this file once the
work is done.
