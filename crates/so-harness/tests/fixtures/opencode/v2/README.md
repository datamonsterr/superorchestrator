# opencode v2 Fixtures (opencode v2.4.2)

All fixtures in this directory are live recordings from `opencode serve` (v2.4.2), with workspace paths scrubbed to `/work/spike`:

- `info.response.json` — `GET /api/info`
- `session-create.response.json` — `POST /api/session`
- `fork.response.json` — `POST /api/session/{id}/fork`
- `prompt.response.json` — `POST /api/session/{id}/prompt`
- `active.response.json` — `GET /api/session/active`
- `interrupt.response.json` — `POST /api/session/{id}/interrupt`
- `live-task.sse` — `GET /api/event` stream for a complete turn with a `write` tool call, assistant text `"done"`, per-step usage, `session.execution.succeeded`, and global non-session events (`mcp.*`, `*.updated`)
- `live-interrupt.sse` — `GET /api/event` stream for a turn interrupted via `POST /api/session/{id}/interrupt` (`session.step.failed` + `session.execution.interrupted`)
- `error-429.sse` — `GET /api/event` stream for a `provider.free-limit` (`429 FreeUsageLimitError`) failure
