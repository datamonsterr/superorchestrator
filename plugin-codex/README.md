# SO for Codex

Install with `codex plugin marketplace add <repo URL or path>`, then
`codex plugin add so@so`. The plugin's hooks need
trust: review and trust them with `/hooks` in Codex. Codex documents plugin
lifecycle hooks as supported for manually installed plugins. If they do not run
in your Codex surface, run `so runs list` instead.

`so install` also writes `[mcp_servers.so]` in
Codex `config.toml`. That entry takes precedence over the plugin's server of the
same name.
