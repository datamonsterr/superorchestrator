# Epic #89: spawned agents run with tokimi and OtherSkill

Goal: every account superorchestrator launches gets tokimi (output compression hooks, Clairic/Clef model layer, MCP proxy) and OtherSkill skill selection in its own account home, so each child starts with a smaller prompt and smaller tool output. Out of scope: changing tokimi or OtherSkill.

## Design

Superorchestrator owns small, idempotent **config writers** that put tokimi and OtherSkill entries into the account's own config files. They never touch the owner's default configs, never the run worktree.

- Config: `[context_tools]` in `config.toml`
  - `mode = "auto" | "require" | "off"` (default `"auto"`). `auto`: apply when the tools are found, otherwise launch unchanged and doctor warns. `require`: a launch whose account cannot be prepared fails with a message that names `superorchestrator doctor`. `off`: do nothing.
  - `tokimi_dir`: path to a tokimi checkout (has `bin/install.js` and `hooks/`). Unset means tokimi is not found.
  - `otherskill`: OtherSkill launcher, default `"otherskill"` resolved on `PATH`.
- Owner-default homes (claude `~/.claude`, codex `~/.codex`, opencode `~/.local/share/opencode`, agy `~/.gemini`) are never written; they report `unmanaged`.
- Hook commands use absolute paths: `node` from PATH resolved to an absolute path, `<tokimi_dir>/hooks/<script>.js`, and the OtherSkill launcher with `--home <host home>` so every account shares the owner's skill bank and OtherSkill config.
- Dedupe rule: an entry is identified by a marker substring in its `command` (`tokimi-run`, `tokimi-compress-output`, `tokimi-activate`, `tokimi-mode-tracker`, `otherskill' 'find'` / `otherskill find`). Writing removes every other entry with the same marker and keeps exactly one. Running twice leaves the file byte-identical.

Per harness (paths relative to the account home `H`; formats captured from the real installers):

| harness | tokimi | OtherSkill |
|---|---|---|
| claude (`CLAUDE_CONFIG_DIR=H`) | `H/settings.json` hooks: SessionStart `tokimi-activate.js` (timeout 5), UserPromptSubmit `tokimi-mode-tracker.js` (5), PreToolUse matcher `Bash` `tokimi-run.js` (5), PostToolUse matcher `Bash\|Agent\|WebFetch\|WebSearch\|Grep\|Glob\|mcp__.*` `tokimi-compress-output.js` (30) | `H/settings.json` UserPromptSubmit command hook, timeout 66 |
| codex (`CODEX_HOME=H`) | `node <tokimi>/bin/install.js --only codex` with `CODEX_HOME=H` (writes the fenced `<!-- tokimi-begin -->` block in `H/AGENTS.md`); `node <tokimi>/bin/install.js mcp wrap --only codex` with `CODEX_HOME=H` | `H/hooks.json` UserPromptSubmit command hook, timeout 66, `additionalContextLimit: 100000` |
| opencode (`XDG_CONFIG_HOME=H/config`) | `node <tokimi>/bin/install.js --only opencode` with `XDG_CONFIG_HOME=H/config` (writes `opencode/AGENTS.md` and `opencode/plugins/tokimi/`) | `H/config/opencode/plugins/otherskill.ts`, produced by `otherskill setup --agent opencode --home <stage> --scope global --non-interactive --no-companion` into a temp stage dir and copied with the stage path replaced by the host home |
| agy (`--gemini_dir=H/.gemini`) | `H/.gemini/config/hooks.json` key `"tokimi"`: PreToolUse matcher `run_command` → `node <tokimi>/hooks/tokimi-run.js` (timeout 10); `node <tokimi>/bin/install.js mcp wrap --only antigravity` with `TOKIMI_HOME=H` (wraps `H/.gemini/config/mcp_config.json`) | `H/.gemini/config/hooks.json` key `"otherskill"`: PreInvocation command hook, timeout 66 |

Shapes:

```json
// claude settings.json / codex hooks.json
{"hooks": {"UserPromptSubmit": [{"hooks": [{"type": "command", "command": "'<launcher>' 'find' '--agent' 'codex' '--home' '<host home>'", "timeout": 66}]}]}}
// agy H/.gemini/config/hooks.json
{"otherskill": {"PreInvocation": [{"type": "command", "command": "'<launcher>' 'find' '--agent' 'antigravity' '--home' '<host home>'", "timeout": 66}]},
 "tokimi": {"PreToolUse": [{"matcher": "run_command", "hooks": [{"type": "command", "command": "'<node>' '<tokimi>/hooks/tokimi-run.js'", "timeout": 10}]}]}}
```

agy runs copy `H/.gemini/config/` into the per-run gemini dir (ADR-0005), so hooks and wrapped MCP servers carry over.

## Tasks

### Task 1: config section and JSON hook writers (so-core, so-accounts)

- `so-core` config: `ContextTools { mode, tokimi_dir: Option<String>, otherskill: String }` with defaults above, serde like the other sections, `#[serde(default)]`.
- New `crates/so-accounts/src/tooling.rs`, exported from `lib.rs`:
  - `ensure_command_hook(file, event, matcher: Option<&str>, command, marker, timeout, extra: &[(&str, Value)]) -> Result<bool>` for the claude/codex shape; `ensure_agy_hook(file, owner, event, matcher: Option<&str>, command, marker, timeout) -> Result<bool>` for the agy shape. Return whether the file changed. Create the file and parents when missing; keep unrelated keys and entries; write atomically (existing `so_core::fsutil` helper if one fits).
  - `count_marker(file, marker) -> usize` used by checks.
- TDD: tests in `tooling.rs` with `tempfile`: create from nothing, merge into a file with unrelated hooks, idempotent (second call returns false, file byte-identical), duplicate collapse (two entries with the marker become one), malformed JSON returns an error and leaves the file unchanged.
- Acceptance: `cargo test -p so-accounts tooling`, `cargo test -p so-core`, `cargo clippy -p so-accounts -p so-core --all-targets -- -D warnings`.
- Out of scope: invoking tokimi/OtherSkill, launch wiring, doctor.

### Task 2: per-harness apply and check (so-accounts)

- `prepare_account(account, host, cfg) -> Result<Prepared>` and `check_account(account, host, cfg) -> ToolStatus` in `tooling.rs`, following the table. Status per tool: `Ok`, `Unmanaged` (owner default home), `NotFound(what)`, `Missing(detail)`, `Duplicate(detail)`.
- External commands (`node … install.js`, `otherskill setup`) run through a small `trait Exec` (or fn arg) so tests use a fake that writes the expected files; the real one uses `std::process::Command` with the env above, a timeout, and captures stderr into the error.
- TDD per harness: prepare writes the expected files; second prepare changes nothing; check is `Ok` after prepare and `Missing` before; owner-default home is `Unmanaged` and untouched; tokimi missing → `NotFound`.
- Acceptance: `cargo test -p so-accounts`, clippy as above.

### Task 3: launch wiring, doctor and CLI (so-supervisor, superorchestrator)

- Before a run's process starts, call `prepare_account` per `mode` (once per account per supervisor lifetime plus whenever check is not `Ok`). `require` + failure → run fails with `context tools not ready for account X: <detail>; run superorchestrator doctor`. `auto` + failure → warning in the run log, launch continues.
- Doctor: one line per account `context tools <account>` with tokimi and OtherSkill state (ok / warn for auto / fail for require).
- CLI: `superorchestrator account tools <name> [--apply]` prints the check, `--apply` runs prepare.
- Tests: doctor unit test; supervisor test that a `require` account with missing tools fails the run with the message.
- Acceptance: `cargo test -p so-supervisor`, `cargo test -p superorchestrator`, clippy.

### Task 4: docs and measurement (lead)

- `docs/guide/context-tools.md` (short page) and ADR `0014-spawned-agents-get-context-tools.md`.
- Measure on agy (the only account with quota; codex is out until 2026-12-05; claude accounts are not used for children): fixed prompt tokens (first request input) and tool-output tokens on 3 fixed tasks, before and after `account tools --apply`, recorded in `docs/plans/e89-evidence/`.
