# Context tools for spawned agents

Superorchestrator can give every account it launches [tokimi](https://github.com/datamonsterr/tokimi) (tool-output compression, MCP proxy) and OtherSkill (per-prompt skill selection). Both go into the account's own home, never into your own `~/.claude`, `~/.codex`, `~/.local/share/opencode` or `~/.gemini`. Design: [ADR-0014](../adr/0014-spawned-agents-get-context-tools.md).

## Setup

Install tokimi from a checkout and OtherSkill as their READMEs describe, then point superorchestrator at them:

```toml
[context_tools]
mode = "auto"                 # auto | require | off
tokimi_dir = "~/dev/tokimi"   # tokimi checkout with bin/install.js and hooks/
otherskill = "otherskill"     # launcher name on PATH, or an absolute path
```

- `auto`: prepare each account before launch when the tools are found; a missing tool is skipped, a failed prepare logs a run warning.
- `require`: a run fails when its account cannot be prepared, with a message that points at `superorchestrator doctor`.
- `off`: account configs are left alone.

## Check and prepare

```sh
superorchestrator doctor                       # one "context tools <account>" line per account
superorchestrator account tools agy-1          # check one account
superorchestrator account tools agy-1 --apply  # write the entries now
```

Preparing is idempotent: running it again changes no file, and duplicate hook entries collapse to one.

## What is written

| harness | tokimi | OtherSkill |
|---|---|---|
| claude | `settings.json` hooks: SessionStart, UserPromptSubmit, PreToolUse (Bash), PostToolUse compressor | `settings.json` UserPromptSubmit hook |
| codex | fenced block in `AGENTS.md`; stdio MCP servers in `config.toml` wrapped by the tokimi proxy | `hooks.json` UserPromptSubmit hook |
| opencode | `config/opencode/AGENTS.md` block and `plugins/tokimi/` | `config/opencode/plugins/otherskill.ts` |
| agy | `.gemini/config/hooks.json` `run_command` wrapper; `.gemini/config/mcp_config.json` servers wrapped | `.gemini/config/hooks.json` PreInvocation hook |

Measured effect: [epic #89 evidence](../plans/e89-evidence/README.md).
