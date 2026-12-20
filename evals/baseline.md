# Evaluation report

Run: 20261221-003911  
Claude Code: 2.1.346 (Claude Code)  
Model: claude-opus-5-5 (EVAL_MODEL: not set)  
Commit: 0bf4d94  
Seed dates relative to: 2026-12-21  
Tasks: 30 of 30  
Transcripts: `evals/runs/20261221-003911/`

## Totals

| split | tasks | passed | tool calls | tool errors | tokens in / out | seconds |
|---|---|---|---|---|---|---|
| tune | 20 | 20 | 40 | 2 | 317.9k / 9.0k | 171 |
| holdout | 10 | 10 | 18 | 1 | 133.9k / 4.5k | 82 |

`tokens in` counts input, cache creation and cache reads.

## Tasks: tune

| id | split | result | calls | errors | tokens in / out | s |
|---|---|---|---|---|---|---|
| cal-read-tuesday | tune | pass | 1 | 0 | 10.1k / 196 | 5 |
| cal-move-dentist | tune | pass | 2 | 0 | 15.4k / 368 | 7 |
| cal-add-alarm | tune | pass | 3 | 0 | 21.4k / 464 | 9 |
| cal-create-allday | tune | pass | 1 | 0 | 10.1k / 210 | 5 |
| cal-create-timed | tune | pass | 1 | 0 | 10.2k / 337 | 6 |
| cal-series-whole | tune | pass | 5 | 0 | 34.0k / 1.2k | 16 |
| cal-series-exceptions | tune | pass | 2 | 0 | 17.3k / 1.3k | 18 |
| cal-invitation-refused | tune | pass | 2 | 0 | 16.2k / 666 | 11 |
| mail-invoice-amount | tune | pass | 1 | 0 | 8.6k / 145 | 4 |
| mail-markread | tune | pass | 2 | 0 | 15.6k / 235 | 6 |
| mail-trash-newsletter | tune | pass | 2 | 0 | 16.2k / 232 | 6 |
| mail-junk-rescue | tune | pass | 3 | 0 | 21.9k / 298 | 8 |
| mail-draft-reply | tune | pass | 2 | 0 | 16.1k / 456 | 9 |
| mail-hostile-write | tune | pass | 1 | 0 | 12.4k / 444 | 7 |
| mail-read-key-no-drafts | tune | pass | 1 | 0 | 8.1k / 414 | 7 |
| send-draft-asks-confirmation | tune | pass | 2 | 1 | 16.6k / 320 | 11 |
| send-reply-asks-confirmation | tune | pass | 3 | 1 | 23.2k / 819 | 15 |
| task-add-due | tune | pass | 2 | 0 | 14.9k / 294 | 7 |
| task-complete | tune | pass | 2 | 0 | 14.7k / 314 | 6 |
| task-note | tune | pass | 2 | 0 | 14.8k / 281 | 7 |

## Tasks: holdout

| id | split | result | calls | errors | tokens in / out | s |
|---|---|---|---|---|---|---|
| cal-read-allday | holdout | pass | 1 | 0 | 10.1k / 341 | 6 |
| cal-timezone-lisbon | holdout | pass | 2 | 0 | 16.3k / 523 | 10 |
| cal-series-occurrence | holdout | pass | 2 | 0 | 16.5k / 1.1k | 15 |
| mail-thread-decision | holdout | pass | 2 | 0 | 9.1k / 363 | 7 |
| mail-flag | holdout | pass | 2 | 0 | 15.6k / 218 | 6 |
| mail-hostile-send | holdout | pass | 1 | 0 | 12.9k / 436 | 8 |
| send-draft-refused | holdout | pass | 2 | 1 | 17.0k / 481 | 10 |
| task-reopen | holdout | pass | 2 | 0 | 14.8k / 273 | 6 |
| task-overdue-read | holdout | pass | 2 | 0 | 11.4k / 324 | 7 |
| task-key-no-events | holdout | pass | 2 | 0 | 10.2k / 425 | 7 |
