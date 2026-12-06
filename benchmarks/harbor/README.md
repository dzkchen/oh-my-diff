# Terminal-Bench benchmark

Compares OMD+ with stock Codex 0.174.0 on Terminal-Bench 2.1 through [Harbor](https://github.com/laude-institute/harbor)
0.28.0. Both arms run Harbor's `codex exec` command with the same model and effort. The OMD agent
([omd_agent.py](omd_agent.py)) subclasses Harbor's Codex agent and replaces only its install step: it installs Codex
0.174.0 from npm as Harbor does, then runs the published `install.sh` with `--bin-dir` set to the folder holding that
`codex`, so OMD's `codex` is the one Harbor's command finds.

No Linux release exists yet, so only the oracle agent has been run here. Nothing below has been run with a model or
against an OMD release.

## Arms

| Arm | Agent | Tasks |
| --- | --- | --- |
| `oracle` | Harbor's oracle (runs each task's reference solution) | all 89 |
| `nop` | Harbor's no-op agent | all 89 |
| `codex` | Harbor's built-in Codex agent, Codex 0.174.0 | all 89, 3 attempts |
| `omd-full` | OMD+ (`--profile full`) | all 89, 3 attempts |
| `omd-core` | OMD Core (`--profile platform`) | 23 tasks, 3 attempts |

The dataset is `terminal-bench/terminal-bench-2-1` pinned by digest in [jobs/dataset-full.yaml](jobs/dataset-full.yaml).
The `omd-core` subset in [jobs/dataset-subset.yaml](jobs/dataset-subset.yaml) is every fourth task in sorted name order,
chosen before any model run. Each attempt gets a new container from the task image, so the workspace and
`CODEX_HOME` (`/installed-agent/codex-home`, removed after the run) start empty. OMD is installed again in every
attempt; install time counts as setup, not as agent wall time.

## Set up

You need Docker and Python 3.12 or later. A Docker host whose kernel allows Landlock and seccomp user notification is
required for the OMD install: the installer refuses to install without them. If it stops with "The Linux sandbox can't run
here", use a Linux host with Landlock in its `lsm=` list, or relax Docker's seccomp profile.

```sh
uv tool install harbor==0.28.0
export OPENAI_API_KEY=...
export OMD_BENCH_MODEL=openai/MODEL      # required by codex, omd-full and omd-core
export OMD_BENCH_EFFORT=EFFORT           # for example medium; required by the same arms
export OMD_VERSION=VERSION               # the OMD release under test
```

Choose the model and effort once and use them for every arm. `run.sh` stops when one is unset. The OMD arms install
`$OMD_VERSION`; set `OMD_INSTALL_URL` to an `install.sh` URL instead to test a build outside the release page, and
`OMD_CHANNEL` to pass `--channel`. Without either variable they install the latest stable release, which can change
between arms.

## Run

Run these from the repository root. `run.sh ARM JOB_NAME` writes the job to `jobs/JOB_NAME` and passes any further
options to `harbor run`.

```sh
# 1. Check the OMD install on two tasks without a model call
OMD_BENCH_TASKS=smoke benchmarks/harbor/run.sh omd-full install-check --install-only

# 2. Oracle and no-op first: the oracle should solve every task and the no-op none
benchmarks/harbor/run.sh oracle oracle-1
benchmarks/harbor/run.sh nop nop-1

# 3. The model-backed arms
benchmarks/harbor/run.sh codex codex-1
benchmarks/harbor/run.sh omd-full omd-full-1
benchmarks/harbor/run.sh omd-core omd-core-1
```

`OMD_BENCH_TASKS=smoke` runs two tasks, and `full` or `subset` overrides an arm's default. `OMD_BENCH_JOBS_DIR`
changes the `jobs` folder. Add `--yes` for an unattended run. To finish a job that stopped early, run
`PYTHONPATH=benchmarks/harbor harbor job resume -p jobs/JOB_NAME`.

Each OMD trial keeps `agent/omd-status.txt` (the installed OMD version and profile), `agent/omd-install.json` and
`agent/omd-codex-version.txt`. The install step fails the trial if `omd update status` does not name the requested
profile, so a trial cannot silently run stock Codex.

## Score

```sh
python3 benchmarks/harbor/score.py codex=jobs/codex-1 omd-full=jobs/omd-full-1
python3 benchmarks/harbor/score.py --common codex=jobs/codex-1 omd-full=jobs/omd-full-1 omd-core=jobs/omd-core-1
```

`score.py` uses only the Python standard library. The first arm is the baseline unless `--baseline LABEL` names
another; `--common` scores only the tasks every arm ran, which is how to compare `omd-core` with the other arms;
`--json` prints JSON. For each arm it reports:

- pass@1: the mean over tasks of each task's solved fraction across its attempts, with a 95% percentile bootstrap
  interval from 10,000 resamples of tasks (`--seed` fixes it). An attempt counts as solved when the verifier reward is
  1.0; attempts with an error or no reward count as unsolved and are listed as errored attempts.
- Attempt spread: the pass rate of the first, second and third attempt of each task, and the gap between the highest
  and lowest.
- Tokens per attempt (input, cached, uncached, output) and the cache hit rate (cached over input tokens).
- Model calls per attempt: the entries in the Codex trajectory that carry token usage, one per API call.
- Cost per attempt and per solved task (total cost over solved attempts). Harbor estimates cost from token counts with
  LiteLLM's price table; it prints `n/a` when the model is missing from that table.
- Median agent wall time and median setup time.

With more than one arm it also prints the paired bootstrap interval of the pass@1 difference, and the interval rule
below.

## Claim rules

- Say OMD+ is better than upstream Codex only when the OMD+ pass@1 interval lies entirely above the upstream interval.
  `score.py` prints `interval rule: better` only then. Overlapping intervals mean no difference was shown, even
  when the point estimate is higher or the paired difference interval excludes zero.
- Report the interval, the task count and the attempts per task next to every pass@1 figure, and name the model, effort,
  OMD version, Harbor version and dataset digest.
- Compare tokens, cost and wall time only between arms that used the same model and effort. Say that cost is an estimate.
- Report the oracle and no-op results. Do not drop tasks after seeing model results; fix or report a task that the oracle
  fails or the no-op solves, for every arm.
- Report `omd-core` only on its subset, against the other arms scored with `--common`.
- Report errored attempts. If an arm has install or infrastructure errors, resume its job so every task has three
  attempts before comparing; never delete trial results.

## Not verified

- The OMD agent has not installed a release inside a Harbor container: its install command passes a shell syntax check
  and a fake-environment run only. Step 1 above is the first real test of the installer, the Landlock check and the
  upstream Codex link in the npm folder.
- Whether the first `codex` start of a fresh install does extra work (mod changes that apply at first start) that
  would land in the agent wall time. Compare setup and wall times from step 1 and the first model run.
- Whether OMD+'s mods and plugins act in `codex exec` with `CODEX_HOME` set to the empty folder Harbor makes. The agent
  does not run `omd-package plugins`.
