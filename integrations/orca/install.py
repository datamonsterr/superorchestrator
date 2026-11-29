#!/usr/bin/env python3
"""Install the local so-orca command and its global skill."""

import argparse
import os
from pathlib import Path
import sys
import tempfile


def install_file(path, contents, mode):
    path.parent.mkdir(parents=True, exist_ok=True)
    fd, name = tempfile.mkstemp(dir=path.parent)
    try:
        with os.fdopen(fd, "wb") as output:
            os.fchmod(output.fileno(), mode)
            output.write(contents)
        os.link(name, path)
    finally:
        Path(name).unlink(missing_ok=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bin-dir", type=Path, default=Path.home() / ".local/bin")
    parser.add_argument("--skills-dir", type=Path, default=Path.home() / ".agents/skills")
    args = parser.parse_args()
    source = Path(__file__).resolve().parent
    skill_dir = args.skills_dir / "so-orca"
    if skill_dir.is_symlink() or (skill_dir.exists() and not skill_dir.is_dir()):
        parser.exit(1, f"Refusing to install into a symlink or non-directory {skill_dir}\n")
    targets = [(args.bin_dir / "so-orca", (source / "so-orca").read_bytes(), 0o755),
               (skill_dir / "SKILL.md", (source / "skills/so-orca/SKILL.md").read_bytes(), 0o644)]
    for path, contents, mode in targets:
        if path.is_symlink() or (path.exists() and (not path.is_file() or path.read_bytes() != contents or
                                                   path.stat().st_mode & 0o777 != mode)):
            parser.exit(1, f"Refusing to replace existing file {path}\n")
    try:
        for path, contents, mode in targets:
            if not path.exists():
                install_file(path, contents, mode)
            print(path)
    except OSError as exc:
        parser.exit(1, f"Installation failed: {exc}\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
