# Plan: CI failure summaries and the continue loop (#88)

Goal: when a run's `ci` (or `pr_threads`) check fails, send the same subagent a short, precise
failure summary as a continue message, a bounded number of times; after the last attempt the run
goes to `pending_review` marked `blocked` with the extracted reason.

Decision (Techlead, 2026-12-01): no new `RunState`. After the last attempt the run enters
`pending_review` as today; the gate result message and the `state_changed` event carry
`blocked: {reason}`. One small function maps this to `RunReport.status = "blocked"`,
`blockers = [reason]` once #87 lands: `RunReport::blocked(blockers, ReportSource::Gate)` stored via #87's report setter when the run moves to `pending_review`.

Out of scope: running CI locally; changing anyone's workflows; a new run state.

## T1 — rules extraction (pure, `so-supervisor`)

- New module `crates/so-supervisor/src/runs/ci_summary.rs`.
- Input: `gh run view --job <id> --log-failed` text (lines `job<TAB>step<TAB>timestamp text`),
  plus the check name/workflow. Output `FailureSummary {workflow, job, step, first_error,
  locations: Vec<String> (file:line), failing_tests: Vec<String>}` and `render()` → short text,
  capped (default 1 500 chars). ANSI codes and timestamps stripped.
- Rules for Rust (cargo build/clippy/test), Node (tsc, eslint, jest/vitest), Python (pytest,
  ruff/mypy), Go (go vet, go test). `is_confident()` = first_error found.
- Fail-open: `tail_summary(log, cap)` → last lines of the log (cleaned), capped.
- `threads_summary(json)` → unresolved threads short form: `path:line author: first line of body`
  (≤ 5 threads, each ≤ 160 chars).
- Fixtures: `crates/so-supervisor/tests/fixtures/ci/{rust,node,python,go}*.log` (realistic
  `--log-failed` output). Test prints a token table (bytes/4) raw vs summary; the numbers go to
  `docs/guide/ci-continue.md`.
- DoD: `cargo test -p so-supervisor ci_summary` passes; clippy clean.

## T2 — Clairic client + config (`so-core` config, `so-supervisor`)

- Config `[review]`: `check_attempts = 2`, `summary_cap = 1500`, `[review.clairic]`:
  `enabled = true`, `key_file = "~/.config/superorchestrator/cloudflare.env"`,
  `model = "clairic-flash"`, `timeout_ms = 8000`, `min_confidence = 0.7`, `max_log_bytes`.
- `crates/so-supervisor/src/runs/clairic.rs`: POST
  `https://api.cloudflare.com/client/v4/accounts/{id}/ai/run/@cf/cloudflare/{model}` with
  `{model, state, fields}` (shape in `tests/fixtures/clairic/request.json`; list fields need
  `"items": "text"`). Answers keep a value only when `valid && confidence >= min_confidence`.
  Any error, missing key, timeout → `None` (fail-open). Token never logged.
- DoD: unit tests with the recorded fixture via a local mock server; live test `#[ignore]`d unless
  creds present; `cargo test -p so-core -p so-supervisor clairic` passes.

## T3 — gate wiring + continue loop

- `check_ci`: wait while checks are pending (poll, bounded by `CHECK_TIMEOUT`); for failed checks
  fetch `gh pr checks --json name,state,bucket,link,workflow`, then each failed job's
  `--log-failed`; summary = rules → Clairic (when rules not confident) → capped tail.
- `check_threads`: failure detail = `threads_summary`.
- `review_gate`: continue while `failures < attempts` (spawn param `check_attempts`, else config,
  default 2). After the last attempt: `enter_review` with `blocked: {reason}` in the result
  message and `state_changed` event, via one `blocked_report(reason)` function.
- SPEC 7.5 and `docs/guide/ci-continue.md` updated.
- DoD: supervisor tests with a fake `gh` on PATH covering continue ×2 then blocked, and pass on
  the second attempt; `cargo test -p so-supervisor` passes.

## T4 — end-to-end

Sandbox repo with a failing CI job; spawn a `review: true, checks: ["ci"]` run; show the continue
message and the fix turning CI green. Evidence in the PR.
