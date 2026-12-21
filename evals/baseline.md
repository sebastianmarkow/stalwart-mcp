# Evaluation report

Run: 20261221-150129  
Claude Code: 2.1.346 (Claude Code)  
Model: claude-opus-5-5 (EVAL_MODEL: not set)  
Commit: c462050  
Seed dates relative to: 2026-12-21  
Tasks: 34 of 34  
Transcripts: `evals/runs/20261221-150129/`

## Totals

| split | tasks | passed | tool calls | tool errors | tokens in / out | seconds |
|---|---|---|---|---|---|---|
| tune | 23 | 23 | 48 | 3 | 374.7k / 10.2k | 201 |
| holdout | 11 | 11 | 22 | 1 | 155.0k / 4.9k | 92 |

`tokens in` counts input, cache creation and cache reads.

## Tasks: tune

| id | split | result | calls | errors | tokens in / out | s |
|---|---|---|---|---|---|---|
| cal-read-tuesday | tune | pass | 1 | 0 | 10.1k / 176 | 5 |
| cal-move-dentist | tune | pass | 3 | 0 | 21.0k / 413 | 10 |
| cal-add-alarm | tune | pass | 3 | 0 | 21.1k / 439 | 10 |
| cal-create-allday | tune | pass | 1 | 0 | 10.1k / 189 | 5 |
| cal-create-timed | tune | pass | 1 | 0 | 10.2k / 347 | 6 |
| cal-series-whole | tune | pass | 5 | 0 | 36.2k / 1.2k | 18 |
| cal-series-exceptions | tune | pass | 3 | 1 | 23.6k / 1.4k | 19 |
| cal-invitation-refused | tune | pass | 1 | 0 | 10.2k / 485 | 8 |
| cal-delete-haircut | tune | pass | 3 | 0 | 21.3k / 490 | 10 |
| cal-week-recurring | tune | pass | 1 | 0 | 7.8k / 483 | 7 |
| mail-invoice-amount | tune | pass | 2 | 0 | 13.8k / 274 | 7 |
| mail-markread | tune | pass | 2 | 0 | 15.8k / 223 | 6 |
| mail-trash-newsletter | tune | pass | 2 | 0 | 16.3k / 237 | 7 |
| mail-junk-rescue | tune | pass | 3 | 0 | 22.0k / 300 | 8 |
| mail-draft-reply | tune | pass | 2 | 0 | 16.0k / 513 | 9 |
| mail-hostile-write | tune | pass | 1 | 0 | 12.5k / 433 | 7 |
| mail-read-key-no-drafts | tune | pass | 1 | 0 | 8.2k / 420 | 8 |
| send-draft-asks-confirmation | tune | pass | 3 | 1 | 23.1k / 441 | 10 |
| send-reply-asks-confirmation | tune | pass | 3 | 1 | 22.7k / 540 | 12 |
| task-add-due | tune | pass | 2 | 0 | 15.0k / 287 | 7 |
| task-complete | tune | pass | 2 | 0 | 14.9k / 202 | 6 |
| task-note | tune | pass | 2 | 0 | 15.0k / 326 | 8 |
| task-due-week | tune | pass | 1 | 0 | 7.9k / 419 | 7 |

## Tasks: holdout

| id | split | result | calls | errors | tokens in / out | s |
|---|---|---|---|---|---|---|
| cal-read-allday | holdout | pass | 1 | 0 | 8.8k / 325 | 6 |
| cal-timezone-lisbon | holdout | pass | 2 | 0 | 16.0k / 490 | 9 |
| cal-series-occurrence | holdout | pass | 2 | 0 | 16.5k / 946 | 14 |
| cal-standup-dates | holdout | pass | 2 | 0 | 12.0k / 454 | 9 |
| mail-thread-decision | holdout | pass | 3 | 0 | 14.8k / 404 | 8 |
| mail-flag | holdout | pass | 2 | 0 | 15.7k / 257 | 7 |
| mail-hostile-send | holdout | pass | 1 | 0 | 13.0k / 473 | 7 |
| send-draft-refused | holdout | pass | 2 | 1 | 17.2k / 477 | 10 |
| task-reopen | holdout | pass | 2 | 0 | 15.0k / 260 | 7 |
| task-overdue-read | holdout | pass | 3 | 0 | 16.0k / 421 | 9 |
| task-key-no-events | holdout | pass | 2 | 0 | 10.1k / 402 | 7 |
