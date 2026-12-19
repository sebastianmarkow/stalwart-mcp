# stalwart-mcp email iteration 2 (write and send) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** `create_draft`, `delete_draft`, `update_email` (mail level `write`) and `send_draft` (level `send`, fail-closed policy), tested against Stalwart 1.3.1.

**Architecture:** Builds on the email read iteration: `MailAccess` gains `Write` and `Send`; the tools use the JMAP client (`Jmap::call`) with chained calls; send adds a small in-memory daily counter in `Ctx`.

**Spec:** `docs/superpowers/specs/2026-12-19-email-write-design.md` (and the read design it extends).

**Starts from:** `main` after the email read iteration is merged.

## Global Constraints

- All constraints of the email read plan (no mail content in logs, no deployment details in the repo — run the maintainer's local leak check before each commit, secrets never printed, Docker integration tests never skip, results within the budget).
- Stalwart permissions per level exactly as the spec's table; a task needing another stops and reports.
- `send_draft` is fail-closed: any missing configuration refuses; nothing is submitted before every check passes.
- Every task ends green on `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`.

## Review Focus

1. `send_draft` with a recipient outside the allowlist (also in `bcc`), with no allowlist configured, over the daily cap, for a non-draft, or twice concurrently: refused (or sent once), and bob's inbox stays empty (or holds one copy). Task 5.
2. `delete_draft` on a non-draft (an inbox message) is refused and the message survives. Task 3.
3. `create_draft` never places mail outside the drafts mailbox, and a reply gets correct `In-Reply-To`/`References`. Task 3.
4. A key below the level of a tool neither lists nor can call it (`mail_not_enabled`). Tasks 1, 3, 5.
5. No address, subject or body of a draft or sent mail appears in the captured logs. Task 6.

---

### Task 1: Mail levels `write` and `send`; config `[mail]`

- `MailAccess { None, Read, Write, Send }`; keygen `--mail` accepts all four. `Send` is **not** above `Write`: a `send` key sees `search_emails` and `get_email` limited to drafts, `delete_draft` and `send_draft`, and nothing else of mail (spec: trifecta split). `tools::refusal` encodes this per tool.
- Config `[mail] send_allowed_recipients: Option<Vec<String>>` (validated: exact address or `*@domain` or `*`), `send_limit_per_day: u32` (default 20, 1..=1000).
- Tests: config parsing and validation; visibility per level with synthetic specs; keygen.

### Task 2: Permission gate for write and send passwords

- Harness: `MAIL_WRITE_PERMISSIONS` and `MAIL_SEND_PERMISSIONS` (read set plus the spec's additions); `tests/mail_write_scope.rs`.
- Tests: the write password can `Email/set` create/update/destroy and `Identity/get` but `EmailSubmission/set` is `forbidden`; the send password can submit; both still cannot reach calendars-by-JMAP-other-than-allowed, contacts, files, credentials; account password control.
- **Gate:** a write password that can submit → stop and report.

### Task 3: `create_draft` and `delete_draft`

- `create_draft` as the spec says (identity lookup, drafts mailbox by role, keywords, reply headers, idempotency header, result as `get_email` plus `existing`).
- `delete_draft` refuses non-drafts (`not_a_draft`).
- Tests: new draft appears in drafts with `$draft`; reply headers and `Re:` subject; retry returns `existing: true` and the Message-ID is the derived one; no `X-` header is added; input bounds (51 recipients, 1,001-character subject, CR in a name or subject, address without `@`) → `invalid_argument`; different requests create different drafts; deleting an inbox message is refused and it survives; read key and `mail = "read"` key get `mail_not_enabled`.

### Task 4: `update_email`

- Keywords `$seen`/`$flagged`; move to a mailbox by id (must exist); move to trash (role `trash`); drafts refused (`is_draft`).
- Tests: mark read/unread, flag, move, trash; unknown mailbox id → `invalid_id`/`not_found`; draft refused; move into the drafts mailbox → `refused` (`drafts_mailbox`).

### Task 5: `send_draft`

- Checks in the spec's order; then `EmailSubmission/set` with `onSuccessUpdateEmail` (drafts → sent, `$draft` removed).
- In-memory counter per UTC day in `Ctx`.
- Tests: a `send` key does not list `list_mailboxes`, `get_thread`, `create_draft`, `update_email`; its `search_emails` returns only drafts, and with another `mailbox_id` or `include_junk` is `refused` (`drafts_only`); its `get_email` on an inbox message is `refused` (`not_a_draft`); send to bob (allowlist `*@example.com`) → bob's inbox has it within 5 s and the draft moved to sent; recipient outside allowlist (in `to`, in `bcc`) refused and bob gets nothing; no allowlist → `send_not_configured`; cap 1 → second send `send_limit_reached`; two concurrent `send_draft` calls on one draft → bob gets one copy, one call `not_a_draft`; a draft with `bcc` bob and `to` alice → bob gets it and neither copy has a `Bcc` header (else the spec's `has_bcc` fallback); the submission's envelope `rcptTo` equals the checked list (read back with `EmailSubmission/get` if the permission set allows, else a unit test on the request built); draft without recipients → `no_recipients`; `From` matching no identity → `unknown_sender`; non-draft refused; `mail = "write"` key → `mail_not_enabled`.

### Task 6: Log check, notes, iteration check

- Test: after all write/send tools ran with marker words, captured logs hold no marker, address, subject or the key.
- Notes: mail write/send facts (permissions, submission, delivery to a local account) in `docs/stalwart-notes.md`.
- fmt, clippy, tests twice; local leak check over the branch.
