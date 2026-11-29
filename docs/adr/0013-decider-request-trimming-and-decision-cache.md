# Trim the decider request and cache accepted answers

Status: accepted · 2026-11-30

## Context

Every routing step that needs complexity asks the decider (ADR 0006). The same task is asked more than once: the spawn retry that ignores caps, a failover (which routes up to twice), the reroute of a queued run and repeated `route` previews. Each call costs input tokens and about 0.8 s. The request also carried fields the decider did not need.

Measured on 2026-11-30 against `perplexity/pplx-decider-flash-v1.3:free`:

- The old request cost 681 input tokens for a short task. With a trimmed `state` it cost 588, and without `task_family` as well, 364.
- `state` is counted once, and each question adds its own instructions and criteria.
- Field order did not change the count.
- The usage had no `input_tokens_details.cached_tokens`, and the Decisions request has no `cache_control`, so provider prompt caching is not available. A local cache is the effective one.
- Identical requests gave identical scores, at about 0.8 s each.
- Live eval, `route eval --require-live` over the 15 bundled cases, same model, 2026-11-30, before and after the trimming:
  - Complexity in the expected range: 13/15 before, 12/15 after. The case that dropped is `compatibility-migration`, 67.4 to 62.7, just under the 63 boundary. An ablation shows each trim lowers that case by about 2 points: old request 67.4; without task_family 66.2; trimmed state 64.4; both 62.7.
  - Decider fallbacks: 1 before, 0 after. `coordinator-vietnamese` was rejected by the confidence gate before, which sent it to the heuristic (20, simple). After, it gets a live answer of 85.3.
  - Mean input tokens per call: 708 to 391 (-45%). Mean complexity shift: 1.8 points. p50 latency is unchanged (644 to 637 ms).
- Cutting the task text to 3000 characters or fewer shifted scores by up to 0.4, so the task cap is only a ceiling.

## Decision

1. **Trim the request.** `state` holds only `task_content` and `agent`. `questions.task_family` is sent only when a level configures `families`. Task text over 8000 characters keeps its first 6000 and last 2000 characters, with an omission marker between. (Landed first.)
2. **Cache accepted answers in memory.** One `DecisionCache` per supervisor, shared by `route` and the run manager: 1 hour TTL, 256 entries, expired entries dropped first and then the oldest. The key is a SHA-256 digest of the endpoint, the primary and fallback model, `router.policy.min_confidence` and the serialized request body, so a change to any of them never serves a stale answer.
3. **Cache only accepted answers.** Failures, rejected answers, unreachable errors, heuristic results and pinned results are never stored.
4. **Show it.** A hit has `source: jev`, `decider_cached: true` and zero `usage`, and the rationale says "cached".
5. **Sequential repeats only.** There is no single-flight: concurrent identical routes may both ask the decider.
6. **Not everywhere.** The CLI's local route and `route eval` pass no cache. Eval must measure the live decider.

## Evaluation

Accepted: the token cut is large and the score shift is small. Watch levels whose bounds sit within 2 points of common scores.

## Considered options

- **Send `state` as a string.** Saves 4 tokens. Rejected: not worth changing the shape.
- **A persistent sqlite cache.** Rejected as YAGNI: answers can go stale when the decider model is updated, and repeats happen within one supervisor's life.
- **Config keys for TTL and capacity.** Rejected: no need yet. The constants are in `so_router::cache`.
- **Rely on provider prompt caching.** Not available (see Context).

## Consequences

- Repeated routing of one task makes one request and costs nothing after the first.
- An answer can be up to an hour old. A config change that affects the request or the gate changes the key, so it is not reused.
- `RouteResult` gains `decider_cached`, which is omitted when false.
- An answer from the fallback model is cached for the TTL like any other.
- A cache hit hides a decider outage or a revoked key for up to an hour.
- A restarted supervisor starts with an empty cache.
