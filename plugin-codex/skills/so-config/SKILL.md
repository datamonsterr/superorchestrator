---
name: so-config
description: Configure SO workflows, accounts, agent profiles, routing and levels.
---

# Configure SO

Use the selected config directory (`--config-dir DIR`, otherwise `$SO_CONFIG_DIR` or `~/.config/so`). Run `so init` if new. Commands below use that same directory.

Orchestrator accounts: `orchestrator.reserved_accounts` keeps accounts for the orchestrator: automatic routing never selects them, and subagents must never pin them. Set it with `so config set orchestrator.reserved_accounts '["name"]'`; `setup --orchestrator claude|codex` reserves one.

Codex orchestrator: `so install` writes `startup_timeout_sec = 30` and `tool_timeout_sec = 1860` in the MCP entry at `~/.codex/config.toml` or `$CODEX_HOME/config.toml` (rerun `so install` if missing). Prefer `spawn_agent(wait: false)`, then `wait_agent` with `timeout_ms` at most `1800000`. Resume with `so join <run>` (or the `join_command` from `get_run`).

## Workflow

Save `workflows/review.js` under the config directory. This uses the API in [workflows guide](https://github.com/datamonsterr/superorchestrator/blob/main/docs/guide/workflows.md):

```js
const reviews = await parallel([
  (agent) => agent("Review parser correctness"),
  (agent) => agent("Review lexer correctness"),
]);
return await pipeline([
  () => agent("Summarize these reviews: " + JSON.stringify(reviews)),
  (summary) => { log(JSON.stringify(summary)); return summary; },
]);
```

Run `so workflow run review --args '{}'`; `--fresh` bypasses cached steps.
`parallel` supplies an agent that defaults to worktree isolation. Sequential `pipeline([fn, ...])` passes each result to the next stage. Handle `null` for failed parallel items. Keep scripts deterministic; pass variable inputs through `args`. Step `cwd` must resolve inside the workflow base. Workflow steps cannot use `review: true`.

## Account

`so account add codex --name codex-review --login` creates an account and signs in. For an existing credential home, use `so account import codex-review --harness codex --home /path/to/credentials`. Inspect with `so status`.

## Agent profile

`so agent create reviewer --description "Review correctness"`, then edit `agents/reviewer/AGENT.md` in the config directory (or use `so agent edit reviewer`):

```yaml
---
name: reviewer
description: Review correctness
harness: auto
isolation: worktree
review: true
maxTurns: 40
---
Review the requested diff and report concrete bugs with file references.
```

Per [agents guide](https://github.com/datamonsterr/superorchestrator/blob/main/docs/guide/agents.md), other fields: `accounts`, `model`, `effort`, `tools`, `disallowedTools`, `skills`, `mcpServers`, `hooks`, `memory` (`user`, `project`, `local`). `description` is required. Model refs in `model` set harness and effort too; explicit fields must agree. Call arguments override the agent profile, then config defaults, then routing.
Project `.so/agents/` shadows user profiles, then `.claude/agents/` imports. Project profiles reject `hooks`, command-capable inline `mcpServers`, `isolation: none`, and `extra_args`; review definitions before moving them into user config. `so agent show reviewer` reports harness gaps.

## Routing and levels

Inspect `so levels list` and `so config get router.levels`. List model refs in preference order; each level needs models or a tier (`fast`, `mid`, `high`). Complexity ranges are 0–100 and cannot overlap.

Task families (`code_implementation`, `code_review`, `debugging`, `documentation`, `research`, `planning`, `ui_design`, `other`): configure ordered preferred model refs per family under `[router.levels.families]` to specialize choices before falling back to level models.

Capability suggestions: `codex/gpt-6.1-sol/high` (code implementation, debugging), `agy/claude-sonnet-4-6/thinking` (code review, research, planning), `agy/gemini-3.8-flash-high/high` (documentation, ui_design, other).

| Change | Command |
|---|---|
| Prefer a model | `so levels model add complex codex/gpt-6.1-sol/high --position 1` (use `levels model move` if already listed) |
| Remove a model | `so levels model remove complex codex/gpt-6.1-sol/high` |
| Adjust a range | `so levels edit complex --min 63 --max 87` |
| Set family preference | `so config set router.levels '[{name="high", min=63, max=100, models=["codex/gpt-6.1-sol/high", "agy/claude-sonnet-4-6/thinking"], families={code_review=["agy/claude-sonnet-4-6/thinking"]}}]'` |
| Replace levels | `so config set router.levels '[{name="all", min=0, max=100, models=["codex/gpt-6.1-sol/high"]}]'` |
| Edit routing | `so config edit` (the `[router]` settings in `config.toml`) |
| Verify selection | `so route "Review parser correctness" --agent reviewer --explain` |

Level edits take effect after the supervisor restarts; do not restart it while runs are open. Preserve unrelated config and check ranges/models before applying changes.
