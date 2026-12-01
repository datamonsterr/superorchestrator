<p align="center">
  <img src="docs/img/logo.svg" alt="Superorchestrator logo" width="72" height="72" />
</p>

<h1 align="center">superorchestrator</h1>

<p align="center">
  Delegate coding work from one orchestrator to Codex, Antigravity, OpenCode, and Claude across many logged-in accounts.
</p>

<p align="center">
  <a href="https://github.com/datamonsterr/superorchestrator/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/datamonsterr/superorchestrator/ci.yml?branch=main&label=CI" alt="CI status" /></a>
  <a href="https://github.com/datamonsterr/superorchestrator/tags"><img src="https://img.shields.io/github/v/tag/datamonsterr/superorchestrator?label=release&sort=semver" alt="Latest release" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/github/license/datamonsterr/superorchestrator" alt="MIT license" /></a>
  <a href="https://github.com/datamonsterr/superorchestrator/stargazers"><img src="https://img.shields.io/github/stars/datamonsterr/superorchestrator" alt="GitHub stars" /></a>
</p>

## Why

A single coding-agent session hits rate limits, 5-hour and weekly usage caps, and model strengths that vary by task. Moving work by hand between CLIs and logins breaks your flow and loses trace history.

Superorchestrator puts one per-user **supervisor** behind a standard MCP server. Your **orchestrator** (depth 0) delegates **runs** to **subagents** across **harnesses** (`codex`, `agy`, `opencode`, `claude`) and **accounts**, routes by complexity and **headroom**, isolates edits in git worktrees, and records every event in SQLite.

## Features

- **Multi-harness, multi-account routing**: picks an account, model, and effort from configured complexity levels, active run caps, and 5-hour/weekly headroom, with automatic failover.
- **Worktree isolation and review gate**: runs subagents in dedicated git worktrees so you can inspect diffs, run checks, reject, or land changes cleanly.
- **Live join and messaging**: attach directly to a run's native session with `superorchestrator join` or exchange messages between parent and child runs.
- **Web UI, terminal UI, and CLI**: watch live timelines, agent graphs, headroom, and route decisions from your browser or terminal.
- **QuickJS workflows**: run multi-step and parallel agent scripts in an embedded QuickJS runtime.
- **Claude Code monitor plugin**: open `/so-monitor` for account headroom and the session's run timeline.

### Supported platforms and harnesses

| Platform | Support |
|---|---|
| Linux (Ubuntu, Arch), x86_64 and aarch64 | First class |
| macOS, aarch64 and x86_64 | Supported. `agy` allows one account only. |
| Windows | Not supported |

| Harness | Command | Notes |
|---|---|---|
| Codex | `codex` | Live join through the app-server |
| Antigravity | `agy` | One `.gemini` directory per account. Linux only for several accounts. |
| OpenCode | `opencode` | Live attach |
| Claude | `claude` | Ranks last in routing; no level lists a Claude model by default |

## Install

Run the installer (verifies checksums and installs to `~/.local/bin`):

```sh
curl -fsSL https://raw.githubusercontent.com/datamonsterr/superorchestrator/main/install.sh | sh
```

Set `SUPERORCHESTRATOR_INSTALL_DIR` to change the target directory, or pass a version tag with `sh install.sh <version>`.

To build from source, install the Rust toolchain (see [rust-toolchain.toml](rust-toolchain.toml)), Node 24 (see [web/.nvmrc](web/.nvmrc)), and `pnpm`. Build the web UI first because the binary embeds it:

```sh
pnpm -C web install --frozen-lockfile
pnpm -C web build
cargo build --release -p superorchestrator
```

## Quick start

`superorchestrator setup` initializes your config directory, discovers installed harnesses, adds and signs in to accounts, and runs `superorchestrator install`.

`superorchestrator install` registers the MCP server with all four harnesses (`claude` via `claude mcp add`, `~/.codex/config.toml`, `~/.config/opencode/opencode.json`, and `~/.gemini/config/mcp_config.json`) and installs the agent skills. Preview any changes without writing files using `--dry-run`.

`superorchestrator setup --orchestrator` accepts `claude` (default) or `codex`.

### Claude Code

```sh
superorchestrator setup
superorchestrator doctor
claude
```

Ask Claude Code to delegate a task:

> Delegate adding a unit test for the date parser in `src/date.rs` to another agent. Run it in a worktree, wait for it, then show me the diff.

Watch runs from another shell with `superorchestrator runs list` or `superorchestrator status`.

### Codex

Use Codex CLI as the orchestrator:

```sh
superorchestrator setup --orchestrator codex
```

See [Codex as orchestrator](docs/guide/codex-orchestrator.md) for reserved accounts, hooks, and plugin details.

### OpenCode

`setup --orchestrator` only accepts `claude` or `codex`, so OpenCode relies on `superorchestrator install` (run by `setup`) registering the MCP server in `~/.config/opencode/opencode.json`:

```sh
superorchestrator setup
superorchestrator doctor
opencode
```

Ask it to delegate a task:

> Delegate adding a unit test for the date parser in `src/date.rs` to another agent. Run it in a worktree, wait for it, then show me the diff.

### Antigravity

`setup --orchestrator` only accepts `claude` or `codex`, so Antigravity relies on `superorchestrator install` (run by `setup`) registering the MCP server in `~/.gemini/config/mcp_config.json`:

```sh
superorchestrator setup
superorchestrator doctor
agy
```

Ask it to delegate a task:

> Delegate adding a unit test for the date parser in `src/date.rs` to another agent. Run it in a worktree, wait for it, then show me the diff.

Each `agy` account gets its own `.gemini` directory; several accounts are supported on Linux only.

## Configuration

Superorchestrator stores `config.toml`, `models.toml`, `accounts/`, `agents/`, `workflows/`, and `state.db` under `~/.config/superorchestrator/` (or `$SUPERORCHESTRATOR_CONFIG_DIR`, or `--config-dir DIR`).

Read and update settings from the CLI:

```sh
superorchestrator config get limits.global_cap
superorchestrator config set limits.global_cap 8
superorchestrator config edit
```

See the [config reference](docs/guide/config.md) for all keys, defaults, and directory layout.

## Routing

When a subagent is spawned with `harness: auto` (the default), the router scores task complexity, picks the matching **level** in `config.toml`, and selects an eligible **model ref** (`harness/model[/effort]`) and account based on cap and headroom.

List configured levels and their model refs from the CLI:

```sh
superorchestrator levels list
```

The default complexity decider is Cloudflare's Clef on Workers AI (`clef-flash`, escalating to `clef`), then Jev if an OpenRouter key is set, then a local heuristic. One Cloudflare API token in `~/.config/superorchestrator/cloudflare.env` enables it; see [Clef decider (Workers AI)](docs/guide/routing.md#clef-decider-workers-ai).

Read the [routing guide](docs/guide/routing.md) to configure levels, model refs, task family preferences, the complexity decider, and finding a System One model.

## Web UI

Start the local web UI (and supervisor if not running):

```sh
superorchestrator ui
```

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/img/web-dashboard-dark.png" />
  <img src="docs/img/web-dashboard.png" alt="Superorchestrator web UI dashboard" />
</picture>

Prefer the terminal? Run `superorchestrator tui`. See the [web UI guide](docs/guide/web-ui.md) and [terminal UI guide](docs/guide/tui.md).

## Architecture

Each orchestrator session starts a thin stdio `superorchestrator mcp` client that talks over a local Unix socket to the single per-user **supervisor** (`superorchestrator daemon`). The supervisor owns all harness processes, enforces caps and run identity tokens, manages git worktrees and the review gate, and persists state to SQLite (`state.db`, WAL mode). The web UI, TUI, and CLI read from the supervisor and `state.db`.

```mermaid
flowchart LR
  Orch["Orchestrator harness<br/>(Claude Code / Codex / OpenCode / agy)"] -->|stdio| MCP["superorchestrator mcp<br/>(thin client)"]
  MCP -->|Unix socket| Sup["Supervisor<br/>(SQLite · Router · Worktrees · Review gate)"]
  Sup --> D1["codex driver"] --> A1["Codex accounts"]
  Sup --> D2["agy driver"] --> A2["Antigravity accounts"]
  Sup --> D3["opencode driver"] --> A3["OpenCode accounts"]
  Sup --> D4["claude driver"] --> A4["Claude accounts"]
  UI["Web UI / TUI / CLI"] -->|Unix socket & state.db| Sup
```

See [SPEC.md](SPEC.md), [CONTEXT.md](CONTEXT.md), [ADR-0001](docs/adr/0001-per-user-supervisor-owns-runs.md), and [ADR-0002](docs/adr/0002-sqlite-is-the-system-of-record.md) for design details.

## Documentation

### Guides

- [Getting started](docs/guide/getting-started.md) — install, setup, and first delegation
- [Use cases](docs/guide/use-cases.md) — worked examples for common workflows
- [Accounts and wrappers](docs/guide/accounts.md) — credential homes, login flows, and caps
- [Routing, models, and levels](docs/guide/routing.md) — model refs, complexity decider, and tuning
- [Custom agents](docs/guide/agents.md) — reusable agent profiles
- [Workflows](docs/guide/workflows.md) — QuickJS multi-step scripts
- [Reviewing and landing runs](docs/guide/review.md) — review gate, checks, and merging
- [Codex as orchestrator](docs/guide/codex-orchestrator.md) — Codex CLI setup and reserved accounts
- [The web UI](docs/guide/web-ui.md) — dashboard, timelines, agent graph, and auth
- [The terminal UI](docs/guide/tui.md) — TUI views and shortcuts
- [Web UI and TUI feature map](docs/guide/parity.md) — feature comparison across surfaces
- [Config reference](docs/guide/config.md) — `config.toml` keys and directory layout
- [Notifications](docs/guide/notifications.md) — Discord and desktop notifications
- [Security model](docs/guide/security.md) — credentials, isolation, and local interfaces
- [Troubleshooting](docs/guide/troubleshooting.md) — `superorchestrator doctor` and common fixes
- [Migrating](docs/guide/migrate.md) — migrating from legacy scripts

### Integrations and maintainer docs

- [Claude Code plugin](plugin/README.md) — MCP setup and `/so-monitor`
- [Orca coordinator integration](integrations/orca/README.md) — using superorchestrator from Orca
- [SPEC.md](SPEC.md) — full system specification
- [CONTEXT.md](CONTEXT.md) — domain glossary
- [Architecture Decision Records](docs/adr/0001-per-user-supervisor-owns-runs.md) — recorded design decisions (`docs/adr/`)
- [Releasing](docs/release.md) — cargo-dist release process

## Contributing

Contributions are welcome. See [CONTRIBUTING.md](CONTRIBUTING.md) for development setup, local checks, branch workflow, and commit conventions.

## Security

See [SECURITY.md](SECURITY.md) for reporting vulnerabilities and the [security model guide](docs/guide/security.md) for how credentials, isolation, and local sockets work.

## License

MIT licensed. See [LICENSE](LICENSE).

## Star history

<a href="https://star-history.com/#datamonsterr/superorchestrator&Date">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/svg?repos=datamonsterr/superorchestrator&type=Date&theme=dark" />
    <source media="(prefers-color-scheme: light)" srcset="https://api.star-history.com/svg?repos=datamonsterr/superorchestrator&type=Date" />
    <img alt="Star History Chart" src="https://api.star-history.com/svg?repos=datamonsterr/superorchestrator&type=Date" />
  </picture>
</a>
