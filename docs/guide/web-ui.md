# The web UI

The web UI runs inside the supervisor. It shows what SO is doing and lets you change settings. It uses the same JSON API as the CLI, under `/api/v1`.

## Start it

```sh
so ui
```

This starts the supervisor if needed, prints a sign-in URL (default `http://127.0.0.1:7878/token#token=…`) and opens your browser. The fragment carries a random, single-use login code, never the long-lived token. The supervisor mints a fresh code for every `ui` call over its private socket. Codes expire after 60 seconds and are exchanged through the existing token-to-cookie endpoint. The browser removes the fragment from its current history entry before posting the fragment value unchanged. Options: `--bind ADDR`, `--port N`, `--token T` and `--no-open`. If the UI already runs, the options are ignored and a fresh login code is returned for that same UI.

The browser's global history may still record the original fragment. A history entry or copied URL cannot authenticate again after its code has been redeemed; copying the URL is safe after first use. An unused code expires after 60 seconds. Treat an unused, unexpired URL as a sign-in credential. Run `so ui` again for a fresh code if needed.

`--no-open` prints the URL without starting `xdg-open` or `open`, avoiding URL exposure in opener argv entirely. When an opener runs, its argv contains only the short-lived code, never the persistent token. On shared machines, keep explicit tokens in the private config file.

## Pages

- **Dashboard.** Accounts with sign-in state, 5-hour and weekly headroom per pool with reset times, cooldowns ("cooling down until 14:30 (in 2h 10m)"), active runs against the cap, live runs, recent escalations, and cost and tokens per day.
- **Sessions.** Orchestrator and interactive sessions. Filter by active, escalated or failed.
- **Runs.** Live run tree (`/runs`) grouped by workspace folder (root run's `cwd`), showing parent-to-child runs with state, harness/account/model, level, age, and cost/tokens. Expand a run for `RunReport` checkpoints (met/unmet and evidence, when present), blockers, latest progress, check results, PR link, and timeline link. Filter by active only or folder.
- **Session timeline and agent graph.** Follow runs in a live Gantt timeline with a minimap or use **Agent Graph** to see their parent and subagent links. Filter by state or text, group the graph by hierarchy, status, or harness, and use the keyboard to select a run. Both views open the run panel with the brief, route decision, events, transcript, result, worktree, join command, and run actions.
- **Accounts.** Add, import, edit cap, priority and pools, enable or disable, flag a cooldown (shown with its end time), remove, and sign in.
- **Levels.** Edit levels and the routing instruction, preview a route, read the decision log, and see the model catalog with a refresh button. The nav label was "Routing" in earlier versions; the page is still at `/routing`. Each level lists its models in order, with add, remove and move controls.
- **Agents.** List, view and edit agent files.
- **Workflows.** Saved workflows, runs and step status.
- **Settings.** `config.toml` fields, notifications, worktree defaults, the UI, and a System tab (doctor, worktrees). The **Decider** tab sets the routing decider (`[router.jev]` and `[router.policy]`): endpoint, model and fallback model (free text; the defaults are offered as suggestions, because OpenRouter has no list of decision-capable models), what to do when it is unreachable, timeout, minimum confidence and margin, and the key. Choose an environment variable, a key file, or paste a key; a pasted key goes to a file the supervisor writes (see [config](config.md#decider)) and is never shown again, only its source and last four characters. A notice names any environment variable that overrides a field. **Test decider** rates a sample prompt with the saved config, so it works before a restart, and shows the complexity, level, confidence, model and latency, or the error. The tab also shows when a restart is required.

The terminal UI covers most of the same ground; the [feature map](parity.md) lists what each surface can do.

The Routing page's Insights panel shows per-level history, example tasks and suggestions. Apply a suggestion to save its proposed levels through the existing levels API; restart the supervisor to use the change. See [Level insights and suggestions](routing.md#level-insights-and-suggestions).

![Dashboard](../img/web-dashboard.png)

![Sessions](../img/web-sessions.png)

![Accounts](../img/web-accounts.png)

![Levels at `/routing`](../img/web-levels.png)

## Hosting and the token

The UI binds to loopback by default. Every bind requires a token, including loopback: other users on the same machine can reach loopback TCP. Requests without a valid session cookie or bearer token receive 401.

If neither `--token` nor `ui.token` is set (or the configured value is empty), startup generates a 256-bit token from the OS CSPRNG and saves it as `ui-token` in the config directory, with mode 0600. Restarts reuse that token, and subsequent `so ui` calls return fresh single-use sign-in URLs for the running supervisor. Missing files are created atomically; malformed files, symlinks, files owned by another user, and files with broader permissions stop startup. The `ui_start` error (and `so ui`) names the file, the reason (not 0600, a symlink, malformed or owned by another user) and the hint `remove <path> to regenerate it`. To recover, remove that file; the next start generates a new token and invalidates old cookies.

Bookmarks of the bare `http://127.0.0.1:7878` from earlier versions, which opened without a token, now show the token prompt. Open the UI with `so ui` instead, which prints and opens a fresh sign-in URL.

To bind to another address, you may supply your own token:

```sh
so ui --bind 0.0.0.0 --token "$(openssl rand -hex 24)"
```

Opening the CLI URL exchanges its single-use code through `POST /api/v1/token` (the UI uses its `/api/v1/auth` alias), then keeps a session cookie (`so_token`, HttpOnly, SameSite=Strict, 7 days). Opening the base URL manually shows the token prompt when no valid cookie is present. Scripts can read the generated token from the private file and send `Authorization: Bearer <token>`. Wrong tokens, used or expired login codes, bearer credentials and cookies count toward the per-IP limit of five failures per minute; a sixth attempt receives 429. Invalid cookies are also cleared. Valid API cookies and bearer credentials remain accepted while guesses are limited.

`--token` takes precedence over `ui.token`, and either overrides the generated file. To persist an explicit token, set `ui.token` in `config.toml` (mode 0600). The API cannot read or change the token, including the generated file. Changing the effective token invalidates existing cookies. For access from other machines, prefer an SSH tunnel or a reverse proxy with TLS. If a trusted proxy terminates TLS, the cookie is marked `Secure` only when that proxy sends `X-Forwarded-Proto: https`.

The supervisor keeps at most 64 pending login codes, removes expired codes, and evicts the oldest pending code when full. Redemption compares code values in constant time and consumes a successful match atomically. Login codes do not work as API bearer credentials.

The UI checks the `Host` and `Origin` headers against DNS rebinding and cross-site requests. Its CSP uses `style-src 'self'` and permits inline style attributes for dynamic bars, timeline positions and library layout. Inline style elements require a fresh document nonce (charts and Radix) or Sonner's exact stylesheet and empty-element hashes. Credential homes and auth files are never served.

## Reach it over a tailnet

To make the UI reachable from other devices on your tailnet, set a wildcard bind and restart the supervisor:

```sh
so config set ui.bind 0.0.0.0
```

A wildcard bind skips the `Host` check because the server can be reached under any hostname; the UI token remains the guard. Do not restart the supervisor while runs are active. After the change, restart it (for a systemd user service, run `systemctl --user restart so.service`). The `so ui` command prints a URL using `127.0.0.1`; replace that host with this device's Tailscale MagicDNS name or Tailscale IP, for example `http://my-laptop:7878`. Sign in with the token stored in the `ui-token` file in the config directory. The login code in the printed URL is single-use and lasts 60 seconds.

`0.0.0.0` also listens on the LAN. With UFW's default deny incoming policy and no broader allow rule for port 7878, this allows it on `tailscale0`:

```sh
sudo ufw allow in on tailscale0 to any port 7878 proto tcp
```

For nftables, add this accept rule to the input chain (ensure your chain policy/rules reject other interfaces to this port):

```sh
sudo nft add rule inet filter input iifname "tailscale0" tcp dport 7878 accept
```

## Run it as a service

```sh
so ui --install-service
```

On Linux this writes a systemd user unit. On macOS it writes a launchd agent. The service runs `so daemon --foreground` and keeps the supervisor up. The installer bakes your current `PATH` into the service definition so tools and harnesses resolve; re-run `so ui --install-service` after changing `PATH`. On Linux, the unit also includes `EnvironmentFile=-<config dir>/supervisor.env` after `Environment=`, so you can override `PATH` or supply secrets like `OPENROUTER_API_KEY` there (one `KEY=value` per line, mode `0600`) without writing secrets into the unit file; on macOS launchd has no `EnvironmentFile`, so secrets must be set another way. The command also sets `ui.enabled = true`, so the supervisor serves the UI when it starts. It prints the command that enables the service. On Linux:

```sh
systemctl --user daemon-reload && systemctl --user enable --now so.service
```

`--bind`, `--port` and `--token` with `--install-service` are saved to `config.toml`.

Without the service, the supervisor stops after `supervisor.idle_exit` (default 10 minutes) with no active runs, no MCP clients and no open UI streams.
