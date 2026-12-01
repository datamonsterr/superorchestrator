# Rename product and CLI to SO (`so`)

Status: accepted · 2026-12-02

## Context

The project has grown around the short `so` prefix: all workspace library crates (`so-core`, `so-store`, `so-supervisor`, `so-mcp`, `so-web`), branch prefixes (`so/`), and the `/so-monitor` slash command already use `so`. Typing `superorchestrator` in CLI commands, `SUPERORCHESTRATOR_*` environment variables, and `mcp__superorchestrator__*` tool names adds friction without adding clarity.

## Decision

Rename the product, primary binary, configuration paths, environment variables, MCP server, and skills to **SO**:

- **Product and crate**: product name **SO**; binary crate `crates/so`; primary binary `so`.
- **Environment variables**: `SO_*` (`SO_CONFIG_DIR`, `SO_SOCKET`, `SO_RUN_ID`, `SO_RUN_TOKEN`, `SO_LOG`, `SO_ROUTER_MODEL`, `SO_ROUTER_FALLBACK_MODEL`, `SO_DECIDER`, `SO_CLEF_MODEL`, `SO_CLEF_ESCALATE_MODEL`, `SO_DISCORD_WEBHOOK`, `SO_INSTALL_DIR`).
- **Paths**: config dir `$XDG_CONFIG_HOME/so` / `~/.config/so`; Unix socket `$XDG_RUNTIME_DIR/so.sock` (macOS `~/Library/Caches/superorchestrator/sock`); project directory `.so/`.
- **MCP and skills**: MCP server name `so` (`mcp__so__*` tools); shipped skills `use-so-mcp`, `so-cli`, and `so-config`; managed blocks `<!-- so:begin -->` / `<!-- so:end -->` and skill marker `<!-- so:managed -->`.
- **Repository URL**: `github.com/datamonsterr/superorchestrator` remains unchanged until the GitHub repository itself is renamed after merge.

### Compatibility

To avoid breaking existing setups on upgrade:

- **Deprecated CLI alias**: `superorchestrator` is installed as a deprecated alias binary for one release. It prints a deprecation warning when stderr is a TTY and is scheduled for removal in the next release.
- **Environment variable fallback**: `SO_*` is read first, falling back to `SUPERORCHESTRATOR_*`. Child processes launched by the supervisor receive both names.
- **Config directory migration**: on first run, if `~/.config/so` does not exist and `~/.config/superorchestrator` is a real directory (not a symlink), SO renames it to `~/.config/so` and leaves a symlink at `~/.config/superorchestrator` pointing to the new directory. If the rename fails, SO falls back to reading `~/.config/superorchestrator`.
- **Socket fallback**: the supervisor always binds `so.sock`. Clients check `so.sock` first and fall back to `superorchestrator.sock` only when a live listener is accepting connections there (ignoring stale socket files).
- **Project directory fallback**: `.so/` is primary; `.superorchestrator/` is still read for agents and workflows, with `.so/` winning when both exist.
- **Installer and `so install`**: `install.sh` installs `so` and the `superorchestrator` alias; `so install` replaces managed legacy `superorchestrator` MCP entries and removes legacy `superorchestrator*` skill directories and `<!-- superorchestrator:begin -->` blocks before writing the `so` equivalents.

## Consequences

- Commands, environment variables, MCP tool names, and paths are shorter and consistent with the `so-*` crates.
- Existing users upgrade without losing config, active supervisor connections, or project agents, provided they run `so install`, restart the supervisor when no runs are active, and update scripts before the next release removes the `superorchestrator` alias.
- Compatibility fallbacks add small, isolated shims in `so-core` and `so-agents` that can be removed cleanly after the transition release.
