#!/usr/bin/env python3
import argparse
from pathlib import Path
import sys

ROOT = Path(__file__).resolve().parents[1]
OPEN, CLOSE = "<<'PY'\n", "\nPY\n"


def bundled():
    head, rest = (ROOT / "install.sh").read_text().split(OPEN, 1)
    module = (ROOT / "scripts/omd_installer.py").read_text().rstrip("\n")
    if "PY" in module.split("\n"):
        raise ValueError("scripts/omd_installer.py has a line that would end the install.sh heredoc")
    return head + OPEN + module + CLOSE + rest.rsplit(CLOSE, 1)[1]


def main():
    parser = argparse.ArgumentParser(description="Write scripts/omd_installer.py into install.sh, the single file that curl installs run.")
    parser.add_argument("--check", action="store_true", help="fail when install.sh differs instead of writing it")
    args = parser.parse_args()
    path = ROOT / "install.sh"
    if path.read_text() == bundled():
        return 0
    if args.check:
        print("install.sh differs from scripts/omd_installer.py; run python3 scripts/install_bundle.py", file=sys.stderr)
        return 1
    path.write_text(bundled(), newline="\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
