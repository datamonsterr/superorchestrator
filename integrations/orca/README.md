# Superorchestrator from Orca

Use Orca for the coordinator chat or terminal and superorchestrator's built-in MCP server for delegated Runs. This works on an existing headless Orca host. Superorchestrator routes across its signed-in accounts, enforces their concurrency limits, owns cancellation and reviews, and records results in its normal Runs UI. The delegated sessions are accessible through superorchestrator's `join` command. Orca's agent list and transcript cover the coordinator, and Orca's worker list and worker-stop apply to Orca-owned Dispatches.

| Approach | Fits this setup |
| --- | --- |
| Orca lifecycle plugin | The running headless Orca 1.4.282 host reports that its plugin service is unavailable. |
| Account launchers in Orca terminals | Orca can supervise an attached terminal, but it records external custody and its guarded worker-stop cannot close that process. This would also require a second scheduler for account caps. |
| Native superorchestrator MCP in an Orca coordinator | Uses the existing structured drivers and account profiles. The optional `so-orca` command opens a coordinator and wraps native Run inspection and cancellation. |

## Install the optional helper

Run on the same machine as Orca and the superorchestrator supervisor. The command uses Python 3.11 or later on a POSIX host. The `orca` and `superorchestrator` executables should be on `PATH`.

```sh
python3 integrations/orca/install.py
so-orca --help
```

The installer adds `~/.local/bin/so-orca` and `~/.agents/skills/so-orca/SKILL.md`. It accepts `--bin-dir` and `--skills-dir` for other user-level locations. It leaves existing files in place and refuses conflicting files or a symlink at the `so-orca` skill directory. Install this only on a host where you want the helper and skill. The installer has no provider configuration, credential, service, or Quick Command setup steps.

## Check the coordinator profile

## First run checklist

1. **Workspace trust**: Codex `[projects."<path>"] trust_level = "trusted"` in `~/.codex/config.toml` (`$CODEX_HOME`); Claude `hasTrustDialogAccepted: true` in `~/.claude.json` (`$CLAUDE_CONFIG_DIR`). Untrusted workspaces skip project hooks/`.mcp.json` or stall on dialogs.
2. **Codex hooks trust**: Trust `.codex/hooks.json` entries via `[hooks.state."<hooks.json>:<event>:i:j"]` `trusted_hash` in `config.toml`; untrusted/modified hooks will not run or will prompt.
3. **MCP registration**: Register `superorchestrator mcp` in Codex `[mcp_servers.superorchestrator]` or Claude `mcpServers` (`~/.claude.json` or `<worktree>/.mcp.json`).
4. **Doctor**: Run `so-orca doctor --worktree path:/path/to/repo` (add `--agent claude` for Claude, or `--profile-config <path>`).

The **coordinator's** Codex, Claude, or Antigravity configuration must register the existing `superorchestrator mcp` command. Check the actual profile used by Orca, which might differ from the surrounding shell. For Codex, use the profile's `config.toml`. For Claude or Antigravity, use its JSON file with the `mcpServers` entry.

```sh
so-orca doctor --worktree path:/path/to/repo --profile-config /path/to/coordinator/config.toml
```

`doctor` checks the local Orca runtime, superorchestrator supervisor, enabled signed-in Codex and Antigravity accounts, active configured route choices, and the profile's MCP entry. It checks for an active Codex GPT-6.2 route and reports active GPT-6.1 routes under any harness. It expects the profile to invoke the same superorchestrator executable as the helper, with `mcp` as the first argument. A completed inference via the coordinator's MCP tools verifies the end-to-end path.

The helper uses the native superorchestrator CLI for diagnostics and Run inspection. Those commands can refresh usage and SQLite caches, update stale session status, or start the existing per-user supervisor on demand. They do not change provider settings, credentials, or service configuration.

For a profile that isolates `HOME` or `XDG_RUNTIME_DIR`, such as one of the existing `agy-1` through `agy-4` launchers on this host, give the coordinator's MCP entry the **shared superorchestrator config and socket location** explicitly. For example, an Antigravity profile's `mcp_config.json` can contain this server entry. Substitute the supervisor user's actual paths and keep the other entries in the file.

```json
{
  "mcpServers": {
    "superorchestrator": {
      "command": "/home/you/.local/bin/superorchestrator",
      "args": ["mcp", "--config-dir", "/home/you/.config/superorchestrator"],
      "env": {"XDG_RUNTIME_DIR": "/run/user/1000"}
    }
  }
}
```

Share the superorchestrator endpoint and configuration path. Each provider profile keeps its existing credential home. Superorchestrator supplies the MCP connection for the native Runs it starts.

## Launch and inspect

Open a new coordinator only when needed. An existing Orca chat or terminal with the MCP server can delegate directly. To open a coordinator in an existing workspace, copy the local `address.worktree` selector from `orca worktree ps --environment local --json` or use an exact absolute `path:` selector that Orca can verify.

```sh
so-orca launch --id ticket-42 --worktree 'path:/home/you/code/project' --spec-file task.md
so-orca show --launch ticket-42
so-orca list
so-orca show --run "$RUN_ID"
so-orca read --run "$RUN_ID"
so-orca stop --run "$RUN_ID"
```

The launch defaults to Codex GPT-6.2 Sol at medium effort in a chat. Set `--agent`, `--model`, `--effort`, or `--surface` to request a different coordinator. The receipt reports the actual Orca surface and prompt delivery, plus the requested model in the saved request. The task file is read as UTF-8, snapshotted privately, and sent as a single prompt argument through Orca's `agent launch`. Keep task specs within 80 KiB and keep secrets out of prompts, since a local process listing can expose command arguments.

The coordinator should use automatic routing by default and report the native Run IDs. For explicit delegate model choices, use GPT-6.2 for Codex and Gemini 4 Hydrogen Low or Medium for Antigravity, unless the task asks for a different choice. Superorchestrator selects an eligible account from its own profiles. `so-orca read` returns the stored result and recent events. `stop` requests cancellation of exactly the supplied full Run ID and its subtree. It exits successfully on a native `cancelled` receipt. If the Run has already completed in another state, the command prints that state and exits nonzero.

## Recover a launch

The stable launch ID belongs to the coordinator. The superorchestrator Run IDs come from later native MCP calls. Use the same launch ID, selector, options, spec path, and spec contents for repeated requests. A concurrent attempt with the same ID is refused while the first is in progress. The saved receipt lives under `${XDG_STATE_HOME:-$HOME/.local/state}/so-orca/<id>/` alongside the spec snapshot. Receipt reads and retries require an intact snapshot. Launch failures and uncertain deliveries exit nonzero.

1. Read `so-orca show --launch <stable-id>`. Use the recorded Orca handle when present. Otherwise, check `orca agent list --environment local --json` and inspect the exact workspace. Compare the coordinator prompt's launch ID before acting. `orca agent show` and `orca agent read` take the exact Orca session ID.
2. If the receipt includes an `operation_id`, explicitly replay the saved request with `so-orca launch --id <stable-id> --retry-launch <operation-id>`. The helper verifies the current runtime against the original runtime ID and reuses the saved workspace, prompt, and original working directory. After an Orca restart, or if the runtime or operation ID cannot be verified, reconcile the launch in Orca before calling launch again.
3. If the coordinator loses a response from `spawn_agent`, look for the existing Run in superorchestrator before sending a new call. The helper's stable launch ID guards opening the coordinator. The native MCP server issues a separate Run ID for each delegated call.

The integration targets the local Orca host. It leaves native superorchestrator drivers, account selection, caps, and the Run database under superorchestrator's ownership.
