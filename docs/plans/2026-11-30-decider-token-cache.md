# Decider token trimming and decision cache

Cut the input tokens of each routing decider call and stop asking the decider again for a task it has already scored.

## Evidence (2026-11-30, `perplexity/pplx-decider-flash-v1.3:free`)

Measured with direct `POST /api/alpha/decisions` calls. Identical requests returned identical scores (deterministic), with a flat latency of about 0.8 s.

| Request | Input tokens, short task |
|---|---|
| Current: `state` = `task_content`, `system_instruction` (always empty), `routing_instruction` (duplicate of `questions.complexity.instructions`), `agent`, plus `task_family` | 681 |
| `state` = `task_content`, `agent` only | 588 |
| Also without the `task_family` question | 364 |
| `state` as one string instead of an object | 4 fewer: not worth the change |

- `state` is counted once. Each question adds its own instructions and criteria (`task_family` adds about 224 to 317 tokens).
- Field order does not change the count. The usage carries no `input_tokens_details.cached_tokens`, and the Decisions request has no `cache_control` field. Provider-side prompt caching is therefore not available to us, so a local decision cache is the effective cache.
- Cutting a long task to 3000 characters or fewer moved scores by up to 0.4 (close to a level width). A cap is only a safety ceiling: 8000 characters is above every observed spawn prompt (max 4653).
- Baseline `superorchestrator route eval --require-live`: 14/15 live, complexity_accuracy 0.867, p50 644 ms.

## Tasks

| Task | Goal | Acceptance | Out of scope |
|---|---|---|---|
| 1. Trim the decider request | `state` sends only `task_content` and `agent`. The `task_family` question is sent only when some level configures `families`. The task text sent to the decider is capped at 8000 characters (head and tail kept, with a marker). | `cargo test -p so-core -p so-router --locked`, `cargo clippy -p so-router --all-targets --locked -- -D warnings` | Changing anchors, instructions or the heuristic. New config keys. String `state`. |
| 2. Decision cache | The supervisor keeps an in-memory cache of accepted decider answers, keyed by the full request, with a 1 h TTL and 256 entries. A hit makes no HTTP call, costs nothing and is flagged on the route result. Spawn retries, failovers and queued reroutes reuse it. | `cargo test -p so-router -p so-supervisor -p so-web --locked`, clippy for those crates, generated TS up to date | A persistent (sqlite) cache. Caching failures or heuristic results. Cache config keys. UI changes beyond the generated type. |
| 3. Verify | Live eval after: complexity accuracy no lower than the baseline and the token savings confirmed. `cargo test --workspace`, PR checks green, then merge. | `superorchestrator route eval --require-live` with the branch build | |
