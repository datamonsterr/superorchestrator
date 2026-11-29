# Orca command bridge

Goal: use superorchestrator routing and existing account profiles to start and
control workers owned by the already-running headless Orca host. Keep the native
superorchestrator structured drivers unchanged (SPEC section 1 excludes PTY
drivers). Prefer a small CLI bridge plus a portable global skill; a UI plugin is
optional future work because the plugin host API lacks orchestration lifecycle
methods exposed by the CLI.

## Task 1: durable local bridge, skill, and documentation

Implement an installable Python 3.11+ standard-library command `so-orca` under
`integrations/orca/`, with `start`, `show`, `read`, `stop`, `list`, and `doctor`.
Use `superorchestrator --json route` for model/account selection, then Orca's
supported local CLI for terminal creation and supervised worker attachment.
Map accounts to explicit argv arrays in a host-local JSON configuration: reuse
signed-in launchers, never copy credentials or mutate Orca's selected accounts,
agent defaults, permission settings, or services. Require an exact existing
workspace selector and a spec file. Pass the spec through `--spec-file`, never
interpolate it into shell commands. Quote configured launch argv with shlex.
Always pin Orca commands to `--environment local`.

Persist an ID, route, chosen account, terminal and dispatch receipts, and errors
in private local state before/after side effects. Require an explicit stable
start ID; identical retries reuse their record, and changed arguments with the
same ID fail. Persist ambiguous operations and never blindly launch a duplicate.
Provide enough recovery information for an operator to reconcile unknown starts.
Account caps must be enforced atomically across concurrent bridge processes;
uncertain/live starts reserve slots until Orca confirms settlement. Only use
eligible ranked accounts returned by routing and mapped by local configuration.
Do not represent bridge jobs as native superorchestrator runs or claim that
bridge caps reserve slots in its separate supervisor. Document that boundary.

Use supported worker-show/read/stop commands with exact handles. Do not use
terminal input to steer supervised workers or close unrelated terminals. Keep
the CLI bounded and do not hide failed/outcome_unknown receipts behind exit 0.
The global skill must explain the split of ownership, model selection (GPT-6.2
for Codex, Gemini 4 Hydrogen Low/Medium for agy), commands, stable IDs, recovery,
and the current local-host limitation. Installation must be explicit and scoped
to this bridge and skill, preserving existing configurations.

Acceptance: stdlib unit/integration tests with fake external executables cover
real subprocess argv, multiline/hostile prompt quoting, route/model/account
mapping, concurrent account caps, persisted restart/idempotency, changed-ID
refusal, nonzero and ambiguous launch recovery, settlement and stop semantics.
Run `python3 -m unittest discover -s integrations/orca/tests -v`, command help,
and syntax checks. Main session installs and performs live Orca tests including
authenticated inference, completion/readback, concurrent different accounts,
and exact-worker stop. Run cargo test --workspace once before reporting.

Out of scope: plugin UI, remote account routing, native driver replacement,
credential import/login flows, modification of account launchers, migrations of
existing run databases, automatic failover/retry of uncertain starts, and shared
native/bridge cap guarantees. Do not change default model catalogs or historical
examples across the Rust workspace for this task.

Review: implementer at review gate, independent spec review then quality review,
merge into feature branch, and final branch review before live installation.

## Task 1 final revision — native MCP from an Orca coordinator

This revision supersedes Task 1's external-terminal launcher, separate account-cap store and plugin alternatives. Orca hosts the coordinator chat or terminal. The coordinator calls existing superorchestrator MCP tools. Superorchestrator owns delegated Runs, their signed-in account selection, concurrency, cancellation, reviews and results. The user does not require a separate Orca tab for each delegate.

Orca 1.4.282 records a pre-created terminal attached with `worker-start --terminal` as external custody. Its guarded stop cannot close that process. The running headless host also reports that the Orca plugin service is unavailable. Neither approach meets the lifecycle requirement on this host. Native MCP already provides the required lifecycle.

### Deliverables and acceptance

- Add the optional Python 3.11+ stdlib `so-orca` helper, global skill, scoped installer and integration guide under `integrations/orca/`. Launch a coordinator in an exact local workspace via `orca agent launch`. Preserve a private spec snapshot and stable launch receipt, reject changed requests, and replay only an explicitly supplied Orca operation ID from that receipt.
- Provide `show`, `read`, `stop` and `list` for native superorchestrator Runs and a read-only `doctor` for Orca reachability, native signed accounts, active routing choices and the coordinator's registered MCP profile. Document sharing the explicit superorchestrator configuration path and runtime endpoint for isolated provider homes.
- Verify with `python3 -m unittest discover -s integrations/orca/tests -v`, command help, syntax checks, and `cargo test --workspace`. Review the feature branch before installing. The main session handles live host validation and user installation.

The main session verified Codex GPT-6.2 in Orca delegating to Antigravity Gemini 4 Hydrogen Low on `agy-3` (Run `01a228ba-88b2-765a-a19d-e39ba93f6e0c`), two concurrent delegates on `agy-4` and `agy-2` with exact cancellation of one while the other completed, and Orca Claude delegating to `codex-worker` with GPT-6.2 (Run `01a228bc-b47d-77d5-9845-51c5f2896dc2`). The isolated Antigravity coordinator also reached the shared MCP endpoint. No Orca lifecycle plugin, account launcher edits, Quick Commands or native driver changes are part of this delivery.

### Spec review clarification

Native superorchestrator CLI diagnostics and Run inspection may refresh usage and SQLite caches, reconcile stale session status, or start the existing per-user supervisor on demand. These inherited operations are part of the integration. The helper leaves provider settings, credentials, and service configuration under operator control. Deployment as a persistent service is a separate main-session task after active Runs finish.

Receipt reads and duplicate requests require the private spec snapshot and verify its digest. An explicit Orca replay requires a fresh, matching runtime identity from the original workspace preflight. A restart or unverifiable runtime requires manual reconciliation. Doctor checks provider-qualified GPT-6.1 choices across harnesses and recognizes a direct MCP profile entry pointing to the helper's actual superorchestrator executable. The installer refuses a symlink or non-directory at the skill destination.
