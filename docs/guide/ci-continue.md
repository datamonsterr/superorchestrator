# CI continue summaries

Rules-based extraction condenses failed GitHub Actions job logs into a short, bounded failure summary before sending a continue message to the subagent.

## How it works

1. **Wait for CI**: When a `review: true` run with `ci` finishes a turn, the review gate queries `gh pr checks <n> --json name,state,bucket,link,workflow`. While any check is `pending` or the list is empty, it polls every 30 s up to `review.ci_wait_secs` (default `1800`), stopping immediately if the run is cancelled.
2. **Extract failure summary**: For up to 3 failed checks (`fail`/`cancel`), the gate extracts the Actions job id from `link` and fetches `gh run view --job <job> --log-failed`:
   - First, `ci_summary::extract` applies rules for Rust, Node, Python, and Go logs.
   - If the rules are not confident (`first_error` missing), the gate strips timestamps and ANSI codes (`clean_log`) and calls the fail-open Clairic client (`[review.clairic]`), merging any confident fields back into the summary.
   - If no structured error is found, it falls back to `ci_summary::tail_summary`. Non-Actions checks fall back to `name (state) link`. The combined detail is capped at `review.summary_cap` (default `1500` chars).
   - For `pr_threads`, `THREADS_QUERY_DETAILED` and `threads_summary` format up to 5 unresolved threads as `path:line @author: first line`.
3. **Continue loop or blocked**: While `failures < attempts` (per-spawn `check_attempts`, else `review.check_attempts`, default `2`), the gate sends the same run a continue message with the `- {check}: {detail}` lines. Once `attempts` retries are exhausted (or `attempts = 0`), the run enters `pending_review` with `blocked: {"status": "blocked", "blockers": [reason]}` in the `state_changed` event and a `Blocked after {attempts} attempt(s): {reason}` line in the parent's `result` message.

## Token size

Estimated at `ceil(chars / 4)` tokens, comparing raw `--log-failed` output against `FailureSummary::render(1500)`:

| Fixture | Raw chars | Raw tokens | Summary chars | Summary tokens | Reduction |
| --- | ---: | ---: | ---: | ---: | ---: |
| node-web-size-real.log | 87408 | 21852 | 103 | 26 | 99.9% |
| rust-compile.log | 2282 | 571 | 180 | 45 | 92.1% |
| rust-test.log | 2848 | 712 | 293 | 74 | 89.6% |
| node-tsc.log | 1050 | 263 | 268 | 67 | 74.5% |
| node-vitest.log | 1247 | 312 | 193 | 49 | 84.3% |
| python-pytest.log | 1601 | 401 | 169 | 43 | 89.3% |
| go-test.log | 801 | 201 | 138 | 35 | 82.6% |
