#!/usr/bin/env bash
set -euo pipefail

die() { printf 'orca-hooks: %s\n' "$*" >&2; exit 1; }
canon_dir() { (cd -P -- "$1" 2>/dev/null && pwd -P); }
abs_path() { case "$2" in /*) printf '%s\n' "$2" ;; *) printf '%s/%s\n' "$1" "$2" ;; esac; }

action="${1:?usage: orca-hooks.sh setup|archive}"
case "$action" in
  setup|archive) ;;
  *) echo "usage: $0 setup|archive" >&2; exit 2 ;;
esac

workspace_raw="${ORCA_WORKTREE_PATH:?ORCA_WORKTREE_PATH is required}"
root_raw="${ORCA_ROOT_PATH:?ORCA_ROOT_PATH is required}"

[ ! -L "$workspace_raw" ] || die "refusing symlink worktree: $workspace_raw"
[ -d "$workspace_raw" ] || die "missing worktree: $workspace_raw"
[ -d "$root_raw" ] || die "missing root: $root_raw"

workspace="$(canon_dir "$workspace_raw")" || die "invalid worktree: $workspace_raw"
root="$(canon_dir "$root_raw")" || die "invalid root: $root_raw"
[ "$workspace" != "/" ] && [ "$workspace" != "$root" ] || die "refusing main or root path: $workspace"
case "$root/" in
  "$workspace/"*) die "refusing ancestor of root: $workspace" ;;
esac

[ -f "$workspace/.git" ] && [ ! -d "$workspace/.git" ] && [ ! -L "$workspace/.git" ] || \
  die "not a linked git worktree: $workspace"

ws_top="$(git -C "$workspace" rev-parse --show-toplevel 2>/dev/null || true)"
[ -n "$ws_top" ] && [ "$(canon_dir "$ws_top")" = "$workspace" ] || die "not a worktree root: $workspace"

git_dir="$(git -C "$workspace" rev-parse --absolute-git-dir 2>/dev/null || true)"
common_raw="$(git -C "$workspace" rev-parse --git-common-dir 2>/dev/null || true)"
[ -n "$git_dir" ] && [ -n "$common_raw" ] || die "missing git metadata: $workspace"
git_dir="$(canon_dir "$git_dir")" || die "invalid git-dir: $git_dir"
common_dir="$(canon_dir "$(abs_path "$workspace" "$common_raw")")" || die "invalid git-common-dir: $common_raw"

[ "$git_dir" != "$common_dir" ] || die "refusing main worktree: $workspace"
case "$git_dir" in
  "$common_dir"/worktrees/*) ;;
  *) die "git-dir is not under common worktrees dir: $git_dir" ;;
esac

[ -f "$git_dir/gitdir" ] && [ ! -L "$git_dir/gitdir" ] || die "missing worktree backlink: $git_dir/gitdir"
back="$(abs_path "$git_dir" "$(cat "$git_dir/gitdir")")"
[ "$(canon_dir "$(dirname "$back")")" = "$workspace" ] && [ "$(basename "$back")" = ".git" ] || \
  die "worktree backlink mismatch: $back"

root_top="$(git -C "$root" rev-parse --show-toplevel 2>/dev/null || true)"
root_common_raw="$(git -C "$root" rev-parse --git-common-dir 2>/dev/null || true)"
[ -n "$root_top" ] && [ "$(canon_dir "$root_top")" = "$root" ] || die "root is not a repo root: $root"
[ -n "$root_common_raw" ] && [ "$(canon_dir "$(abs_path "$root" "$root_common_raw")")" = "$common_dir" ] || \
  die "worktree does not belong to root repo: $workspace"

target_dir="$git_dir/orca-cargo-target"

case "$action" in
  setup)
    cd "$workspace"

    rel_ws=""
    case "$workspace/" in
      "$root/"*) rel_ws="${workspace#"$root"/}" ;;
    esac

    while IFS= read -r -d '' file; do
      if [ -n "$rel_ws" ]; then
        case "$file" in
          "./$rel_ws"|"./$rel_ws"/*) continue ;;
        esac
      fi
      if ! (cd "$root" && git ls-files --error-unmatch -- "$file" >/dev/null 2>&1) && [ ! -e "$file" ] && [ ! -L "$file" ]; then
        mkdir -p "$(dirname "$file")"
        cp -p "$root/$file" "$file"
        echo "env: copied $file"
      fi
    done < <(cd "$root" && find . -type d \( -name .git -o -name node_modules -o -name target -o -name dist \) -prune -o -type f \( -name .env -o -name '.env.*' -o -name .dev.vars \) ! -name '*.example' -print0)

    if [ ! -e .env ] && [ ! -L .env ] && [ -f .env.example ]; then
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

    if git ls-files --error-unmatch -- .cargo/config.toml >/dev/null 2>&1; then
      echo 'cargo: kept tracked .cargo/config.toml'
    elif [ -e .cargo/config.toml ] || [ -L .cargo/config.toml ]; then
      echo 'cargo: kept existing untracked .cargo/config.toml'
    elif [ -L .cargo ] || { [ -e .cargo ] && [ ! -d .cargo ]; }; then
      die "unsafe .cargo path in workspace: $workspace/.cargo"
    else
      mkdir -p .cargo "$target_dir"
      escaped_target="${target_dir//\\/\\\\}"
      escaped_target="${escaped_target//\"/\\\"}"
      printf '[build]\ntarget-dir = "%s"\nincremental = false\n' "$escaped_target" > .cargo/config.toml
      exclude="$(git rev-parse --git-path info/exclude)"
      mkdir -p "$(dirname "$exclude")"
      grep -qxF '/.cargo/config.toml' "$exclude" 2>/dev/null || printf '/.cargo/config.toml\n' >> "$exclude"
      echo "cargo: configured isolated target at $target_dir"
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
    cd "$workspace"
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
      [ -d "$proc" ] || continue
      pid="${proc##*/}"
      [ -z "${skip[$pid]:-}" ] || continue
      cwd="$(readlink -f "$proc/cwd" 2>/dev/null || true)"
      case "$cwd" in
        "$workspace"|"$workspace"/*) kill -TERM "$pid" 2>/dev/null || true ;;
      esac
    done
    echo 'processes: stopped workspace processes'

    if [ -d "$target_dir" ] && [ ! -L "$target_dir" ]; then
      rm -rf -- "$target_dir"
      echo "cargo: removed $target_dir"
    fi
    ;;
esac
