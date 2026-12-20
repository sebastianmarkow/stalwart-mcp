# stalwart-mcp: simplification — design

Date: 2026-12-20. Status: decided by the user after a read-only
simplification review; the details below are the maintainer's calls.

## Intent

stalwart-mcp is run by one person, with a handful of API keys, behind a TLS
proxy, for one Stalwart account. Some of its defences cost more code and more
ways to go wrong than the harm they prevent in that setting. This change
removes those, keeps every hard line, and adds the one bound that was
missing: how much a key may overwrite in a day.

## Decisions

1. **A daily write budget replaces the per-key call limit.**
   `limits.calls_per_minute` and its fixed-window count in the key check go.
   It did not hold Stalwart's 1000 requests a minute per account (one tool
   call fans out into several requests), Stalwart bans only for failed
   logins, and the server already sends at most 3 requests at once. What was
   unbounded is overwriting: `update_event` and `update_task` replace content
   Stalwart keeps no copy of.
   New: `limits.writes_per_day` (default 300, 1 to 100000), per key and UTC
   day. It counts `create_event`, `update_event`, `create_task`,
   `update_task`, `create_draft` and `update_email`. Deletes keep their own
   cap, `send_draft` its own. Same rules as the delete cap: taken before the
   call, given back when the error says nothing changed, kept when the
   outcome is unknown. Over the budget: `refused`, reason
   `write_limit_reached`.
   *Risk accepted:* a key can make any number of read calls; a proxy can
   limit requests if that is ever wanted.

2. **Drafts are not retry-safe.** `create_draft` gives each draft a random
   `Message-ID` (`<random-hex@domain of From>`) and takes no
   `idempotency_key`. The derived id, the lookup for an earlier draft, the
   count of earlier sent messages, their 500-message windows and group
   split, `repeated_too_often`, the creation lock and the draft id key go.
   `keys::hmac_sha256` and the item name key stay: event and task names are
   keyed with them.
   *Risk accepted:* a repeated call can leave a second, unsent draft. A
   draft is visible, harmless until sent, and sending has its own checks.

3. **No Authentication-Results parsing.** `provenance.sender_authentication`,
   its parser and `mail.authserv_id` go. `provenance` keeps `source`,
   `trusted` and `mailbox_role`.
   *Risk accepted:* the agent gets no DMARC hint. The feature was off by
   default and only safe on a server with one account and no imported mail.

4. **Old config keys do not break startup.** `limits.calls_per_minute` and
   `mail.authserv_id` are still accepted, ignored, and reported at startup
   with a warning ("no longer used: …"). Every other unknown key is still an
   error.

5. **A password known to be expired pauses logins from the start.** When
   `stalwart.password_expires` is in the past at startup, the auth latch
   starts tripped: no login is attempted and calls get the `upstream_auth`
   error, which says the password may have expired. Before, every restart
   with an expired password cost up to 3 failed logins toward Stalwart's ban
   at 100 a day. The latch behaves as after a rejection: one probe per 30
   minutes. The daily expiry warning stays.
   *Risk accepted:* a wrong date in the config delays the first login by up
   to 30 minutes; the startup warning names the date.

6. **Reading oversized messages is planned more simply.** One request for a
   page or thread; when Stalwart's answer is too large to read, each message
   is asked for alone, and one that is still too large is marked
   `too_large: true`. The batch/solo plan, the 10-way group split and the
   per-value limiting go, as far as the tests in `tests/mail_bombs.rs` allow
   (they stay unchanged; if the simple plan cannot keep them green, the
   smallest simplification that does is kept and ruled on in the ledger).
   The 4 MiB budget for body values stays, shared equally by the values of
   one call.
   On a page or in a thread a message with more than 20 text parts (the
   number converted of a message anyway) is listed without its text
   (`too_large: true`), so one message cannot shorten what is read of its
   neighbours; `get_email` reads it.
   *Risk accepted:* the bound on converted text rests on Stalwart honouring
   `maxBodyValueBytes`, with the 32 MiB response cap behind it.

Writes and deletes are counted by one mechanism (`Ctx::counted`).

## Kept, and why

- **The send path** (allowlist fail-closed, explicit envelope, one send at a
  time, plain text only, reviewability and hidden-character checks, the
  counter rules) and **the split that limits send keys to drafts**: sending
  is the one action that leaves the account and cannot be undone.
- **Calendar/tasks levels and per-object checks; attendee and series
  guards; etags and If-Match; the preservation guard:** they are what makes
  a write safe to approve.
- **The auth latch** (single probe, 30 minutes): Stalwart's ban hits every
  client behind the address.
- **The 32 MiB response cap, id and path checks, host pinning, Origin/Host
  checks, the collection delete refusal, the delete cap, the call
  deadline.**
- **Reading mail:** the raw-value budget per call (it bounds HTML
  conversion), `too_large: true`, the rule that one hostile message never
  fails a page or thread, and `send_draft`'s `too_large_to_review`.
- **The hidden-text HTML tokenizer and the Unicode tables:** built, tested,
  and the main content defence against prompt injection.
- **HMAC-keyed event and task names.**
- **The own accept loop** with header timeout and connection cap, for
  deployments without a proxy.

## Tests

Each change is made test-first; tests of removed behaviour are removed with
it. Named additions: concurrent writes stay within the budget, a refused
write gives its count back, reads are not counted; two identical
`create_draft` calls make two drafts with different Message-IDs; both old
config keys load with a warning; an expired password sends zero requests
upstream.
