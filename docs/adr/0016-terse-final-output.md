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

Pending: measured in the epic's eval run.
