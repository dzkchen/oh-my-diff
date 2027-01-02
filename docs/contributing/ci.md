# How CI checks a change

Pull requests run selected checks; nightly and release workflows run the full suite. The tables below list each
workflow and job. For local test commands, see [tests/README.md](../../tests/README.md).

## Workflows

| Workflow | Trigger | Does |
| --- | --- | --- |
| `pr.yml` | Pull requests, the merge queue and pushes to `main` | Portable checks, selected native checks and mod tests, full validation of a release branch, the Windows jobs, and one `PR gate` status |
| `mods-test.yml` | Called by `pr.yml` and `mods.yml` | Runs `mise run mods:test` on Ubuntu with a mod host built from the same commit |
| `windows.yml` | Called by `pr.yml`, `nightly-windows.yml` and, on other branches than `main`, `nightly.yml` | Clippy, the host tests and the mod tests on `windows-2025` |
| `validate.yml` | Called by the two below, and by `pr.yml` for a release branch | Tests, lints, builds and packages on `macos-15`, `ubuntu-24.04` and `ubuntu-24.04-arm` |
| `nightly.yml` | Daily at 07:17 UTC, or **Run workflow** | Validates; on `main` publishes a nightly prerelease |
| `nightly-windows.yml` | Daily at 07:17 UTC on `main`, or **Run workflow** | Runs everything in `windows.yml`; publishes nothing |
| `release.yml` | A `vX.Y.Z` or `vX.Y.Z-rc.N` tag; **Run workflow** is a dry run | Checks versions, validates or reuses a passing dry run for the same commit, then publishes |
| `mods.yml` | Pushes to `main` that change first-party mods; **Run workflow** | Tests the mods, then publishes the changed first-party mods the current release can run as a mod bundle |
| `issue-triage.yml` | An issue is opened or edited | Adds the `area:` label for the form's Area field |

## Pull requests

Every pull request runs the portable checks on Linux: mod type and static checks (`mise run mods:check`), native
ownership, first-party mod and plugin lock freshness, a selected set of host-free Python tests and workflow linting.
A newer push cancels the older run. Pushes to `main` use the same native selection and warm the shared compile
cache when native inputs change. A documentation-only push does not rebuild Rust.

There is no workflow-level path filter, so documentation pull requests also report `PR gate`. The gate requires
successful selection and portable checks, and success from every other job that was selected. Only an
intentionally unselected or exactly reused job may be skipped. `main` requires `PR gate` with an up-to-date branch.

### When native checks run

`scripts/pr_ci.py` selects the native jobs. A pull request skips them only when every change is in Markdown, `docs/`,
mod examples, first-party packages, plugins, the Python and Node `tests/` (except `tests/test_linux_sandbox.py`), or the release metadata a release pull
request writes (`release/changelog.json`, `extensions/index.json`, `runtime/release.lock.json`). Anything else selects them, including
unknown paths, API definitions, dependency locks, shared scripts and workflow changes. Every change in the
`runtime/omd/` and `runtime/native/` mirrors selects them, Markdown included, to detect patch drift.

For a pull request, the selection compares the merge commit with its first parent. A main push compares against
the commit before the push, including every pushed commit. The merge queue supplies its base commit. The
selection examines both paths of a rename. A new push to a pull request selects checks from the entire merged diff again. Before starting native work,
CI looks for a successful validation with exactly the same native inputs. A hit skips native work; portable
checks and a fresh `PR gate` still run. Updating a branch with unrelated main changes can therefore reuse
its previous native validation while keeping the up-to-date branch requirement.

Three native jobs run side by side, and the reuse marker needs all three to pass:

- `native` (macOS) replays the patch and fails on drift, runs Rustfmt, and compiles `codex-cli`, `codex-exec` and all
  crates tested by the nightly, including their test targets.
- `clippy` (macOS) fails on any Clippy warning in a file the patch changes.
- `linux` (Ubuntu x86_64) runs the same steps as the `linux-x86_64` validation job: the `codex-omd`,
  `codex-omd-extension` and `codex-omd-sandbox` tests and the sandbox tests.

The macOS native test suites run only in the nightly and release workflows.

### When mod tests run

A change under `mods/`, `plugins/` or `tests/`, or one that selects the native jobs, runs `mise run mods:test` on Ubuntu
through `mods-test.yml`. It uses `omd-mod` and `omd-runner` built from the same commit, or a cached build of the same
native inputs.

### Release pull requests

A pull request from a `release/vVERSION` branch of this repository runs all of `validate.yml` for VERSION, so a release that can't be
published fails before the merge. `validate.yml` covers the three native jobs, so they are skipped.

### Windows jobs

The Windows jobs run on `windows-2025`. None is part of `PR gate`, so a failure there doesn't block a merge:

- `Windows portable` runs the mod checks, native ownership, the lock checks and all Python tests, on every change.
- `Windows` (`windows.yml`) has up to three jobs. `test` and `clippy` run for the same changes as the native jobs, also
  on a release branch, because `validate.yml` doesn't cover Windows. `mods` runs for the same changes as the Ubuntu mod tests.
  - `test` compiles `codex-omd`, `codex-omd-runner` and `codex-omd-sandbox` and runs their tests.
  - `clippy` fails on any Clippy warning in a file the patch changes, including the code only Windows compiles.
  - `mods` runs the mod tests and the mod-host scenarios with `omd-mod`, `omd-runner` and `omd-sandbox` built from the
    same commit, or a cached build of the same native inputs.

The nightly runs all three, and `test` adds the `codex-omd-extension` tests and a check that the patch replays without
drift. On `main` that is a workflow of its own, `nightly-windows.yml`, so a Windows failure neither stops a nightly from
publishing nor marks it as failed. On another branch, **Run workflow** of `nightly.yml` includes Windows. `mods.yml` doesn't test on Windows.

`test` and `mods` print whether their Windows build has the process sandbox (MXC). Without it, the tests that start programs in
that sandbox are left out; run them on a Windows 11 computer ([Develop on Windows](windows.md#test)).

## Validation

`validate.yml` runs `.github/scripts/ci.py validate --job JOB` in the macOS and Linux jobs below, packages each release
target and merges the packages. It uses no provider credentials. Four macOS jobs start together, and `acceptance` and
`package-macos` follow `build`, so at most five macOS jobs run at once, the free-plan limit. `version` computes the
release or nightly version once, so every target's package carries the same one.

| Job | Runs |
| --- | --- |
| `native` | Sets up the pinned Codex tree and runs the native crate tests |
| `core` | `codex-core` unit tests and its `all` integration suite, advisory for a release and required for a nightly |
| `lint` | Applies and re-syncs the patch and fails if the result differs from the checkout, then Clippy on patched paths, a `cargo check --tests` of the crates a pull request compiles (to fill the PR compile cache), Rustfmt, native ownership, lock drift and mod type checks |
| `build` | Builds and signs the release host binaries |
| `acceptance` | Mod tests, Python tests, mod-host scenarios and client acceptance, on the `build` binaries |
| `package-macos` | Packs the macOS archive for both profiles from the `build` binaries and tests install, reinstall, uninstall and recovery |
| `linux-x86_64`, `linux-aarch64` | On `ubuntu-24.04` and `ubuntu-24.04-arm`: the `codex-omd`, `codex-omd-extension` and `codex-omd-sandbox` tests, then `tests/test_linux_sandbox.py` with `OMD_SANDBOX_BIN` set to the built helper |
| `package-x86_64-unknown-linux-musl`, `package-aarch64-unknown-linux-musl` | Builds the static musl release binaries with upstream's Zig 0.14.0 recipe (`build.py musl-tools`), then packs and tests that target's archive like `package-macos` |
| `package` | Merges the target packages (`ci.py assemble`) into one `package` artifact with `provenance.json`, `install.sh`, a source tarball, `mod-api.tgz` and one `SHA256SUMS` |

When a step fails, the job's report lists up to 40 lines that name a failure (failed tests, panics, errors and
commands that exited with an error), then the last six lines of the step's log.

One upstream test, `filtered_host_additional_permissions`, is excluded as a known baseline failure. Tests run in
parallel under `cargo nextest` with upstream's `.config/nextest.toml` and the overrides in `.github/nextest.toml`,
one process per test with one retry. Doc tests run under `cargo test`. Helper builds and nextest commands name the
same `-p` packages, the suite's crates plus the helper packages, and narrow the test run with a nextest filter.
Doctests currently select only the suite crates, so their dependency features can differ. Helper setup selects
the required host and MCP fixture binaries explicitly; release builds select only the binaries in each target's
package, avoiding extra diagnostic binaries. Jobs work under `/Users/runner/omd`, not `/tmp`, which a sandboxed
command may write.

The `package` artifact (7 days) contains each target's archive and manifest (`omd-release.json` for macOS,
`omd-release-TARGET.json` for Linux), `provenance.json`, `install.sh`, `mod-api.tgz`, a source tarball and
`SHA256SUMS`. Each target's own package is in `package-TARGET`. Each job's logs are in `validation-report-JOB` (14
days); a package job's report contains `profile-acceptance.json`. Linux jobs work under `/home/runner/omd` and don't
use sccache. Update acceptance for a Linux target starts once a published release has that target's manifest.

The nightly also runs the tests that `mise run mods:test` lists but leaves to other runners:
`python3 -m unittest discover -s tests`, Cargo in the patched scratch tree and
`python3 scripts/mod_host_check.py --scenarios`.

## Nightly builds

Only passing runs on `main` publish. The version is `NEXT-nightly.UTC_TIMESTAMP.RUN_ID.ATTEMPT`, where `NEXT` is the
version in `runtime/release.lock.json`, or its next patch if that is a stable release. A nightly is always a
prerelease and never marked latest.

For a release tag, CI can download the package from a passing release dry run for that exact commit and version.
The tag run checks the dry run's workflow, jobs and artifact identity, then verifies the downloaded package and
signs it before publishing. If no eligible package remains, CI runs full validation. Nightly compiler caches do
not qualify a package for this reuse. See [Cut a release](release.md).

Releases and first-party mod bundles (the Mods workflow) are in [Cut a release](release.md).

## Repository settings

`.github/settings.json` records the labels, merge settings, `main` protection and the `release` environment that
holds the signing key. The maintainer applies it.
Dependabot (`.github/dependabot.yml`) opens one grouped pull request a month for GitHub Actions updates. There are
no dependency license or scheduled vulnerability checks.

## See also

- [CI caching](ci-caching.md): the download and compile caches, for maintainers changing the workflows
- [Change the patched Codex code](runtime.md)
- [tests/README.md](../../tests/README.md): how tests are discovered and which runner runs each kind

Upstream Codex acceptance binaries are pinned in `upstream-binaries.lock.json`. When advancing Codex, retain pins
needed by the previous release and add the GitHub release asset SHA-256 of every target in `verified_targets` for the
new tag. CI checks it before extraction.
