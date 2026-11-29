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
- Cutting the task text to 3000 characters or fewer shifted scores by up to 0.4, so the task cap is only a ceiling.

## Decision

1. **Trim the request.** `state` holds only `task_content` and `agent`. `questions.task_family` is sent only when a level configures `families`. Task text over 8000 characters keeps its first 6000 and last 2000 characters, with an omission marker between. (Landed first.)
2. **Cache accepted answers in memory.** One `DecisionCache` per supervisor, shared by `route` and the run manager: 1 hour TTL, 256 entries, expired entries dropped first and then the oldest. The key is a SHA-256 digest of the endpoint, the primary and fallback model, `router.policy.min_confidence` and the serialized request body, so a change to any of them never serves a stale answer.
3. **Cache only accepted answers.** Failures, rejected answers, unreachable errors, heuristic results and pinned results are never stored.
4. **Show it.** A hit has `source: jev`, `decider_cached: true` and zero `usage`, and the rationale says "cached".
5. **Not everywhere.** The CLI's local route and `route eval` pass no cache. Eval must measure the live decider.

## Considered options

- **Send `state` as a string.** Saves 4 tokens. Rejected: not worth changing the shape.
- **A persistent sqlite cache.** Rejected as YAGNI: answers can go stale when the decider model is updated, and repeats happen within one supervisor's life.
- **Config keys for TTL and capacity.** Rejected: no need yet. The constants are in `so_router::cache`.
- **Rely on provider prompt caching.** Not available (see Context).

## Consequences

- Repeated routing of one task makes one request and costs nothing after the first.
- An answer can be up to an hour old. A config change that affects the request or the gate changes the key, so it is not reused.
- `RouteResult` gains `decider_cached`, which is omitted when false.
- A restarted supervisor starts with an empty cache.
