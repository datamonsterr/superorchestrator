# Epic #89 evidence: context tools before and after

Measured 2026-12-02 on the live supervisor, account `agy-3`, model `agy/gemini-4-hydrogen-low`, cwd a detached worktree at `e7e7ef1`, `isolation: none`. "Before" is the account as it was; "after" is the same account after `superorchestrator account tools agy-3 --apply` (tokimi `112a0ac`). The account was restored to its original config afterwards.

Figures come from `scripts/measure-context.py <run dir>...`, which reads per-request usage from the run transcript:

- **first prompt**: input + cache-read tokens of the first model request (the fixed prompt: system prompt, tools, rules, injected skills, task).
- **tool output**: context growth between requests minus the previous request's visible output, summed over the run; that is, what tool results added to the context.

| task | first prompt before | after | tool output before | after |
|---|---|---|---|---|
| 1. `git log --stat -30`, name the top 3 crates | 11,820 | 11,809 | 3,868 | 4,072 |
| 2. find every `build_launch(` call site | 11,808 | 11,776 | 4,772 | 2,161 |
| 3. list public fns in two files | 11,833 | 11,823 | 5,908 | 5,896 |
| 4. run `cargo test -p so-core`, report counts | 11,813 | 11,787 | 2,359 | **253** |

Runs: before `01a23293-2717`, `01a23293-8d90`, `01a23293-948c`, `01a232c6-2147`; after `01a232aa-3c78`, `01a232aa-43ef`, `01a232aa-4b4e`, `01a232c9-68e9`. All 8 answers were correct and matched between before and after.

## Reading

- **Tool output**: tokimi's agy hook wraps test, build and install commands. On the test run it cut the tool output by 89% (2,359 to 253 tokens) with the same answer. Search, listing, `git log` and file reads pass through untouched by design (tasks 1 and 3 are equal within noise). Task 2's drop is run-to-run variance in how the model searched, not tokimi.
- **Fixed prompt**: unchanged (about 11.8k tokens). For agy, tokimi adds no rule text (it has no global rule location for agy), and OtherSkill injected nothing in either state: its live skill selection fails machine-wide with `openrouter_http_404` for the configured model `inception/mercury-decide:free` (`otherskill doctor --live`). `agy-3` already had an OtherSkill hook before this epic, so its "before" included the same no-op hook.

## Not measured

- **codex**: the only codex account (`codex-worker`) is out of weekly quota until 2026-12-05.
- **claude**: Claude accounts are reserved for orchestrators and are not used for child runs on this machine.
- **opencode**: no opencode account is configured here.

The writers for these harnesses are covered by unit tests (`cargo test -p so-accounts tooling`), and `account tools --apply` was checked against a copied account home (idempotent, second apply changes no file).
