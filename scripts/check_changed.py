import argparse
import json
from pathlib import Path, PurePosixPath
import re
import shlex
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
NODE_TESTS = (".test.mjs", ".test.cjs", ".test.js", ".spec.mjs", ".spec.cjs", ".spec.js")


def git(root, *args):
    return subprocess.check_output(["git", *args], cwd=root, stderr=subprocess.PIPE).decode()


def changed_paths(root, base):
    revision = git(root, "rev-parse", "--verify", "--end-of-options", f"{base}^{{commit}}").strip()
    ancestor = git(root, "merge-base", "HEAD", revision).strip()
    paths = set()
    for args in (
        ("diff", "--name-only", "--no-renames", "-z", ancestor, "HEAD", "--"),
        ("diff", "--name-only", "--no-renames", "-z", "--cached", "HEAD", "--"),
        ("diff", "--name-only", "--no-renames", "-z", "--"),
        ("ls-files", "--others", "--exclude-standard", "-z"),
    ):
        paths.update(filter(None, git(root, *args).split("\0")))
    return ancestor, sorted(paths)


def related_tests(root, path):
    path = PurePosixPath(path)
    if path.suffix == ".md" or path.name.endswith(NODE_TESTS):
        return set()
    plugin = re.match(r"plugins/.+/plugins/([^/]+)/", path.as_posix())
    packages = [root / plugin.group()] if plugin else [root / parent for parent in path.parents if (root / parent / "mod.json").is_file()]
    related = {test for package in packages for test in package.rglob("*") if test.name.endswith(NODE_TESTS) and "node_modules" not in test.parts}
    used = None
    if plugin:
        used = re.compile(rf"\b{re.escape(plugin.group(1))}\b")
    elif path.suffix == ".py" and path.parent.as_posix() in ("scripts", ".github/scripts"):
        used = re.compile(rf"^\s*(?:import|from) .*\b{path.stem}\b|{re.escape(path.name)}\b", re.M)
    if used:
        related.update(test for test in (root / "tests").iterdir()
                       if (test.name.endswith(NODE_TESTS) or test.match("test_*.py")) and used.search(test.read_text(encoding="utf-8")))
    return {test.relative_to(root).as_posix() for test in related}


def checks(root, ancestor, paths):
    if not paths:
        return []
    selected = [
        ["git", "diff", "--check", ancestor, "--"],
        ["git", "diff", "--cached", "--check", "--"],
        [sys.executable, "scripts/release.py", "check"],
        [sys.executable, "scripts/install_bundle.py", "--check"],
    ]
    if any(not path.endswith(".md") or path.startswith(("runtime/", "mods/", "plugins/")) for path in paths):
        selected += [
            ["mise", "run", "mods:check"],
            ["mise", "run", "native:ownership"],
            [sys.executable, "-m", "scripts.mods_lock"],
            [sys.executable, "-m", "scripts.plugin_lock"],
        ]
    suites = json.loads((root / "tests/suites.json").read_text())
    optional = suites["optional"] | (suites.get("windows", {}) if sys.platform == "win32" else {})
    candidates = sorted({*paths, *(test for path in paths for test in related_tests(root, path))})
    python_tests = [path[:-3].replace("/", ".") for path in candidates
                    if path.startswith("tests/test_") and path.endswith(".py")
                    and "/" not in path[len("tests/"):] and path not in optional and (root / path).is_file()]
    node_tests = [path for path in candidates if path.startswith(("tests/", "mods/", "plugins/"))
                  and path.endswith(NODE_TESTS) and path not in optional and (root / path).is_file()]
    if python_tests:
        selected.append([sys.executable, "-m", "unittest", *python_tests])
    if any(path.startswith(".github/workflows/") for path in paths):
        selected.append(["mise", "exec", "actionlint@1.7.12", "--", "actionlint"])
    if node_tests:
        selected.append(["node", "scripts/mod_test_suite.mjs", "--only", *node_tests])
    return selected


def main():
    parser = argparse.ArgumentParser(description="Run portable checks and the changed and related tests.")
    parser.add_argument("--base", default="origin/main", help="Compare from the merge base with this ref (default: origin/main)")
    parser.add_argument("--list", action="store_true", help="Print paths and commands without running checks")
    args = parser.parse_args()
    if sys.version_info < (3, 12):
        parser.exit(1, f"Python 3.12 or later is required; this is {sys.version.split()[0]}.\n")
    try:
        ancestor, paths = changed_paths(ROOT, args.base)
    except subprocess.CalledProcessError:
        parser.exit(1, f"Cannot compare with {args.base!r}; fetch that ref or pass --base REF.\n")
    print(f"Changes since merge base {ancestor[:12]} with {args.base}, including staged, unstaged and untracked files:", flush=True)
    for path in paths:
        print(f"  {path}", flush=True)
    if not paths:
        print("No changed files.")
        return 0
    selected = checks(ROOT, ancestor, paths)
    for command in selected:
        print(f"\n$ {shlex.join(command)}", flush=True)
        if not args.list:
            try:
                result = subprocess.run(command, cwd=ROOT)
            except OSError as error:
                parser.exit(1, f"Could not run {command[0]}: {error}\n")
            if result.returncode:
                return result.returncode
    if native := [path for path in paths if path.startswith(("runtime/omd/", "runtime/native/", "runtime/patches/"))]:
        print(f"\nNot run: Cargo tests for {len(native)} native files. Run `python3 .github/scripts/build.py cargo NAME LOG test --locked -p CRATE FILTER`.")
    if unmatched := [path for path in paths if not path.endswith((".md", ".lock.json", *NODE_TESTS)) and not path.startswith(("tests/test_", "runtime/"))
                     and not related_tests(ROOT, path)]:
        print(f"\nNo related test found for: {', '.join(unmatched)}. Choose one yourself.")
    print("\nNot run: mod-host scenarios and terminal rendering. For a visible change, check it in a terminal with `mise run dev:run NAME`.")
    if not args.list:
        print("Selected checks passed.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
