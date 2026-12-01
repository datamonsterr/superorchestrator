# Routing, models and levels

When a spawn uses `harness: auto` (the default), the router picks the account, model and effort. This page explains how, and how to tune it.

## Models and levels

Routing has no separate list of approved combinations. A **model ref** names one harness, model and effort in a single string, and you list the refs you approve on the **levels** in `config.toml`. A level is a range of task complexity, and the models listed on it are the ones routing may pick for tasks in that range.

A model ref has the form `harness/model[/effort]`:

- `harness` is `codex`, `agy`, `opencode` or `claude`.
- For `codex`, `agy` and `claude`, the last segment is the effort when the harness accepts it. Otherwise the whole rest is the model, and there is no effort.
  - `claude`: `low`, `medium`, `high`, `xhigh`, `max`.
  - `agy`: `low`, `medium`, `high`, `xhigh`, `max`, `thinking`.
  - `codex`: `minimal`, `low`, `medium`, `high`, `xhigh`, `max`, `ultra`.
- For `opencode` the rest is `provider/model[/variant]`. Two segments mean no effort; three or more mean the last segment is the effort. `opencode/opencode/deepseek-v4.1-flash-free` is a model with no effort, and `opencode/openai/gpt-5/high` has effort `high`.

Examples: `codex/gpt-6.1-sol/high`, `agy/gemini-3.8-flash-medium/medium`, `agy/claude-sonnet-4-6/thinking`, `claude/claude-sonnet-5-5/medium`.

`agy/claude-sonnet-4-6/thinking` and `agy/claude-sonnet-4-6` are both valid. `agy/claude-sonnet-4-6/high` is rejected when the config loads, because that model has no `high` effort. The ref string is the id everywhere: it appears as `choice_id` in runs, in `route_decision` events, in route results and in `list_harnesses`.

```toml
[[router.levels]]
name = "complex"
min = 63
max = 87
models = ["agy/claude-sonnet-4-6/thinking", "opencode/opencode/muse-spark-1.3", "codex/gpt-6.1-sol/high"]
```

A level lists its models in preference order. The first eligible model is preferred. A model is enabled by being listed; there is no separate enable switch, role, description or priority field.

Each level needs `models`, `tier`, or both. `tier` (`high`, `mid` or `fast`) is the catalog's model class. It applies only when `models` is empty, and then every eligible model of that tier is a candidate, in config order. When `models` is not empty, `tier` is ignored.

Duplicate refs in one level are rejected.

### Task family preferences

Add a `families` table to any complexity level to give different kinds of work their own model order. For example, a moderate review can prefer a Codex model and a moderate UI task can prefer a Gemini model.

```toml
[[router.levels]]
name = "moderate"
min = 38
max = 62
models = ["codex/gpt-6-luna/medium", "agy/gemini-3.8-flash-high/high", "codex/gpt-6.1-sol/medium"]
families = { code_review = ["codex/gpt-6.1-sol/medium"], ui_design = ["agy/gemini-3.8-flash-high/high"] }
```

The router scores complexity and classifies the [task family](#openrouter-workspace-classifier) in the same Decisions request. Complexity selects the level. Eligible models preferred for that family lead within the level, followed by the level's usual order. Set preferences for models already available through the level's `models` list or tier. With an absent family answer, an unconfigured family, or unavailable preferred models, the level's usual order applies. Explicit pins still constrain routing.

Use `superorchestrator models list` to check model refs and `superorchestrator route "Review the parser change for regressions" --explain` to verify how a real brief routes.

### Migrating from the choices table

Older configs defined a choices table and listed its entries by id on each level. That format is gone. A config that still has the old table at the top level, or a `choices` list on a level, fails to load with this message:

```
[[choices]] is no longer read: list models on each [[router.levels]] entry as harness/model/effort, e.g. models = ["codex/gpt-6.1-sol/high"] (docs/guide/routing.md)
```

There is no compatibility mode. To move, write each approved combination as a ref, put the refs on the level in the order you want, and delete the old choices table. The old `enabled`, role, `description` and `priority` keys have no equivalent: enable a model by listing it, and express preference by order.

### Seeded levels

`superorchestrator init` writes five levels into a new `config.toml`, listing the seeded models in this order:

| Level | Range | Models |
|---|---|---|
| `trivial` | 0-12 | `agy/gemini-3.8-flash-low/low`, `agy/gemini-3.8-flash-medium/medium` |
| `simple` | 13-37 | `agy/gemini-3.8-flash-medium/medium`, `codex/gpt-6-luna/medium`, `opencode/opencode/deepseek-v4.1-flash-free` |
| `moderate` | 38-62 | `codex/gpt-6-luna/medium`, `agy/gemini-3.8-flash-high/high`, `codex/gpt-6.1-sol/medium` |
| `complex` | 63-87 | `codex/gpt-6.1-sol/high`, `agy/claude-sonnet-4-6/thinking` |
| `expert` | 88-100 | `codex/gpt-6.1-sol/xhigh`, `codex/gpt-6.1-sol/high`, `agy/claude-sonnet-4-6/thinking` |

Codex leads from `moderate` up, so a signed-in Codex account is used once a task needs more than a Flash worker. `gpt-6-luna` is seeded only for `moderate` and below. Claude is not seeded. To allow a Claude model, list it on a level, for example `claude/claude-sonnet-5-5/medium`. Claude still ranks last unless a call names it (see [Claude rank](#claude-rank)).

`init` writes levels only when it creates the file. An existing config is never changed, so edit the levels yourself with `superorchestrator config edit` or on the Levels tab of the web UI.

### Managing levels from the command line

`superorchestrator levels` edits `router.levels` without opening the file. These commands change `config.toml` only, so restart the supervisor to apply:

```sh
superorchestrator levels list [--json]
superorchestrator levels add <name> --min N --max N [--tier high|mid|fast] [--model REF]...
superorchestrator levels edit <name> [--name NEW] [--min N] [--max N] [--tier T | --no-tier]
superorchestrator levels remove <name>
superorchestrator levels reset                  # remove router.levels; the defaults apply again
superorchestrator levels model add <level> <harness/model[/effort]> [--position N]
superorchestrator levels model move <level> <harness/model[/effort]> --position N
superorchestrator levels model remove <level> <harness/model[/effort]>
```

`levels list` shows each level's range and its models in preference order: position (1 is the most preferred), model ref, harness, model, effort and state. The state is `on` when the catalog lists the model and an enabled account serves its harness, `off` when the catalog lists it but no enabled account serves its harness, and `unknown` when the catalog does not list it. A level that lists no models shows its tier instead. With no levels in the file it says `(defaults)`.

`add` needs `--tier` or at least one `--model`. `model add` appends unless you pass `--position`, and `levels model add` on a level that has a tier makes the level use its listed models. Positions run from 1 to the number of models (one more for `add`). Refs are parsed with the same rules as the config, so a malformed ref or an effort the harness does not accept is refused. When the file has no `router.levels`, the current defaults are written first, so your edit is relative to what was in effect. Every command is one validated write, like a load: an overlap, a duplicate ref or a level left with neither models nor tier is refused and nothing is written. Rewriting `router.levels` drops any comments inside that block (comments elsewhere are kept). `levels reset` asks for confirmation; pass `--yes` in a script.

`levels remove` refuses to remove the last level, because nothing would be routable; use `levels reset`. With `--json`, `levels list` prints the resolved view above, while the other commands print `{ok, levels, materialised_defaults, restart_required}`, where `levels` has the config shape (`name`, `min`, `max`, `tier`, `models` as ref strings).

### Level insights and suggestions

`superorchestrator levels suggest` summarizes routing history by the levels currently configured and lists deterministic suggestions. Example output (illustrative):

```text
Routing insights: 42 history runs
simple 13-37: 18 runs
  accepted 72.2% rejected 16.7% failed 5.6% failover 11.1%
  median complexity 24.0 median duration 61200.0 ms
  model agy/gemini-3.8-flash-medium/medium: 12 runs, 83.3% success
  [history] c=34 accepted Rename the config loader and update its callers (borderline)
high 63-100: 0 runs
  accepted - rejected - failed - failover -
  median complexity - median duration - ms
  [eval] c=94 - Design a sharded job queue with exactly-once delivery
Suggestions:
  shift-boundary:simple:37-32: 4 of 6 runs within 5 of `simple`'s upper bound had a bad outcome (67%); move the boundary down by 5 toward `moderate`.
    simple.max: 37 -> 32
    moderate.min: 38 -> 33
3 unassigned models
```

Each example line reads `[source] c=NN outcome excerpt`. `c=NN` is the complexity the decider gave the run, rounded. The outcome is `accepted`, `rejected`, `failed` or `succeeded`; eval examples have no outcome and show `-`. Eval lines appear only under a level with fewer than three history examples. `(borderline)` marks an example within five points of the level's boundary. A success rate is the share of counted runs (outcome not other) that are not bad.

The command supports `--json` for structured output. To apply a suggestion, copy its id:

```sh
superorchestrator levels suggest --apply shift-boundary:simple:37-32
```

The proposed levels are validated and written through the same path as other levels edits. The command prints `applied <id>` and the note to restart the supervisor to apply the change. The web page and TUI provide their own apply actions.

The report shows per-level run counts, complexity min/median/max and 10-point buckets, outcome counts and rates, failover and escalation rates, median duration, and per-model success rates. Example tasks are redacted excerpts from history: up to three are closest to the level's complexity centre, with up to two more near a boundary (within five points). When fewer than three history examples exist, bundled eval tasks fill the display and carry the `eval` label. These examples help inspect which tasks fall into a level; eval examples are illustrative and are not routing history.

History is assigned to the levels in effect now by complexity, even when a record's original level differs. Outcome precedence is rejected, accepted, failed, succeeded, then other. Other outcomes are excluded from rates. A bad outcome is a rejection, failure, escalation or failover.

Suggestions use these rules:

- **shift-boundary.** When at least five runs within five points of a level's upper bound have a bad rate of at least 50% (a clear majority), move that bound down five points. The next level's `min` moves down five too, only when it was `max + 1`, so gaps are kept. Skipped when the new `max` would be below the level's `min`.
- **promote-model.** When both models have at least five runs and a later model's success rate leads by at least 20 points (a gap larger than noise at small samples), move it ahead of the earlier one.
- **assign-model.** Append an unlisted catalog model to a level of its tier. A level's tier is its `tier`, else the majority catalog tier of its listed models, with ties going to the higher tier. Tier-only levels are skipped, since they already admit the model. Each level gets at most 3 suggestions, ranked by: harness already listed in some level, then free cost, then ref id. The last one says how many more were cut; the full list is in the unassigned models.
- **close-gap.** Extend a level to cover an uncovered range.
- **remove-empty.** With at least two levels, remove a level that lists models when the catalog knows none of them. Its range goes to the lower neighbour (its `max` extended), or to the next level up (its `min` extended) when it is the lowest.

Invalid proposed level sets are omitted.

The web Routing page shows the same report in its Insights panel, and the TUI Levels tab shows it under the level list:

![Insights panel on the web Routing page](../img/web-insights.png)

![Insights and suggestions in the TUI Levels tab](../img/tui-levels-insights.png)

### Level ranges

- `min` and `max` are integers from 0 to 100. The range covers complexity from `min` up to, but not including, `max + 1`, so a complexity of 37.5 is in a level `0-37`. A level with `max = 100` also includes 100.
- Level names must be non-empty and unique. Ranges must not overlap. Gaps are allowed: a complexity in a gap goes to the nearest level, and a tie goes to the higher one.
- An explicit `router.levels = []` loads and turns levels off (see below). Without the key, the defaults apply. The default levels list no models, so nothing routes until some level lists models; `superorchestrator init` seeds five levels that do.

## How the router decides

1. **Eligible models.** A listed model is eligible when its harness has an enabled account that is signed in, not flagged, not in cooldown, has headroom for the model's pool and is below its cap. There is no role filter. A call can exclude models with `exclude` (a list of refs), and accounts with `exclude_accounts`. Claude ranks last (see below).
2. **Complexity and family.** If a decider key is set (Clef or Jev, see below) and more than one model is eligible, the decider rates the task against five fixed anchors, from trivial to highly complex, and classifies its primary task family. The router maps the score to a complexity of 0 to 100. Without a key, or when the complexity answer is rejected, the router estimates the complexity from the task's keywords and length. The estimate is 20, 55 or 85.
3. **Level.** The router finds the level that contains that number (see [Level ranges](#level-ranges)). Outside every level, it takes the nearest one.
4. **Candidates.** The candidates of a level are its eligible listed models, in list order. With an empty `models` list, they are the eligible models of the level's `tier`, in config order. If the level has no candidate, the other levels are tried, nearest first.
5. **Pick.** Within the level, the first eligible model in the [task family's list](#task-family-preferences) wins when one is available. Otherwise the first eligible model in the level's usual order wins. The rationale explains the selection.
6. **Account.** Among the chosen model's harness accounts (see [Account choice](#account-choice)).

The decider sees only the task text (text over 8000 characters keeps its first 6000 and last 2000 characters, with an omission marker between), the agent profile name and the routing instruction. The task family question is sent only when a level configures `families`. It never sees account names, quota or usage, and it does not choose a model. A rejected answer is ignored, and the heuristic estimate is used instead. The answer is accepted only when it is a complete score with probabilities over the five anchors that sum to 1 (within 0.02), and its confidence is at least `router.policy.min_confidence` (0.45). `router.policy.min_margin` is deprecated and ignored.

The supervisor remembers accepted decider answers in memory for an hour (up to 256), keyed by the full request. Asking again for the same task, as a retry, a failover, a queued reroute or a repeated `route` does, then makes no request: the result has `decider_cached: true` and zero usage. Rejected answers and heuristic results are never remembered. A hit also hides a decider outage or a revoked key for up to an hour. `route eval` and the CLI's local route always ask the decider.

Task text is data. It cannot change which models are eligible.

If no level has an eligible candidate, every eligible model is ranked by the heuristic scorer. The rationale says so, and `level` in the result is null. An explicit empty `router.levels = []` always works this way: the decider still scores the task, `level` is null, and the rationale says "no levels configured".

`route --explain` shows the complexity, where it came from and the level, for example `complexity: 55.0 (jev)` and `level: mid`, followed by the ranked accounts. The MCP `route` tool returns the same fields.

## Account choice

Once the model is chosen, the router picks one of its harness's accounts. Only enabled accounts that are below their cap and whose pool is available are considered, in this order:

1. most headroom for the pool;
2. fewest active runs;
3. higher account `priority`;
4. least recently used;
5. name.

The first criterion that separates the accounts decides. The rationale ends with `account <name>: <why>`, where `why` is the criterion that decided it:

- `most headroom (N%)`
- `fewest active runs (N)`
- `higher priority`
- `least recently used`
- `the only usable account`
- `name order`

`RouteResult.ranked_accounts` lists every candidate account, best first, so you can see the order behind the pick. `route --explain` prints it as an `accounts:` line after `alternatives:`.

## Claude rank

Claude ranks last. The router picks a Claude model only when one of these holds:

- the call names it;
- no other eligible model has an account with headroom.

No level lists a Claude model by default, so auto routing does not use Claude accounts unless a level lists one.

## Pinning a model

`model` on `spawn_agent`, `route` and `route --model` accepts either a plain model name or a model ref.

- A ref pins harness, model and effort together. `route --model codex/gpt-6.1-sol/high` picks that model.
- A value whose first segment is a harness name is a ref. If the ref's rest does not parse for that harness, the call fails.
- An explicit `harness` or `effort` that disagrees with the ref is an error (`INVALID_PARAMS`), for example `model ref names codex but harness is agy`.
- A value whose first segment is not a harness name is a plain model name, as before. `opencode/<one segment>` is also a plain model name, so `opencode/deepseek-v4.1-flash-free` works as a model.
- A pinned ref that no level lists still runs. It is a synthetic candidate, and its id is the ref.
- A pinned call keeps its pick. Its complexity comes from the heuristic, and `level` is the level that complexity maps to.

Invalid efforts cannot reach routing: a ref with an effort its harness does not accept fails when the config loads.

## Previewing a route

```sh
superorchestrator route "Rename the foo module to bar" --explain
superorchestrator route "Port the parser to the new API" --agent worker --model codex/gpt-6.1-sol/high
```

`route` previews only. It reserves nothing. The task needs no quotes: `route fix a typo in README` routes "fix a typo in README". A task that starts with `eval` or `-` needs `--` first, as in `route -- eval the parser`, because `route eval` is the evaluation command.

- `--agent NAME` names the agent profile (default `worker`). The decider receives the name as `agent`. Profiles do not change the model choice; see [agents](agents.md).
- `--model REF` pins a model (see [Pinning a model](#pinning-a-model)).
- `--explain` prints the decision: the source and value of complexity, the level, the rationale, the alternatives and the `accounts:` line.

The MCP tool `route` takes the same values as `prompt`, `agent`, `exclude`, `exclude_accounts`, `harness`, `account`, `model` and `effort`.

## Clef decider (Workers AI)

Routing can use Cloudflare's [Clef decision models](https://developers.cloudflare.com/workers-ai/concepts/decision-models/) on Workers AI as the decider to score task complexity ([ADR-0006](../adr/0006-decider-scores-complexity.md)). `router.decider` defaults to `clef` (chain D: `clef-flash` → `clef` → Jev → heuristic), which matches or beats Jev accuracy at lower median latency (see [eval results](#eval-results-2026-12-01)).

Clef has two models on Workers AI: `clef-flash` ($0.038 per million input tokens) and `clef` ($0.24 per million input tokens), with no output-token charge.

```toml
[router]
decider = "clef"            # or "jev"; env SUPERORCHESTRATOR_DECIDER

[router.clef]
key_file = "~/.config/superorchestrator/cloudflare.env"   # default; dotenv with CLOUDFLARE_ACCOUNT_ID and CLOUDFLARE_API_TOKEN
model = "clef-flash"        # default; or "clef"; env SUPERORCHESTRATOR_CLEF_MODEL
escalate_model = "clef"     # set to "none" to disable; env SUPERORCHESTRATOR_CLEF_ESCALATE_MODEL
endpoint = "https://api.cloudflare.com/client/v4/accounts/{account_id}/ai/run/@cf/cloudflare/{model}"
timeout = "10s"
on_unreachable = "error"    # or "heuristic"; applies when Clef is unreachable and no Jev key exists
min_confidence = 0.40       # applies to both Clef models
```

`CLOUDFLARE_ACCOUNT_ID` and `CLOUDFLARE_API_TOKEN` set in the environment beat `key_file`. `SUPERORCHESTRATOR_DECIDER` overrides `router.decider`, and `SUPERORCHESTRATOR_CLEF_MODEL` overrides `router.clef.model`.

The default chain is `clef-flash` → `clef` → Jev → heuristic. A gate rejection or model error triggers the second Clef call using the same endpoint and credentials. Authentication errors (401/403) skip the second Clef model. The route includes usage from both Clef calls.

Jev runs when an OpenRouter key resolves. When no OpenRouter key resolves, the last Clef step (`clef`, or the primary model if escalation is disabled) is final and accepted even below `min_confidence`; the heuristic is used only if Clef is unreachable or returns an invalid answer. When Clef is unreachable and no Jev key resolves, `router.clef.on_unreachable` controls whether `route` returns an error (`"error"`) or uses the heuristic (`"heuristic"`).

`route --explain` shows `source: clef` when Clef answers:

```text
route: agy/gemini-3.8-flash-low/low on agy-acc1
source: clef
complexity: 8.0 (clef)
level: trivial
decider:    clef-flash (default); escalate clef (default)
```

Compare Clef and Jev on the bundled eval set:

```sh
superorchestrator route eval --require-live --decider clef
superorchestrator route eval --require-live --decider jev
```

### Eval results (2026-12-01)

| Decider | Bundled (40) | Holdout (16) | p50 / p95 ms (bundled) | $ per 1k routes (bundled) |
|---|---|---|---|---|
| clef-flash alone | 32/40 | – | 171 / 371 | 0.018 |
| clef (27B) alone | 35/40 | – | 264 / 512 | 0.116 |
| Jev (typesafe/jev-1.14) | 37/40 | 15/16 | 716 / 756 | 0.027 |
| Chain D, gate 0.30 | 36/40 | 14/16 | 350 / 1270 | 0.079 |
| Chain D, gate 0.40 (default) | 38/40 | 15/16 | 531 / 1447 | 0.107 |
| Chain D 0.40, no Jev key (last Clef step final) | 36/40 | 15/16 | 359 / 573 | 0.097 |

Notes: accuracy is the share of cases whose complexity lands in the labelled anchor range (`complexity_accuracy`). The 0.40 gate was chosen on the bundled set and checked on the holdout set. With the gate at 0.40 about 28% of bundled cases go past both Clef models to Jev; without a Jev key the `clef` answer is accepted instead (the no-Jev-key row was re-run on 2026-12-02 with that rule). Clef confidence is computed from the shape of the probability distribution and runs lower than Jev's, so Clef has its own gate (`router.clef.min_confidence`). Reproduce: `superorchestrator route eval --require-live --decider clef` and `--decider jev`; add `--cases crates/so-router/evals/holdout.jsonl` for the holdout.

### Create a Workers AI token

1. Log in to the Cloudflare dashboard and go to **Workers AI** (or open your account home / **Workers & Pages** overview to find your **Account ID**).
2. Select **Use REST API**, then **Create a Workers AI API Token**. Review the prefilled details, select **Create API Token**, and copy the token. Copy your **Account ID** from **Get Account ID** in the same modal.
   If you create a custom token instead under **My Profile** → **API Tokens** → **Create Token**, grant **Account** › **Workers AI** › **Read** and **Edit** permissions.
3. Write `~/.config/superorchestrator/cloudflare.env` with both keys (never commit or share real tokens):
   ```sh
   CLOUDFLARE_ACCOUNT_ID=your_account_id
   CLOUDFLARE_API_TOKEN=your_api_token
   ```
4. Restrict the file permissions:
   ```sh
   chmod 600 ~/.config/superorchestrator/cloudflare.env
   ```
5. Verify the setup:
   ```sh
   superorchestrator doctor
   superorchestrator route --explain fix a typo
   ```

### Find a System One model

- [Clef](https://developers.cloudflare.com/workers-ai/models/clef/) and [Clef-flash](https://developers.cloudflare.com/workers-ai/models/clef-flash/) on Cloudflare Workers AI, and on Hugging Face ([`Cloudflare/clef`](https://huggingface.co/Cloudflare/clef), [`Cloudflare/clef-flash`](https://huggingface.co/Cloudflare/clef-flash)).
- [Jev](https://openrouter.ai/typesafe/jev-1.14) on OpenRouter.
- [Workers AI Decision Models](https://developers.cloudflare.com/workers-ai/concepts/decision-models/) concept page.
- [awesome-system-one](https://github.com/andyrewlee/awesome-system-one) — curated list of System One (decision) models, runtimes and tools.
- Self-hosting open weights with Ollama, llama.cpp or vLLM: set `router.clef.endpoint` to your local server URL; the server must speak the same request/response shape.

## Jev key setup

Jev is a routing model on OpenRouter. It is optional. Without a key the heuristic routes.

Set the key with an environment variable. The default name is `OPENROUTER_API_KEY`:

```sh
export OPENROUTER_API_KEY=sk-or-...
```

Or keep it in a dotenv file and point the config at it:

```sh
superorchestrator config set router.jev.key_file '~/.config/jev/.env'
```

The file holds a line such as `OPENROUTER_API_KEY=sk-or-...`. To use another variable name, set `router.jev.key_env`. The environment wins over the file. The supervisor needs the variable in its own environment, so set it before the supervisor starts, or use the file. The web UI shows where the key comes from, never its value.

Other keys: `router.jev.endpoint` and `router.jev.timeout` (default `20s`, for the primary and the fallback together; with a fallback the primary gets 3/5 of it).

### The decider model

Jev's default model is `typesafe/jev-1.14`, a paid OpenRouter Decisions model. The fallback, `router.jev.fallback_model` (default `typesafe/jev-1.13`), is tried automatically when the primary model cannot be reached: a transport error, a timeout, HTTP 429 or 5xx, or HTTP 400/404 for a missing model. A 429, 5xx or refused connection is retried once first; a timeout is not retried, because it uses up the time left for that model. A rejected answer is never sent to the fallback, and neither is a refused key. Other 4xx responses, invalid bodies and a disallowed endpoint go to the heuristic.

Both settings take any OpenRouter model id. Precedence is environment, then `config.toml`, then the default; an empty value counts as unset.

```sh
# one run of the shell
export SUPERORCHESTRATOR_ROUTER_MODEL='~typesafe/jev-latest'
export SUPERORCHESTRATOR_ROUTER_FALLBACK_MODEL=none      # no fallback
# or persistently
superorchestrator config set router.jev.model '~typesafe/jev-latest'
```

`route --explain`, `doctor` and `route eval` show the models in effect and where each came from (`env`, `config` or `default`). The environment is read by the supervisor, so set it before the supervisor starts.

### OpenRouter workspace classifier

OpenRouter Custom Classifiers add tags to completed generations for usage reporting. An OpenRouter workspace admin can create a classifier under the workspace's **Classifiers** page. For Superorchestrator reporting, start from **Agent complexity** or build a classifier with a single `task_family` dimension. Set the instruction to classify the primary deliverable in the latest task. Use the following categories for the `task_family` dimension. [OpenRouter Custom Classifiers](https://openrouter.ai/docs/guides/features/classifiers)

| Value | Primary deliverable | Example |
|---|---|---|
| `code_implementation` | Implement or refactor code | Add CSV export to a report |
| `code_review` | Evaluate an existing change and report findings | Review a proposed parser change |
| `debugging` | Diagnose a failure or fix a defect | Find why a queued worker never starts |
| `documentation` | Write or edit technical documentation | Document account configuration |
| `research` | Gather evidence or compare options | Compare provider pricing |
| `planning` | Design a technical approach or implementation plan | Plan a database migration |
| `ui_design` | Design or polish a user interface or visual interaction | Improve an agent graph's readability |
| `other` | Work outside the listed categories | Organize project labels |

Choose a structured-output model available in the dashboard and a sampling rate. Start with 10% in a test workspace, save the classifier, and verify tags on representative generations in **Logs**. The classifier can see a serialized version of the generation prompt, including tool names and prior tool results. Classification happens after the generation finishes. The router uses the synchronous [Decisions API](https://openrouter.ai/docs/guides/features/decisions) at dispatch. Workspace tags cover only supported generations that actually pass through that OpenRouter workspace.

### Classification cost estimates

The following estimates use OpenRouter list prices checked on November 23, 2026. They exclude platform fees and the cost of the generation being classified. Actual cost depends on the model and billed input and output tokens, including the taxonomy and serialized context. OpenRouter bills workspace classification against the administrative user who configured it. [OpenRouter pricing](https://openrouter.ai/pricing) · [Classifier billing](https://openrouter.ai/docs/guides/features/classifiers#billing)

| Use | Model | Input / output per million tokens | Assumption | Cost per 10,000 eligible requests |
|---|---|---:|---|---:|
| Live routing, current default | [Jev 1.14](https://openrouter.ai/typesafe/jev-1.14) | $0.042 / $0 | 1,000 input tokens per decision | $0.42 |
| Live routing, evaluation candidate | [Liquid d1.2](https://openrouter.ai/liquid/d1.2) | $0.020 / $0 | 1,000 input tokens per decision | $0.20 |
| Workspace reporting, full sampling | [Gemini 3.1 Flash Lite](https://openrouter.ai/google/gemini-3.1-flash-lite/pricing) | $0.25 / $1.50 | 1,000 input and 50 output tokens per classification | $3.25 |
| Workspace reporting, 10% sampling | [Gemini 3.1 Flash Lite](https://openrouter.ai/google/gemini-3.1-flash-lite/pricing) | $0.25 / $1.50 | Same prompt and output, 1,000 classifications | $0.325 |

An extra 200 billed input tokens to describe and ask for the task family would cost about $0.084 per 10,000 decisions at the Jev 1.14 rate. The family question shares the complexity request. Compare accuracy on your own review, debugging, and design tasks before switching the decisions model.

In a live smoke test, both models matched the expected family and returned a complexity score for all eight synthetic examples, one per family. OpenRouter reported 4,394 billed input tokens and $0.000185 for Jev 1.14, and 1,564 billed input tokens and $0.000031 for Liquid d1.2. Those costs scale to about $0.23 and $0.04 per 10,000 requests of the same shape. The sample checks the schema and measures cost on short prompts. Evaluate classification and complexity on representative traffic before changing models.

### When the decider cannot be reached

If a key is set but no model can be reached (after the fallback), `route` fails instead of quietly routing by heuristic. The error names the models, the HTTP status or cause, and the next step (check the key, the model id or the network, or choose another model). `route` exits non-zero, the MCP `route` tool returns an error, `spawn_agent` with `harness: auto` spawns nothing, `POST /api/v1/route` returns 502, and `route eval` counts an error. This applies to explicit requests only. A failover, or the re-routing of a queued run, never fails a run because the decider is down: it routes with the heuristic, records `decider unreachable: <models>` as the decision's fallback reason, logs a warning, and asks the decider only once for that recovery. To degrade to the heuristic instead, set `router.jev.on_unreachable = "heuristic"`. With no key at all, routing always uses the heuristic and records why.

## Failover

When a run fails with a quota, rate-limit or auth error, that account (and pool) is marked exhausted until its reset time. With no reset time, it is marked for `usage.default_cooldown` (5 hours). The run then restarts on the next account of the same model, or on the next eligible model. The run keeps its id. The timeline shows each attempt. Other non-zero exits are not retried.

To test it by hand, flag an account: `superorchestrator account flag codex-acc1 --hours 1`. The router skips it.

## Effort values

The effort of a ref is checked when the config loads, against the list in [Models and levels](#models-and-levels). `opencode` passes its variant on to the provider without checking it.

`thinking` is a special value for agy. Some agy models are the thinking variant themselves (`claude-sonnet-4-6` is "Claude Sonnet 4.6 (Thinking)"), so there is no effort to pass. `agy/claude-sonnet-4-6/thinking` tells the router to rank the model with the top effort tier, and the agy driver launches without `--effort`. The agy thinking-variant models (`claude-sonnet-4-6`, `claude-opus-4-6-thinking`) take no `--effort`, so a ref with a real effort on one of them is rejected when the config loads, and `spawn_agent` refuses that pairing with `INVALID_PARAMS` before creating a worktree. Leave the effort out or use `thinking`.

`models.toml` lists known models per harness, with tier, efforts, pool and cost. A default ships in the binary. `superorchestrator models refresh` collects models from the harness CLIs and models.dev, and reports listed models that the catalog does not know and catalog models that no level lists. When an enabled Claude account exists, refresh also adds the documented Claude models `claude-opus-5-5`, `claude-sonnet-5-5`, `claude-haiku-5-5` and `claude-fable-5-1`. Catalog models that no level lists are reported as unassigned; they are discoverable, but are not routable until listed on a level. `superorchestrator models list` prints them. The catalog is for discovery and validation. It never edits your config.

## Evaluating the router

```sh
superorchestrator route eval --require-live --min-accuracy 0.8
```

`route eval` replays labelled cases and reports accuracy, complexity accuracy, eligible-model compliance, fallback count, source counts, p50 and p95 latency, and total cost. Reports never include task text or credentials. English and Vietnamese cases ship in the binary.

- `--cases FILE` uses your cases instead. The file is JSON Lines, or one JSON array. Each case has `id`, `task` and `expected_choices`, which are model refs, plus `expected_complexity`, an inclusive `[min, max]` range on the 0-100 anchor scale (trivial `[0, 12]`, simple `[13, 37]`, moderate `[38, 62]`, complex `[63, 87]`, expert `[88, 100]`). Every bundled and held-out case has one. A `role` key is ignored.
- `--require-live` requires a Jev key and a live Jev score for every case, including cases with only one eligible model.
- `--min-accuracy X` (0 to 1) fails when accuracy is lower.
- `--min-complexity-accuracy X` (0 to 1) fails when complexity accuracy is lower, or when no case has both a range and a score.

The text report lists each case with its model ref, source, complexity (`CX`) and `LEVEL`. Complexity accuracy is the share of cases, among those with an `expected_complexity` and a score, whose score is inside the range. It measures the decider and the anchors on their own, before any level mapping, so a low accuracy with a high complexity accuracy points at your levels. The JSON report adds `complexity`, `level` and `complexity_ok` to every case and `complexity_accuracy` to the summary.

The command exits non-zero when a check fails.

Accuracy depends on your levels. A case passes when the router picks one of its `expected_choices`, and the pick comes from the level the task's complexity falls in, then the order of that level's models. A case that misses may mean its complexity landed in the wrong level, or that a level lists the wrong models, rather than that the decider is wrong. Check the level and the complexity in `route --explain` before you change the decider or `router.instruction`. Tune `router.policy.min_confidence` from live results.

The decider reads the task text, the agent profile name and `router.instruction`. It does not read model descriptions, because models no longer have them.

## Defaults

`defaults.harness`, `defaults.model` and `defaults.effort` apply when a spawn names none of them. Order of precedence: call argument, agent file, `defaults`, router. A `defaults.model` may be a model ref, under the same rules as [Pinning a model](#pinning-a-model).
