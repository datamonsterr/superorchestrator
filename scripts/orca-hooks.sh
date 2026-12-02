#!/usr/bin/env bash
set -euo pipefail

action="${1:?usage: orca-hooks.sh setup|archive}"
workspace="${ORCA_WORKTREE_PATH:?ORCA_WORKTREE_PATH is required}"
root="${ORCA_ROOT_PATH:?ORCA_ROOT_PATH is required}"
name="$(printf '%s' "${ORCA_WORKSPACE_NAME:?ORCA_WORKSPACE_NAME is required}" | sed 's/[^A-Za-z0-9_.-]/_/g')"
target_dir="${HOME:?HOME is required}/.cache/cargo-target/wt/$name"

case "$action" in
  setup)
    cd "$workspace"

    while IFS= read -r -d '' file; do
      if ! (cd "$root" && git ls-files --error-unmatch -- "$file" >/dev/null 2>&1) && [ ! -e "$file" ]; then
        mkdir -p "$(dirname "$file")"
        cp -p "$root/$file" "$file"
        echo "env: copied $file"
      fi
    done < <(cd "$root" && find . -type d \( -name .git -o -name node_modules -o -name target -o -name dist \) -prune -o -type f \( -name .env -o -name '.env.*' -o -name .dev.vars \) ! -name '*.example' -print0)

    if [ ! -e .env ] && [ -f .env.example ]; then
      cp -p .env.example .env
      echo 'env: copied .env.example to .env'
    fi

    if [ -f mise.toml ] || [ -f .mise.toml ] || [ -f .tool-versions ]; then
      if command -v mise >/dev/null 2>&1; then
        config="$(for file in mise.toml .mise.toml .tool-versions; do [ ! -f "$file" ] || { printf '%s\n' "$file"; break; }; done)"
        mise trust --quiet "$config"
        echo "mise: trusted $config"
        mise install --quiet
        echo 'mise: installed tool versions'
      else
        echo 'mise: skipped (not installed)'
      fi
    fi

    mkdir -p .cargo "$(dirname "$target_dir")"
    if ! git ls-files --error-unmatch -- .cargo/config.toml >/dev/null 2>&1; then
      printf '[build]\ntarget-dir = "%s"\nincremental = false\n' "$target_dir" > .cargo/config.toml
      exclude="$(git rev-parse --git-path info/exclude)"
      grep -qxF '/.cargo/config.toml' "$exclude" 2>/dev/null || printf '/.cargo/config.toml\n' >> "$exclude"
      echo "cargo: configured isolated target at $target_dir"
    else
      echo 'cargo: kept tracked .cargo/config.toml'
    fi

    if [ -f web/pnpm-lock.yaml ]; then
      if command -v pnpm >/dev/null 2>&1; then
        pnpm -C web install --frozen-lockfile --prefer-offline
        echo 'pnpm: installed web dependencies'
      else
        echo 'pnpm: skipped (not installed)'
      fi
    fi
    if [ -f uv.lock ]; then
      if command -v uv >/dev/null 2>&1; then
        uv sync --frozen
        echo 'uv: synced dependencies'
      else
        echo 'uv: skipped (not installed)'
      fi
    fi
    ;;
  archive)
    cd "$workspace" || true
    if [ -f mise.toml ] || [ -f .mise.toml ] || [ -f .tool-versions ]; then
      if command -v mise >/dev/null 2>&1; then
        for file in mise.toml .mise.toml .tool-versions; do
          [ ! -f "$file" ] || mise trust --untrust --quiet "$file" || true
        done
        echo 'mise: untrusted workspace configs'
      fi
    fi

    # Skip this script and every process that launched it; stop only other
    # processes whose current directory is this worktree.
    declare -A skip=()
    pid="$$"
    while [ "$pid" -gt 1 ] 2>/dev/null; do
      skip["$pid"]=1
      pid="$(awk '{print $4}' "/proc/$pid/stat" 2>/dev/null || printf '1')"
    done
    for proc in /proc/[0-9]*; do
      pid="${proc##*/}"
      [ -z "${skip[$pid]:-}" ] || continue
      cwd="$(readlink -f "$proc/cwd" 2>/dev/null || true)"
      case "$cwd" in
        "$workspace"|"$workspace"/*) kill -TERM "$pid" 2>/dev/null || true ;;
      esac
    done
    echo 'processes: stopped workspace processes'

    rm -rf -- "$target_dir" || true
    echo "cargo: removed $target_dir"
    ;;
  *)
    echo "usage: $0 setup|archive" >&2
    exit 2
    ;;
esac
