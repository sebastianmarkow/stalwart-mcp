# stalwart-mcp: built the way Anthropic builds connectors — design

Date: 2026-12-20. Decided by the owner in chat: hold publishing until this
is done; build an evaluation suite and send confirmation through MCP
elicitation; let a mail key send directly (no separate drafts-only key);
keep API-key sign-in and read-only invitations. The details below are the
maintainer's calls.

Sources: Anthropic, "Writing effective tools for agents" (evaluation-driven
tool design); claude.com/docs/connectors/building (review checklist,
elicitation, size limits).

## 1. Direct send

- Mail levels stay `none | read | write | send`, but they become a ladder:
  `send` is `write` plus `send_draft`. The drafts-only send key goes, with
  its special cases (`drafts_only`, the Drafts pin in `search_emails` and
  `get_email`, `Scope::Send`).
- What still guards a send: the key's `send` level; the configured
  recipient allowlist (fail-closed, to/cc/bcc); the daily send cap; one send
  at a time with the explicit envelope; the draft validator (create_draft's
  rules, the header allowlist, plain text only); and confirmation (§2).
- Accepted: one key can now read untrusted mail and send. The allowlist
  bounds where mail can go, and confirmation puts a person in front of each
  send where the client supports it. The README says this plainly and still
  suggests separate keys for people who want them.

## 2. Send confirmation through elicitation

- Serve MCP specification 2026-07-28 (answer `server/discover`, list it in
  `supportedVersions`) and keep serving the older versions from the same
  endpoint. Upgrade rmcp as needed.
- `send_draft` reads `params._meta["io.modelcontextprotocol/clientCapabilities"]`
  on every call. If it declares form elicitation, the first call returns an
  `input_required` result (multi round-trip requests) with one form:
  - `message` (at most 4,000 characters, plain text): From, To, Cc, Bcc,
    Subject, and the start of the body, with "(continues)" when cut;
  - one optional boolean field "Send this email now" (not `required`;
    missing or `false` means no);
  - `requestState`: the draft id and an expiry, authenticated with a key
    generated at process start (a restart invalidates pending
    confirmations).
- The answering call is accepted only with a valid, unexpired
  `requestState` for the same draft id and an explicit `true`. Then every
  send check runs again under the send lock (the draft may have changed)
  and the mail goes out. `decline`, `cancel`, `false`, a missing or
  tampered state, or a timeout: nothing is sent; the result is `refused`
  with reason `not_confirmed` and says the person did not confirm.
- A call that declares no elicitation (older spec versions, `claude -p`,
  other clients) sends as before, relying on the client's own tool
  approval. The tool keeps `destructiveHint: true`. The README tells people
  to keep `send_draft` on "ask before each use".
- Limits from Claude's docs: ≤ 4 requests per result, ≤ 9 rounds, result
  with `requestState` < 32 KiB, plan for 90 s to answer.

## 3. Evaluation suite

- `evals/`: 25–30 realistic tasks with checkable outcomes, written against
  seeded data in a test Stalwart (a calendar with recurring and all-day
  events and an invitation, task lists, an inbox with ordinary mail, a
  thread, Junk, a hostile message). Examples: "move Thursday's dentist to
  10:00", "what's on next week", "mark the tax task done", "reply to Anna
  that I'll come", "find the invoice from March and tell me the amount",
  "send the draft to Bob". Some tasks must end in a refusal (an invitation,
  a recipient off the allowlist).
- Each task: prompt, the key's levels, seed, and a verifier that checks the
  resulting state through CalDAV/JMAP (or the answer text for read tasks).
  A third of the tasks are held out and not used for tuning.
- Runner: an ignored integration test (`cargo test --test evals --
  --ignored`) that starts Stalwart and stalwart-mcp, seeds data, runs each
  task with `claude -p` (Claude Code headless, stream-json output, the
  server's tools only), verifies, and writes `evals/report.md`: success per
  task, tool calls, tokens, tool errors, duration, and a summary. It runs on
  the owner's Claude plan; no API key.
- Not in CI (it needs a logged-in Claude Code).

## 4. Tuning loop

Run the baseline, read the transcripts, change tool descriptions,
parameters or tools where agents struggle, rerun, and keep a change only
if the tuning set improves without the held-out set getting worse. Each
change is a commit with the before/after numbers in its message.

## Non-goals

OAuth; attendees and invitations; HTML or attachments in drafts; MCP Apps.

## 5. Usage log for improving the server

Evaluations show behaviour on chosen tasks; the log shows real use. Owner
decision (2026-12-20): one structured line per tool call, content-free.

- Fields: `client` (key name), `tool`, `outcome` (`ok`, or the error code
  plus the refusal `reason`), `duration_ms`, `result_bytes`, `truncated`
  (bool), `items` (the number of entries a list or search returned, when it
  has one), `params` (the names of the arguments given, sorted; never their
  values), `confirmation` for send_draft (`asked`, `confirmed`, `declined`,
  `not_available`).
- Never logged: argument values, ids of mail, addresses, subjects, bodies,
  summaries, keys, passwords, requestState.
- Output: the existing text format by default; `log_format = "json"` in the
  config switches every log line to JSON (one object per line), for `jq`.
- The server is stateless and no conversation id reaches it, so call
  sequences can only be read per key and by time; this is stated, not
  worked around.
- Tests: the line carries every field for a successful call, a refusal with
  its reason and an invalid argument; a call whose arguments hold marker
  values (an address, a subject, a body) leaves none of them in the
  captured log, in both formats.
