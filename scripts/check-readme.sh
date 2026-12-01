#!/usr/bin/env bash
# Validate README.md structure, badges, star-history chart, mermaid diagram, and relative links.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/.."

readme="README.md"
if [ ! -f "$readme" ]; then
  echo "check-readme: missing $readme" >&2
  exit 1
fi

failures=0

fail() {
  echo "check-readme: FAIL: $1" >&2
  failures=$((failures + 1))
}

# 1. Logo image
if ! grep -Fq "docs/img/logo.svg" "$readme"; then
  fail "missing logo image reference (docs/img/logo.svg)"
fi

# 2. Shields.io badges (CI ci.yml, release, license, stars)
if ! grep -Eq "https://img\.shields\.io/.*ci\.yml" "$readme"; then
  fail "missing shields.io CI badge referencing ci.yml"
fi
if ! grep -Eq "https://img\.shields\.io/github/v/(release|tag)/" "$readme"; then
  fail "missing shields.io release badge"
fi
if ! grep -Eq "https://img\.shields\.io/github/license/" "$readme"; then
  fail "missing shields.io license badge"
fi
if ! grep -Eq "https://img\.shields\.io/github/stars/" "$readme"; then
  fail "missing shields.io stars badge"
fi

# 3. Star-history chart with <picture> dark variant (&theme=dark)
if ! grep -Fq "api.star-history.com" "$readme"; then
  fail "missing star-history chart (api.star-history.com)"
fi
if ! grep -Fq "<picture>" "$readme" || ! grep -Fq "&theme=dark" "$readme"; then
  fail "missing <picture> dark variant (&theme=dark) for star-history chart"
fi

# 4. Required section headings
for heading in \
  "Why" \
  "Features" \
  "Install" \
  "Quick start" \
  "Configuration" \
  "Routing" \
  "Web UI" \
  "Architecture" \
  "Documentation" \
  "Contributing" \
  "Security" \
  "License"
do
  if ! grep -Eq "^## ${heading}[[:space:]]*$" "$readme"; then
    fail "missing '## ${heading}' heading"
  fi
done

# Required Quick start subsections
for sub in "Claude Code" "Codex" "OpenCode" "Antigravity"; do
  if ! grep -Eq "^### ${sub}[[:space:]]*$" "$readme"; then
    fail "missing '### ${sub}' subsection under Quick start"
  fi
done

# 5. Mermaid diagram block
if ! grep -Eq '^[[:space:]]*```mermaid[[:space:]]*$' "$readme"; then
  fail "missing \`\`\`mermaid code block"
fi

# 6. Every relative link and image path exists on disk
if ! python3 - "$readme" <<'PYEOF'
import os
import re
import sys

readme_path = sys.argv[1]
with open(readme_path, "r", encoding="utf-8") as f:
    lines = f.readlines()

# Strip fenced code blocks so code examples aren't parsed as markdown links
filtered_lines = []
in_fence = False
for line in lines:
    if re.match(r"^\s*```", line):
        in_fence = not in_fence
        continue
    if not in_fence:
        filtered_lines.append(line)

text = "".join(filtered_lines)

targets = []

# Markdown links and images: [label](target) or ![alt](target)
for m in re.finditer(r"!?\[[^\]]*\]\(([^)]+)\)", text):
    raw = m.group(1).strip()
    # Drop optional title: path "title" or path 'title'
    target = re.split(r"\s+[\"\']", raw, maxsplit=1)[0].strip()
    if target.startswith("<") and target.endswith(">"):
        target = target[1:-1]
    targets.append(target)

# HTML src="..." and srcset="..."
for m in re.finditer(r'\b(?:src|srcset)=["\']([^"\']+)["\']', text):
    val = m.group(1).strip()
    # srcset may have comma-separated entries with descriptors like "path 2x"
    for entry in val.split(","):
        part = entry.strip().split()[0] if entry.strip() else ""
        if part:
            targets.append(part)

missing = []
for t in targets:
    if not t or t.startswith("#") or t.startswith("http://") or t.startswith("https://") or t.startswith("mailto:"):
        continue
    path_only = t.split("#", 1)[0].split("?", 1)[0]
    if not path_only:
        continue
    if not os.path.exists(path_only):
        missing.append(t)

if missing:
    for m in sorted(set(missing)):
        print(f"check-readme: FAIL: broken relative path in {readme_path}: {m}", file=sys.stderr)
    sys.exit(1)
PYEOF
then
  failures=$((failures + 1))
fi

if [ "$failures" -gt 0 ]; then
  echo "check-readme: ${failures} check(s) failed" >&2
  exit 1
fi

echo "check-readme: ok"
