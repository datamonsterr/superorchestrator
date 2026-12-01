#!/bin/sh
# Tests install.sh against a fake local release directory (file:// URLs, no network).
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/so-install-test.XXXXXX")
trap 'rm -rf "$work"' EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

fail() { printf '%s\n' "test-install: FAIL: $*" >&2; exit 1; }

case "$(uname -m)" in x86_64|amd64) arch=x86_64 ;; aarch64|arm64) arch=aarch64 ;; *) arch=$(uname -m) ;; esac
case "$(uname -s)" in Linux) target="$arch-unknown-linux-gnu" ;; Darwin) target="$arch-apple-darwin" ;; *) fail "unsupported OS" ;; esac
asset="so-$target.tar.xz"

hash_of() {
  if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1" | cut -d ' ' -f 1
  else shasum -a 256 "$1" | cut -d ' ' -f 1; fi
}

# A fake release, laid out like dist's: <asset> containing <dir>/so and <dir>/superorchestrator, plus <asset>.sha256.
rel="$work/release"
mkdir -p "$rel" "$work/pkg/so-$target"
printf '#!/bin/sh\necho "so 9.9.9"\n' > "$work/pkg/so-$target/so"
printf '#!/bin/sh\necho "superorchestrator 9.9.9"\n' > "$work/pkg/so-$target/superorchestrator"
chmod +x "$work/pkg/so-$target/so" "$work/pkg/so-$target/superorchestrator"
tar -cJf "$rel/$asset" -C "$work/pkg" "so-$target"
printf '%s *%s\n' "$(hash_of "$rel/$asset")" "$asset" > "$rel/$asset.sha256"

export SO_RELEASE_URL="file://$rel"

# 1. happy path (archive includes both so and superorchestrator)
dest="$work/bin"
out=$(SO_INSTALL_DIR="$dest" sh "$root/install.sh" 0.1.0) || fail "install failed: $out"
[ -x "$dest/so" ] || fail "binary not installed"
[ -x "$dest/superorchestrator" ] || fail "alias binary not installed"
[ "$("$dest/so")" = "so 9.9.9" ] || fail "installed binary does not run"
[ "$("$dest/superorchestrator")" = "superorchestrator 9.9.9" ] || fail "installed alias does not run"
case "$out" in *"sha256 verified"*) ;; *) fail "no verification message" ;; esac

# 1b. archive without alias creates symlink superorchestrator -> so, and SUPERORCHESTRATOR_* fallbacks work
mkdir -p "$work/pkg_only/so-$target"
printf '#!/bin/sh\necho "so 9.9.9"\n' > "$work/pkg_only/so-$target/so"
chmod +x "$work/pkg_only/so-$target/so"
tar -cJf "$rel/$asset" -C "$work/pkg_only" "so-$target"
printf '%s *%s\n' "$(hash_of "$rel/$asset")" "$asset" > "$rel/$asset.sha256"
dest_sym="$work/bin_sym"
SO_RELEASE_URL="" SUPERORCHESTRATOR_RELEASE_URL="file://$rel" SUPERORCHESTRATOR_INSTALL_DIR="$dest_sym" sh "$root/install.sh" 0.1.0 >/dev/null || fail "fallback install failed"
[ -x "$dest_sym/so" ] || fail "binary not installed via fallback env"
[ -L "$dest_sym/superorchestrator" ] || fail "symlink alias not created"
[ "$("$dest_sym/superorchestrator")" = "so 9.9.9" ] || fail "symlink alias does not run so"

# restore full archive for remaining tests
tar -cJf "$rel/$asset" -C "$work/pkg" "so-$target"
printf '%s *%s\n' "$(hash_of "$rel/$asset")" "$asset" > "$rel/$asset.sha256"

# 2. re-install over an existing binary
SO_INSTALL_DIR="$dest" sh "$root/install.sh" >/dev/null || fail "re-install failed"

# 3. corrupted download is rejected and nothing is installed
printf 'tampered' >> "$rel/$asset"
dest2="$work/bin2"
if SO_INSTALL_DIR="$dest2" sh "$root/install.sh" >"$work/err" 2>&1; then fail "tampered archive was accepted"; fi
grep -q "checksum mismatch" "$work/err" || fail "no checksum error: $(cat "$work/err")"
[ ! -e "$dest2/so" ] || fail "binary installed despite checksum mismatch"

# 4. missing asset
rm "$rel/$asset"
if SO_INSTALL_DIR="$dest2" sh "$root/install.sh" >"$work/err" 2>&1; then fail "missing asset accepted"; fi
grep -q "download failed" "$work/err" || fail "no download error"

# 5. an existing install survives a checksum mismatch
printf '#!/bin/sh\necho old\n' > "$work/old"; chmod +x "$work/old"
dest3="$work/bin3"; mkdir -p "$dest3"; cp "$work/old" "$dest3/so"
tar -cJf "$rel/$asset" -C "$work/pkg" "so-$target"
printf '%s *%s\n' "0000000000000000000000000000000000000000000000000000000000000000" "$asset" > "$rel/$asset.sha256"
if SO_INSTALL_DIR="$dest3" sh "$root/install.sh" >"$work/err" 2>&1; then fail "bad checksum accepted"; fi
[ "$("$dest3/so")" = old ] || fail "existing binary was replaced despite checksum mismatch"
[ ! -e "$dest3/.so.new" ] || fail "temp file left behind"

# 6. archive without the binary
mkdir -p "$work/empty/so-$target"; echo hi > "$work/empty/so-$target/README.md"
tar -cJf "$rel/$asset" -C "$work/empty" "so-$target"
printf '%s *%s\n' "$(hash_of "$rel/$asset")" "$asset" > "$rel/$asset.sha256"
if SO_INSTALL_DIR="$dest2" sh "$root/install.sh" >"$work/err" 2>&1; then fail "archive without binary accepted"; fi
grep -q "not found in" "$work/err" || fail "no missing-binary error: $(cat "$work/err")"

# 7. archive with two binaries
mkdir -p "$work/two/a" "$work/two/b"; cp "$work/pkg/so-$target/so" "$work/two/a/"; cp "$work/pkg/so-$target/so" "$work/two/b/"
tar -cJf "$rel/$asset" -C "$work/two" a b
printf '%s *%s\n' "$(hash_of "$rel/$asset")" "$asset" > "$rel/$asset.sha256"
if SO_INSTALL_DIR="$dest2" sh "$root/install.sh" >"$work/err" 2>&1; then fail "ambiguous archive accepted"; fi
grep -q "more than one" "$work/err" || fail "no ambiguity error"

# 8. no sha256 tool on PATH: fails before downloading anything
mkdir "$work/nosha"
for t in sh curl tar uname mktemp find cut tr grep head cat rm mkdir cp chmod mv dirname ldd ln; do
  p=$(command -v "$t" 2>/dev/null || true)
  [ -z "$p" ] || ln -s "$p" "$work/nosha/$t"
done
if PATH="$work/nosha" SO_INSTALL_DIR="$dest2" "$work/nosha/sh" "$root/install.sh" >"$work/err" 2>&1; then fail "installed without a sha tool"; fi
grep -q "sha256sum nor shasum" "$work/err" || fail "no sha tool error: $(cat "$work/err")"

# 9. invalid VERSION
if sh "$root/install.sh" '1.0; rm -rf x' >"$work/err" 2>&1; then fail "bad version accepted"; fi
grep -q "invalid VERSION" "$work/err" || fail "no version error"

# 10. --help and bad options
sh "$root/install.sh" --help | grep -q "Usage:" || fail "--help"
if sh "$root/install.sh" --bogus >/dev/null 2>&1; then fail "unknown option accepted"; fi

echo "test-install: ok"
