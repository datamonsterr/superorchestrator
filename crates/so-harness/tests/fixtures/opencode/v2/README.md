# opencode v2 Fixtures (opencode v2.4.2)

## Live recordings from `opencode serve` (v2.4.2)
- `info.response.json` — `GET /api/info`
- `session-create.response.json` — `POST /api/session`
- `fork.response.json` — `POST /api/session/{id}/fork`
- `prompt.response.json` — `POST /api/session/{id}/prompt`
- `active.response.json` — `GET /api/session/active`
- `interrupt.response.json` — `POST /api/session/{id}/interrupt`
- `error-429.sse` — `GET /api/event` stream for a `provider.free-limit` (`429 FreeUsageLimitError`) failure (trimmed of startup refresh noise; `/tmp/oc-test/work` scrubbed to `/work/spike`).

## Constructed fixtures (not live recordings)
All free opencode models on this host returned `429 FreeUsageLimitError` during capture, so the happy-path and interrupt SSE streams below were constructed directly from `../openapi-v2-subset.json` (`V2Event` schemas):
- `constructed-task.sse` — full turn with tool call, assistant text, step usage, `session.execution.succeeded`, and `session.idle`.
- `constructed-interrupt.sse` — turn interrupted via `session.execution.interrupted` and `session.idle`.
