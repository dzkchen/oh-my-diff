import json
from pathlib import Path
import re
import tomllib


ROOT = Path(__file__).resolve().parents[1]
REVIEWED_IDENTIFIERS = {"claude", "anthropic", "lsp", "git"}
HOST_WORDS = {"anchor", "artifact", "auto", "bootstrap", "budget", "cli", "code", "compact", "context", "continue", "cursor",
              "edit", "env", "execution", "fix", "guard", "idle", "lines", "loop", "model", "mods", "output", "panel",
              "picker", "plan", "preview", "read", "reading", "removal", "source", "stop", "subagent", "sync", "tool",
              "update", "usage", "verify", "view", "workspace"}
GENERIC_LITERALS = {
    "files": "generic file-list field and variable name",
    "git": "Git executable used for tracked-path discovery",
    "github_pat_": "GitHub token prefix redacted from mod output",
    "profiles": "upstream Codex config profiles table",
    "profiles.json": "credential profile store",
    "theme.glyphs": "view theme field (glyph overrides)",
    "theme.syntax": "view theme field (syntax colours)",
    "watch_git_unavailable": "error of the generic workspace.watch Git metadata option",
    "workspace_watch_git_v1": "host feature of the generic workspace.watch Git metadata option",
}
UPSTREAM_IDENTIFIERS = ("scope_model_picker_event",)
NATIVE_SOURCES = ("runtime/omd/src", "runtime/omd/runner/src", "runtime/native/src")
RUNNER_SCRIPTS = ("runtime/omd/runner/src/bootstrap.js", "runtime/omd/runner/src/dispatch.js", "runtime/omd/runner/src/step.js")
PACKAGE_MANIFESTS = ("mods/first-party/*/mod.json", "plugins/**/mod.json")
PLUGIN_MANIFESTS = "plugins/**/.codex-plugin/plugin.json"
PATCH_DIRECTORY = "runtime/patches"
PATCH_MIRRORS = ("codex-rs/omd/", "codex-rs/ext/omd/")
SURFACES = ("MOD_HOST_FEATURES", "MOD_HOST_OPERATIONS", "MOD_CAPABILITIES", "MOD_EVENTS",
            "MOD_REPLACEMENT_POINTS", "MOD_MIDDLEWARE_EVENTS")
FORBIDDEN_DEPENDENCIES = {
    "omd": {"codex-omd-extension", "codex-core", "codex-tui", "codex-app-server"},
    "native": {"codex-tui", "codex-app-server"},
}


def dependencies(root):
    findings = []
    inherited = {}
    workspace = root / "Cargo.toml"
    if workspace.exists():
        inherited.update(tomllib.loads(workspace.read_text()).get("workspace", {}).get("dependencies", {}))
    for patch in (root / PATCH_DIRECTORY).glob("*.patch"):
        path = None
        declarations = []
        for line in patch.read_text().splitlines():
            if line.startswith("diff --git"):
                path = None
            if line.startswith("+++ b/"):
                path = line[6:]
            elif path == "codex-rs/Cargo.toml" and line[:1] in ("+", " "):
                declarations.append(line[1:])
        text = "\n".join(declarations)
        for match in re.finditer(r'(?m)^[\w".-]+\s*=\s*\{[^}]*\}', text):
            values = tomllib.loads(match.group())
            inherited.update({name: value for name, value in values.items()
                              if isinstance(value, dict) and "package" in value})
        for match in re.finditer(r'(?m)^\[workspace\.dependencies\.[^\]\n]+\][^\[]*', text):
            inherited.update(tomllib.loads(match.group())["workspace"]["dependencies"])
    for directory, forbidden in FORBIDDEN_DEPENDENCIES.items():
        path = root / "runtime" / directory / "Cargo.toml"
        if not path.exists():
            continue
        text = path.read_text()
        manifest = tomllib.loads(text)
        scopes = [manifest, *manifest.get("target", {}).values()]
        for scope in scopes:
            for section in ("dependencies", "build-dependencies", "dev-dependencies"):
                for alias, spec in scope.get(section, {}).items():
                    if isinstance(spec, dict) and spec.get("workspace"):
                        spec = inherited.get(alias, spec)
                    package = spec.get("package", alias) if isinstance(spec, dict) else alias
                    if package in forbidden:
                        findings.append({"path": str(path.relative_to(root)),
                                         "line": 1, "surface": "dependency",
                                         "name": package, "feature": directory})
    return findings


def words(name):
    return set(re.split(r"[^a-z0-9]+", name.lower()))


def feature(name, vocabulary):
    joined = "_" + "_".join(re.split(r"[^a-z0-9]+", name.lower())) + "_"
    return sorted((words(name) & vocabulary) | {entry for entry in vocabulary if "_" in entry and f"_{entry}_" in joined})


def identifiers(root):
    names = package_identifiers(root)
    derived = {word for name in names for word in words(name)}
    compounds = {name.lower().replace("-", "_").removeprefix("omd_") for name in names}
    return (derived - HOST_WORDS - {"omd", ""}) | {name for name in compounds if "_" in name} | REVIEWED_IDENTIFIERS


def inspect(root):
    vocabulary = identifiers(root)
    findings = []
    source = root / "runtime/omd/src/mods.rs"
    text = source.read_text()
    for surface in SURFACES:
        match = re.search(rf"pub const {surface}:[^=]*= &\[(.*?)\];", text, re.DOTALL)
        if not match:
            raise ValueError(f"native_surface_missing:{surface}")
        for token in re.finditer(r'"([^"\n]+)"', match.group(1)):
            name = token.group(1)
            if name in GENERIC_LITERALS:
                continue
            for identifier in feature(name, vocabulary):
                offset = match.start(1) + token.start()
                findings.append({"path": str(source.relative_to(root)), "line": text.count("\n", 0, offset) + 1,
                                 "surface": surface, "name": name, "feature": identifier})
    config = root / "runtime/native/src/config.rs"
    text = config.read_text()
    blocks = list(re.finditer(r"(?:struct|enum) (\w+Config|HostConfig|Route|Grant) \{(.*?)\n\}", text, re.DOTALL))
    if not any(block.group(1) == "HostConfig" for block in blocks):
        raise ValueError("native_host_config_missing")
    for block in blocks:
        for field in re.finditer(r"pub ([a-z_]+):", block.group(2)):
            name = field.group(1)
            for identifier in feature(name, vocabulary):
                offset = block.start(2) + field.start()
                findings.append({"path": str(config.relative_to(root)), "line": text.count("\n", 0, offset) + 1,
                                 "surface": block.group(1), "name": name, "feature": identifier})
    findings.extend(literals(root, vocabulary))
    findings.extend(runner(root, vocabulary))
    findings.extend(first_party(root))
    findings.extend(dependencies(root))
    return findings


def production(path):
    text = path.read_text()
    if path.suffix != ".rs":
        return text
    masked = list(text)
    token = re.compile(r'//[^\n]*|/\*|(?:br|r)(\#*)"|b?"(?:\\.|[^"\\])*"|b?\'(?:\\.|[^\'\\])\'', re.S)
    cursor = 0
    while match := token.search(text, cursor):
        end = match.end()
        if match.group() == "/*":
            depth = 1
            while depth and end < len(text):
                nested = re.search(r"/\*|\*/", text[end:])
                if not nested:
                    end = len(text)
                    break
                depth += 1 if nested.group() == "/*" else -1
                end += nested.end()
        elif match.group(1) is not None:
            close = '"' + match.group(1)
            stop = text.find(close, end)
            end = len(text) if stop < 0 else stop + len(close)
        masked[match.start():end] = ['\n' if c == '\n' else ' ' for c in text[match.start():end]]
        cursor = end
    syntax = ''.join(masked)
    result = list(text)
    cursor = 0
    cfg = re.compile(r'#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\]')
    while match := cfg.search(syntax, cursor):
        stack = []
        opened = False
        end = match.end()
        for end in range(end, len(syntax)):
            char = syntax[end]
            if char in '([{':
                stack.append(char)
                opened |= char == '{' and len(stack) == 1
            elif char in ')]}':
                if not stack or stack.pop() != {')': '(', ']': '[', '}': '{'}[char]:
                    raise ValueError(f"unbalanced test item in {path}")
                if opened and not stack:
                    break
            elif char == ';' and not stack:
                break
        else:
            raise ValueError(f"unterminated test item in {path}")
        cursor = end + 1
        result[match.start():cursor] = ['\n' if c == '\n' else ' ' for c in text[match.start():cursor]]
    return ''.join(result)


def native_files(root):
    for directory in NATIVE_SOURCES:
        for path in sorted((root / directory).rglob("*.rs")):
            if not path.name.endswith("_tests.rs"):
                yield path


def literals(root, vocabulary):
    findings = []
    for path in native_files(root):
        text = production(path)
        for token in re.finditer(r'"([a-z][a-z0-9_.:]*)"', text):
            name = token.group(1)
            if name in GENERIC_LITERALS:
                continue
            for identifier in feature(name, vocabulary):
                findings.append({"path": str(path.relative_to(root)), "line": text.count("\n", 0, token.start()) + 1,
                                 "surface": "literal", "name": name, "feature": identifier})
    return findings


def runner(root, vocabulary):
    findings = []
    for path in (root / name for name in RUNNER_SCRIPTS):
        if not path.exists():
            continue
        text = path.read_text()
        for token in re.finditer(r"'([^'\n]*)'|\"([^\"\n]*)\"|\b([A-Za-z_][A-Za-z0-9_]*)\b", text):
            name = next(group for group in token.groups() if group is not None)
            if name in GENERIC_LITERALS:
                continue
            for identifier in feature(re.sub(r"([a-z])([A-Z])", r"\1_\2", name), vocabulary):
                findings.append({"path": str(path.relative_to(root)), "line": text.count("\n", 0, token.start()) + 1,
                                 "surface": "runner", "name": name, "feature": identifier})
    return findings


def package_identifiers(root):
    identifiers = set()
    for pattern in PACKAGE_MANIFESTS:
        for manifest in root.glob(pattern):
            if "node_modules" not in manifest.parts:
                identifiers.add(json.loads(manifest.read_text())["id"])
    for manifest in root.glob(PLUGIN_MANIFESTS):
        if "node_modules" not in manifest.parts:
            identifiers.add(json.loads(manifest.read_text())["name"])
    return identifiers


def patch_test_path(path):
    name = path.rsplit("/", 1)[-1]
    return name.endswith("_tests.rs") or name == "tests.rs" or "/tests/" in path or ".snap" in name


def identifier_pattern(identifiers):
    forms = set()
    for identifier in identifiers:
        parts = tuple(re.split(r"[^A-Za-z0-9]+", identifier))
        for form in {parts} | ({parts[1:]} if parts[0] == "omd" and len(parts) > 2 else set()):
            forms.add("[_-]".join(map(re.escape, form)))
            forms.add("".join(part.capitalize() for part in form))
    first = "".join(sorted({form[0] for form in forms}))
    body = "|".join(sorted(forms, key=lambda form: (-len(form), form)))
    return re.compile(rf"(?<![A-Za-z0-9])(?=[{first}])(?:{body})(?![A-Za-z0-9])")


def patched(root, identifiers):
    pattern = identifier_pattern(identifiers)
    findings = []
    for patch in sorted((root / PATCH_DIRECTORY).glob("*.patch")):
        path, line = None, 0
        for text in patch.read_text(errors="replace").splitlines():
            if text.startswith("diff --git"):
                path = None
            elif text.startswith("+++ b/"):
                path = text[6:]
                if path.startswith(PATCH_MIRRORS) or patch_test_path(path):
                    path = None
            elif text.startswith("@@"):
                line = int(re.search(r"\+(\d+)", text).group(1)) - 1
            elif path and text[:1] in ("+", " "):
                line += 1
                for name in UPSTREAM_IDENTIFIERS:
                    text = text.replace(name, " " * len(name))
                for match in pattern.finditer(text, 1) if text[0] == "+" else ():
                    findings.append({"path": path, "line": line, "surface": "first_party_id",
                                     "name": match.group(), "feature": match.group()})
    return findings


def first_party(root):
    identifiers = package_identifiers(root)
    findings = patched(root, identifiers) if identifiers else []
    pattern = identifier_pattern(identifiers) if identifiers else None
    paths = list(native_files(root)) + [root / name for name in RUNNER_SCRIPTS]
    for path in paths:
        if not path.exists():
            continue
        text = production(path)
        for match in pattern.finditer(text) if pattern else ():
            findings.append({"path": str(path.relative_to(root)), "line": text.count("\n", 0, match.start()) + 1,
                             "surface": "first_party_id", "name": match.group(), "feature": match.group()})
    return findings


def main():
    findings = inspect(ROOT)
    print(json.dumps({"schema": 1, "violations": findings, "count": len(findings)}, indent=2))
    if findings:
        raise SystemExit(1)


if __name__ == "__main__":
    main()
