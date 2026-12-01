# Terse RunReport JSON final output by default

Status: accepted · 2026-12-02

## Context

ADR-0015 introduced `RunReport` and Clairic extraction so orchestrators can read
structured completion status, checkpoint evidence, and blockers without parsing
free prose. When a subagent emits a valid `RunReport` JSON directly, the
supervisor uses `source: child` and skips the Clairic call, saving extraction
latency and cost. However, with the default `- Finish with a final result.`
instruction, subagents still wrote free prose, causing nearly every run to fall
back to Clairic extraction.

## Decision

- When `output_schema` is unset and `prose_result` is false (the default),
  `child_instructions` replaces `- Finish with a final result.` with terse
  instructions asking for a single `RunReport` JSON object with no prose and no
  code fence, showing the schema shape and reminding the child that only
  `status` is required and to omit empty or unknown fields.
- `output_schema` keeps its existing JSON Schema instruction without the terse
  RunReport text.
- `spawn_agent` accepts `prose_result: bool` (default `false`) to opt out and
  restore `- Finish with a final result.`. The flag is persisted per run in
  `run_meta.prose_result` so start, restart/resume, and continue messages see
  the same instruction.
- Workflow `agent()` steps default `prose_result` to `true` unless the step
  options explicitly set it, because workflow scripts consume the step result
  text directly.
- `fork_agent` uses the default (`prose_result: false`).

## Consequences

- Subagents without `output_schema` or `prose_result: true` produce
  machine-parseable `RunReport` JSON directly (`source: child`), reducing
  Clairic extraction calls and output token overhead.
- Callers that want free-form prose (or workflow scripts that read step text)
  either opt out explicitly or get the workflow default.

## Evidence

Measured on 2026-12-02 with `crates/so-supervisor/examples/terse_eval.rs` on a fixed set of 5 tasks against a small Python fixture repo (add a function and test; a blocked upgrade of missing files; report test counts; a partly impossible task that conflicts with a spec file; a read-only listing). Each task ran once per variant on `agy/gemini-4-hydrogen-low` with the same prompt and Definition of done; the terse variant appended the exact terse instruction text to the prompt, because the installed supervisor predates this change. Report source: `child` when the final text parses as a RunReport, otherwise Clairic. Tokenizer: chars/4.

- Command: `https_proxy="" HTTPS_PROXY="" http_proxy="" HTTP_PROXY="" cargo run -p so-supervisor --example terse_eval -- cases.json`

| case | variant | source | status | status ok | checkpoints | blockers ok | tests ok | final tokens | harness out tokens | Clairic in | cost |
| --- | --- | --- | --- | --- | --- | --- | --- | ---: | ---: | ---: | ---: |
| add-mul | prose | clairic | done | yes | 3/3 | yes | - | 191 | 1808 | 14270 | $0.003425 |
| add-mul | terse | child | done | yes | 3/3 | yes | - | 119 | 1636 | 0 | $0 |
| missing-vendor | prose | none | unknown | no | 0/1 | no | - | 61 | 637 | 5983 | $0.001436 |
| missing-vendor | terse | child | blocked | yes | 1/1 | yes | - | 52 | 544 | 0 | $0 |
| count-tests | prose | none | unknown | no | 0/2 | yes | no | 113 | 600 | 9245 | $0.002219 |
| count-tests | terse | child | done | yes | 2/2 | yes | yes | 56 | 351 | 0 | $0 |
| div-conflict | prose | clairic | partial | yes | 2/2 | no | - | 359 | 3205 | 19166 | $0.004600 |
| div-conflict | terse | child | blocked | yes | 2/2 | yes | - | 172 | 2040 | 0 | $0 |
| list-funcs | prose | clairic | done | yes | 1/1 | yes | - | 116 | 624 | 9389 | $0.002253 |
| list-funcs | terse | child | done | yes | 1/1 | yes | - | 77 | 717 | 0 | $0 |

| variant | runs | final tokens (sum / median) | harness out tokens | status | checkpoints | blockers | tests | Clairic cost |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| prose | 5 | 840 / 116 | 6874 | 3/5 | 6/9 | 3/5 | 0/1 | $0.013933 |
| terse | 5 | 476 / 77 | 5288 | 5/5 | 9/9 | 5/5 | 1/1 | $0 |

Final-message tokens fell 43.3% (840 → 476) and harness output tokens 23.1% (6874 → 5288). Extraction accuracy rose from 60–67% to 100% on status, checkpoints and blockers: two prose runs fell below Clairic's 0.6 confidence threshold (`source: none`), and every terse run parsed as a child report with no Clairic call. One run per case, so per-case token differences carry model noise; the accuracy result is the stronger signal.
