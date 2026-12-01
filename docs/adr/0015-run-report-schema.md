# Store and return a structured run report

Status: accepted · 2026-12-01

## Context

Orchestrators read free text after each run to work out what finished, which
criteria were met and what remains blocked. The wording varies by harness and
subagent. The orchestrator pays to read that text on each run and must infer
whether the result satisfies the brief.

## Decision

`spawn_agent` accepts an optional list of 1 to 20 checkpoints
with `id` and `text`. Each id is unique and uses 1 to 40 characters from
`[A-Za-z0-9_.-]`. Each text contains 1 to 500 characters. Invalid checkpoints
return `INVALID_REQUEST`. The supervisor stores them in `runs.checkpoints_json`
and appends a **Definition of done** list to the subagent's prompt in
`- <id>: <text>` form. The subagent continues to follow its existing final-result
instructions.

The supervisor stores the report in `runs.report_json`. The report has a
required `status` of `done`, `blocked`, `partial`, `failed` or `unknown`.
The optional fields are `checkpoints` with `{id, met, evidence}` entries,
`blockers` and `changed_files` as lists of strings, `pr_url`, `next` and `notes`
as nullable strings, and `tests` as a nullable object with non-negative integer
`passed` and `failed` counts. Each checkpoint result uses strings for `id` and
`evidence` and a boolean for `met`. Omitted lists default to empty and omitted
nullable fields default to null. The parser checks field types and ignores
extra keys from the subagent. It caps evidence at 200 characters and notes at
500 characters, including the ellipsis when either is truncated.

The report's `source` is assigned by the supervisor. On success, failure or
entry to `pending_review`, reports use these sources in order.

1. `child` uses a valid report from the structured final result or parses the
   final text using the JSON parser for `output_schema`. Subagents can report
   `done`, `blocked`, `partial` or `failed`.
2. `clairic` extracts the report from the final message and checkpoints using
   `@cf/cloudflare/clairic` on Cloudflare Workers AI. Input text over 6000
   characters keeps its first 1500 and last 4500 characters, with an omission
   marker between.
3. `none` pairs with `status: unknown` when extraction is off, credentials are
   missing, or extraction returns an error, times out or falls below the
   confidence threshold. The supervisor keeps the raw result in `result_json`.

The review gate sets `gate` when checks keep failing. It records a blocked
report with the failed checks as blockers.

The `[report]` settings are `extract = "clairic" | "off"`,
`key_file = "~/.config/superorchestrator/cloudflare.env"`, `model`,
`timeout = "15s"` and `min_confidence = 0.6`. Each extraction logs
`report_extracted` with `source`, `model`, `input_tokens`, `cost_usd`, `ms`
and an optional `error`.

`get_run`, `wait_agent` and `spawn_agent(wait: true)` return the report by
default. For unknown status they also include the raw result capped at 600
characters, with `result_truncated: true` when the cap is applied. With
`verbose: true` the full result is available. The full run view carries both
checkpoints and the report, and `runs show` prints both full result and report.

## Consequences

- Orchestrators can check status and completion evidence directly, with shorter
  default replies. They can still retrieve the full result for review.
- An extraction outage leaves the run outcome and raw result available.
- SQLite adds two nullable text columns, so existing runs remain readable.
  Successful extraction adds a measured Cloudflare Workers AI request when the
  subagent's final result supplies no valid report.

## Evidence

Measured on 2026-12-01 against the 10 most recent runs in `~/.config/superorchestrator/state.db` in state `succeeded`, `failed`, or `pending_review` with `result_json` longer than 300 characters.

- Command: `https_proxy="" HTTPS_PROXY="" http_proxy="" HTTP_PROXY="" cargo run -p so-supervisor --example report_tokens` (proxy env cleared because `reqwest` is built without the `socks` feature)
- Tokenizer: `chars/4` (`tiktoken` unavailable locally)

- Before the input cap (24,000-character limit): Total `get_run` 11242 → 3510 (68.8% saved), `wait_agent` 9009 → 1276 (85.8% saved), `clairic_in` 282935, `cost_usd` $0.067904.

| run | status | source | get_run before | get_run after | wait_agent before | wait_agent after | clairic_in | cost_usd |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 01a23261 | done | clairic | 603 | 391 | 416 | 204 | 14974 | $0.003594 |
| 01a23260 | done | clairic | 917 | 387 | 686 | 156 | 30526 | $0.007326 |
| 01a23251 | done | clairic | 738 | 391 | 437 | 90 | 14608 | $0.003506 |
| 01a23251 | done | clairic | 1154 | 312 | 949 | 107 | 30598 | $0.007344 |
| 01a23250 | done | clairic | 1638 | 320 | 1428 | 110 | 45166 | $0.010840 |
| 01a23242 | done | clairic | 2053 | 339 | 1827 | 113 | 47843 | $0.011482 |
| 01a23242 | done | clairic | 1976 | 320 | 1744 | 88 | 48044 | $0.011531 |
| 01a23242 | done | clairic | 317 | 236 | 199 | 118 | 7966 | $0.001912 |
| 01a23230 | done | clairic | 1176 | 335 | 961 | 120 | 29029 | $0.006967 |
| 01a23230 | done | clairic | 960 | 308 | 758 | 106 | 22198 | $0.005328 |
| **Total** | | | **11532** | **3339 (71.0% saved)** | **9405** | **1212 (87.1% saved)** | **290952** | **$0.069828** |
| **Median** | | | **1057** | **328** | **854** | **112** | **29778** | **$0.007147** |
