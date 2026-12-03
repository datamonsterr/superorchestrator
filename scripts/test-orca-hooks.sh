#!/usr/bin/env bash
# Focused build-free fixtures for scripts/orca-hooks.sh and orca.yaml.
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
hook="$repo_root/scripts/orca-hooks.sh"

work="$(mktemp -d "${TMPDIR:-/tmp}/so-orca-hooks-test.XXXXXX")"
trap 'rm -rf "$work"' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

fail() { printf 'test-orca-hooks: FAIL: %s\n' "$*" >&2; exit 1; }
assert_eq() { [ "$1" = "$2" ] || fail "$3 (expected '$1', got '$2')"; }

stub_bin="$work/bin"
mkdir -p "$stub_bin"
printf '#!/usr/bin/env bash\necho "docker must not be called" >&2\nexit 99\n' > "$stub_bin/docker"
chmod +x "$stub_bin/docker"
export PATH="$stub_bin:$PATH"

fake_home="$work/home"
mkdir -p "$fake_home/.config"
export HOME="$fake_home" XDG_CONFIG_HOME="$fake_home/.config" GIT_CONFIG_GLOBAL="$fake_home/.gitconfig"

git_init_repo() {
  local dir="$1"
  mkdir -p "$dir"
  git -C "$dir" init -q
  git -C "$dir" config user.email "test@example.com"
  git -C "$dir" config user.name "Test User"
  printf 'hello\n' > "$dir/README.md"
  git -C "$dir" add README.md
  git -C "$dir" commit -q -m "init"
}

run_hook() {
  ORCA_WORKTREE_PATH="$2" ORCA_ROOT_PATH="$3" ORCA_WORKSPACE_NAME="$4" bash "$hook" "$1"
}

assert_refused() {
  local out
  if out="$(run_hook "$1" "$2" "$3" "$4" 2>&1)"; then
    fail "$5: expected refusal, got: $out"
  fi
}

extract_target_dir() {
  sed -n 's/^target-dir = "\(.*\)"$/\1/p' "$1/.cargo/config.toml"
}

# 1. Setup, idempotency, and archive inside linked git admin dir.
proj_a="$work/projA"
git_init_repo "$proj_a"
printf 'SECRET=1\n' > "$proj_a/.env"

wt_a1="$work/wt-a1"
git -C "$proj_a" worktree add -q -b feat-a1 "$wt_a1"
git_dir_a1="$(cd -P -- "$(git -C "$wt_a1" rev-parse --absolute-git-dir)" && pwd -P)"

run_hook setup "$wt_a1" "$proj_a" "feat-a1" >/dev/null
[ -f "$wt_a1/.env" ] || fail "env not copied"
target_a1="$(extract_target_dir "$wt_a1")"
assert_eq "$git_dir_a1/orca-cargo-target" "$target_a1" "target-dir must live in git admin dir"
[ -d "$target_a1" ] || fail "target_a1 directory not created"

run_hook setup "$wt_a1" "$proj_a" "feat-a1" >/dev/null
assert_eq "$target_a1" "$(extract_target_dir "$wt_a1")" "re-setup should keep config"
assert_eq "1" "$(grep -cxF '/.cargo/config.toml' "$(git -C "$wt_a1" rev-parse --git-path info/exclude)")" "duplicate exclude"

run_hook archive "$wt_a1" "$proj_a" "feat-a1" >/dev/null
[ ! -e "$target_a1" ] || fail "archive should remove $target_a1"

# 2. Git worktree remove cleans nested cache even without archive hook.
wt_gitrm="$work/wt-gitrm"
git -C "$proj_a" worktree add -q -b feat-gitrm "$wt_gitrm"
git_dir_gitrm="$(cd -P -- "$(git -C "$wt_gitrm" rev-parse --absolute-git-dir)" && pwd -P)"
run_hook setup "$wt_gitrm" "$proj_a" ".." >/dev/null
target_gitrm="$(extract_target_dir "$wt_gitrm")"
assert_eq "$git_dir_gitrm/orca-cargo-target" "$target_gitrm" "dot workspace name must still isolate in git admin dir"
printf 'artifact\n' > "$target_gitrm/stamp"
git -C "$proj_a" worktree remove --force "$wt_gitrm"
[ ! -e "$git_dir_gitrm" ] || fail "git worktree remove should delete git admin dir and nested cache"

# 3. Colliding names and cross-repo worktrees do not collide or touch legacy caches.
legacy_cache="$fake_home/.cache/cargo-target/wt/feat_foo"
mkdir -p "$legacy_cache"
wt_slash="$work/wt-slash"
wt_under="$work/wt-under"
git -C "$proj_a" worktree add -q -b feat/foo "$wt_slash"
git -C "$proj_a" worktree add -q -b feat_foo "$wt_under"

proj_b="$work/projB"
git_init_repo "$proj_b"
wt_b="$work/wt-b"
git -C "$proj_b" worktree add -q -b feat/foo "$wt_b"

run_hook setup "$wt_slash" "$proj_a" "feat/foo" >/dev/null
run_hook setup "$wt_under" "$proj_a" "feat_foo" >/dev/null
run_hook setup "$wt_b" "$proj_b" "feat/foo" >/dev/null

t_slash="$(extract_target_dir "$wt_slash")"
t_under="$(extract_target_dir "$wt_under")"
t_b="$(extract_target_dir "$wt_b")"
[ "$t_slash" != "$t_under" ] && [ "$t_slash" != "$t_b" ] || fail "targets collided"

run_hook archive "$wt_slash" "$proj_a" "feat/foo" >/dev/null
[ ! -e "$t_slash" ] || fail "t_slash should be removed"
[ -d "$t_under" ] && [ -d "$t_b" ] || fail "sibling targets removed"
[ -d "$legacy_cache" ] || fail "legacy unowned cache must be preserved"

# 4. Preserve untracked custom and tracked .cargo/config.toml.
wt_custom="$work/wt-custom"
git -C "$proj_a" worktree add -q -b custom-cfg "$wt_custom"
custom_target="$work/custom-target"
mkdir -p "$wt_custom/.cargo" "$custom_target"
printf '[build]\ntarget-dir = "%s"\n' "$custom_target" > "$wt_custom/.cargo/config.toml"
custom_before="$(cat "$wt_custom/.cargo/config.toml")"
run_hook setup "$wt_custom" "$proj_a" "custom-cfg" >/dev/null
assert_eq "$custom_before" "$(cat "$wt_custom/.cargo/config.toml")" "untracked custom config overwritten"
run_hook archive "$wt_custom" "$proj_a" "custom-cfg" >/dev/null
[ -d "$custom_target" ] || fail "custom target deleted"

mkdir -p "$proj_b/.cargo"
printf '[build]\ntarget-dir = "%s"\n' "$custom_target" > "$proj_b/.cargo/config.toml"
git -C "$proj_b" add -f .cargo/config.toml
git -C "$proj_b" commit -q -m "track cargo config"
wt_tracked="$work/wt-tracked"
git -C "$proj_b" worktree add -q -b tracked-cfg "$wt_tracked"
tracked_before="$(cat "$wt_tracked/.cargo/config.toml")"
run_hook setup "$wt_tracked" "$proj_b" "tracked-cfg" >/dev/null
assert_eq "$tracked_before" "$(cat "$wt_tracked/.cargo/config.toml")" "tracked config overwritten"
run_hook archive "$wt_tracked" "$proj_b" "tracked-cfg" >/dev/null
[ -d "$custom_target" ] || fail "tracked config target deleted"

# 5. Safe refusals on missing, main, wrong-repo, subdir, symlink, and ancestor paths.
missing_cache="$fake_home/.cache/cargo-target/wt/missing-wt"
mkdir -p "$missing_cache"
assert_refused archive "$work/does-not-exist" "$proj_a" "missing-wt" "archive missing worktree"
[ -d "$missing_cache" ] || fail "archive deleted cache for missing worktree"

assert_refused setup "$proj_a" "$proj_a" "main" "setup on main checkout"
assert_refused archive "$proj_a" "$proj_a" "main" "archive on main checkout"
assert_refused setup "$proj_b" "$proj_a" "standalone" "setup on standalone repo"
assert_refused archive "$wt_b" "$proj_a" "cross-repo" "archive cross-repo worktree"

mkdir -p "$wt_custom/subdir"
assert_refused archive "$wt_custom/subdir" "$proj_a" "subdir" "archive on subdir"

ln -s "$wt_custom" "$work/wt-link"
assert_refused setup "$work/wt-link" "$proj_a" "symlink" "setup on symlink worktree"
assert_refused archive "$work/wt-link" "$proj_a" "symlink" "archive on symlink worktree"
assert_refused archive "$work" "$proj_a" "ancestor" "archive on ancestor of root"

if python3 -c "import yaml" >/dev/null 2>&1; then
  python3 - "$repo_root/orca.yaml" <<'PY'
import sys, yaml
doc = yaml.safe_load(open(sys.argv[1], encoding="utf-8"))
assert isinstance(doc, dict) and "setup" in doc.get("scripts", {}) and "archive" in doc["scripts"]
PY
fi

echo "test-orca-hooks: ok"
