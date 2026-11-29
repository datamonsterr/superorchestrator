---
name: so-orca
description: Use an Orca chat or terminal as a coordinator for native superorchestrator delegation. Use when the user asks to delegate from Orca, inspect a delegated Run, or coordinate work across local signed-in accounts.
---

# Superorchestrator from Orca

Use the superorchestrator MCP tools in the current Orca coordinator when the task calls for delegation. Follow the user's preferences about whether to delegate. A new coordinator is only needed when the user asks for one or the current session lacks the required MCP configuration.

Orca owns the coordinator chat or terminal. Superorchestrator owns the delegated Runs, account selection and concurrency, result collection, cancellation, and reviews. Find child Runs through superorchestrator's MCP tools, CLI, or UI. `superorchestrator join <full-run-id>` prints the account-aware join command. Use Orca's agent ID to find the coordinator conversation.

1. Use `spawn_agent` with `wait: false` and retain each returned Run ID. Use automatic routing unless the user requests a model, harness, or account. Honor explicit choices. For this host's defaults, use GPT-6.2 when selecting Codex, such as `codex/gpt-6.2-sol/medium`, and Gemini 4 Hydrogen Low or Medium when selecting Antigravity, such as `agy/gemini-4-hydrogen-low/low` or `agy/gemini-4-hydrogen-medium/medium`. The host can expose accounts such as `agy-1` through `agy-4`. Let superorchestrator select an eligible signed-in profile unless the user pins one.
2. Use `wait_agent` with the retained IDs and `include_progress: false`. Handle questions and review gates, and use `get_run` for final results or diffs. Use `accept_run` or `reject_run` when reviewing and `cancel_agent` for an exact child Run and its subtree. Cancelling the wait leaves the Run active.
3. From a regular local shell, use `so-orca list`, `so-orca show --run <full-run-id>`, `so-orca read --run <full-run-id>`, and `so-orca stop --run <full-run-id>`. Each Run ID comes from superorchestrator. Use `so-orca doctor --profile-config <path>` to check the actual coordinator's MCP profile.

## First run checklist

1. **Trust**: Codex `[projects."<path>"] trust_level = "trusted"` (`$CODEX_HOME/config.toml`); Claude `hasTrustDialogAccepted: true` (`$CLAUDE_CONFIG_DIR/.claude.json` or `~/.claude.json`). Untrusted skips hooks/`.mcp.json` or stalls on dialog.
2. **Hooks**: `.codex/hooks.json` entries need `trusted_hash` in `[hooks.state."<hooks.json>:<event>:i:j"]`.
3. **MCP**: `superorchestrator mcp` in `[mcp_servers.superorchestrator]` (Codex) or `mcpServers` (`~/.claude.json` / `.mcp.json`).
4. **Doctor**: `so-orca doctor --worktree <path>` (`--agent claude` for Claude).

To open a coordinator, write the task to a file and run `so-orca launch --id <stable-id> --worktree <exact-local-selector> --spec-file <path>` (defaults to Codex GPT-6.2; pass `--agent claude` for Claude). Use the same ID and arguments for an identical retry. `so-orca show --launch <stable-id>` reads the saved launch receipt and verifies the snapshot. If the launch outcome is unknown, inspect the exact workspace and use Orca agent show/read to reconcile it. When the receipt includes an operation ID, `so-orca launch --id <stable-id> --retry-launch <operation-id>` explicitly replays that exact saved request against the original running Orca runtime. If Orca has restarted or cannot prove delivery, keep the same ID and inspect again. For a lost MCP `spawn_agent` reply, inspect recent superorchestrator Runs before considering another spawn.

Run the helper on the machine hosting Orca and superorchestrator. For a coordinator profile with isolated `HOME` or `XDG_RUNTIME_DIR`, the profile's MCP entry must call the installed `superorchestrator` with `mcp --config-dir <shared-superorchestrator-config-directory>` and set `XDG_RUNTIME_DIR` to the shared supervisor runtime directory. Keep the provider's credential home separate.
