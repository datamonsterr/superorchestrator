# Contributing

Thanks for helping improve SO.

## Development setup

Install the Rust toolchain in [rust-toolchain.toml](rust-toolchain.toml), Node 24 (see [web/.nvmrc](web/.nvmrc)), and `pnpm`.

Enable the git hooks once:

```sh
scripts/setup-hooks.sh
```

Orca workspaces run `orca.yaml` setup to install web dependencies and isolate the Cargo target; archiving removes its target and stops its workspace processes. Env files are copied from the main checkout when available.

Build and test the workspace and web UI:

```sh
pnpm -C web install --frozen-lockfile
pnpm -C web build
cargo build --workspace
cargo test --workspace
```

Run the full local gate (Rust formatting, Clippy, Rust tests, web lint/typecheck/test/build, and README checks) before pushing:

```sh
scripts/check.sh
```

Use `scripts/check.sh --rust-only` or `scripts/check.sh --web-only` to narrow the run while iterating.

## Pull requests and branches

- Work on a dedicated branch, never directly on `main`.
- Run `scripts/check.sh` locally and confirm it passes before pushing.
- Open pull requests as drafts first (`gh pr create --draft`), then mark them ready once checks pass and the change is complete.

## Commit messages

Use [Conventional Commits](https://www.conventionalcommits.org/) (`type(scope): summary`), matching the repository history:

- `feat(router): ...`
- `fix(so-router): ...`
- `refactor(router): ...`
- `test(supervisor): ...`
- `docs(plans): ...`
- `chore(deps): ...`

See [SPEC.md](SPEC.md) for architecture and [CONTEXT.md](CONTEXT.md) for terminology.
