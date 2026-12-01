# Spawned agents get tokimi and OtherSkill in their account home

Status: accepted · 2026-12-02

## Context

Every child run pays for its harness's fixed prompt and for the tool output it reads back on every later request. tokimi (output compression hooks, the Clairic/Clef model layer, an MCP proxy) and OtherSkill (selects skills per prompt) cut both, but their installers target the owner's own config dirs. Superorchestrator launches each account with its own home (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `XDG_CONFIG_HOME=<home>/config`, `--gemini_dir=<home>/.gemini`), and the installers do not follow all of those: tokimi writes Codex rules to `~/.codex` unless it is migrating, installs Antigravity hooks only per project, and OtherSkill writes to `<home>/.codex` and `<home>/.config/opencode` under the `--home` it is given.

## Decision

Superorchestrator writes the entries itself, into the account home, and never into the owner's default config dirs or the run worktree.

- `[context_tools]` in `config.toml`: `mode` (`auto`, `require`, `off`; default `auto`), `tokimi_dir` (a tokimi checkout), `otherskill` (launcher, default on `PATH`).
- Hook entries (Claude `settings.json`, Codex `hooks.json`, agy `<home>/.gemini/config/hooks.json`) are merged by small JSON writers. An entry is identified by a marker in its command; a write keeps exactly one and leaves unrelated hooks alone, so repeating it changes nothing.
- Hook commands are absolute: `node` and `<tokimi_dir>/hooks/<script>.js`, and the OtherSkill launcher with `--home <owner home>`, so every account shares the owner's skill bank and OtherSkill config and the tokimi model credentials.
- Generated artifacts that are not hooks (tokimi's fenced `AGENTS.md` rules for Codex and opencode, tokimi's opencode plugin, OtherSkill's opencode plugin) come from the real installers run into a temporary stage dir, then are copied into the account home. tokimi's `mcp wrap` runs with `TOKIMI_HOME`/`CODEX_HOME` set to the account home, which it does follow.
- Before each launch the supervisor checks the account and prepares it only when the check fails. In `require` mode a launch that cannot be prepared fails with a message pointing at `superorchestrator doctor`; in `auto` it continues with a run warning, and a tool that is simply not installed is skipped quietly. `doctor` shows one `context tools <account>` line, and `superorchestrator account tools <name> [--apply]` checks or prepares one account.
- agy runs copy `<home>/.gemini/config/` into the per-run gemini dir (ADR-0005), so the hooks and wrapped MCP servers carry over without driver changes.

## Consequences

- Formats follow the installers as of tokimi `112a0ac` and OtherSkill `release.qzvqTTaP`. A format change in either tool needs a matching change in `so-accounts/src/tooling.rs`.
- agy gets tokimi's `run_command` wrapper and MCP proxy but not its project rule file, which has no global location for agy.
- The superorchestrator MCP server that drivers add per run is not wrapped; its replies are already compact.
- New MCP servers added to an account later are wrapped on the next prepare, which happens when the check fails or on `account tools --apply`.
