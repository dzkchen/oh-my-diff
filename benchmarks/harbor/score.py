#!/usr/bin/env python3
import argparse
import json
import random
import statistics
import sys
from dataclasses import dataclass
from datetime import datetime, timezone
from pathlib import Path


@dataclass
class Trial:
    task: str
    solved: bool
    errored: bool
    started: datetime | None
    wall: float | None
    setup: float | None
    input_tokens: int | None
    cached_tokens: int | None
    output_tokens: int | None
    cost: float | None
    calls: int | None


def parse_time(value):
    if not value:
        return None
    moment = datetime.fromisoformat(value.replace("Z", "+00:00"))
    return moment if moment.tzinfo else moment.replace(tzinfo=timezone.utc)


def duration(timing):
    if not timing:
        return None
    start, end = parse_time(timing.get("started_at")), parse_time(timing.get("finished_at"))
    return (end - start).total_seconds() if start and end else None


def reward_of(result):
    rewards = (result.get("verifier_result") or {}).get("rewards") or {}
    if "reward" in rewards:
        return rewards["reward"]
    return next(iter(rewards.values()), None)


def count_calls(trial_dir):
    path = trial_dir / "agent" / "trajectory.json"
    if not path.is_file():
        return None
    try:
        steps = json.loads(path.read_text()).get("steps") or []
    except (OSError, ValueError):
        return None
    return sum(1 for step in steps if step.get("metrics"))


def load_trial(trial_dir, result):
    reward = reward_of(result)
    valid = result.get("reward_valid", reward is not None)
    usage = result.get("agent_result") or {}
    return Trial(
        task=result["task_name"],
        solved=bool(valid and reward is not None and reward >= 1.0),
        errored=result.get("exception_info") is not None,
        started=parse_time(result.get("started_at")),
        wall=duration(result.get("agent_execution")) or duration({"started_at": result.get("started_at"), "finished_at": result.get("finished_at")}),
        setup=duration(result.get("agent_setup")),
        input_tokens=usage.get("n_input_tokens"),
        cached_tokens=usage.get("n_cache_tokens"),
        output_tokens=usage.get("n_output_tokens"),
        cost=usage.get("cost_usd"),
        calls=count_calls(trial_dir),
    )


def load_job(job_dir):
    trials = []
    for path in sorted(Path(job_dir).glob("*/result.json")):
        try:
            result = json.loads(path.read_text())
        except (OSError, ValueError):
            continue
        if isinstance(result, dict) and "task_name" in result and "trial_name" in result:
            trials.append(load_trial(path.parent, result))
    if not trials:
        raise SystemExit(f"no trial results under {job_dir}")
    return trials


def by_task(trials):
    grouped = {}
    for trial in trials:
        grouped.setdefault(trial.task, []).append(trial)
    for attempts in grouped.values():
        attempts.sort(key=lambda trial: trial.started or datetime.min.replace(tzinfo=timezone.utc))
    return grouped


def mean(values):
    return sum(values) / len(values)


def interval(samples):
    ordered = sorted(samples)
    return ordered[int(0.025 * len(ordered))], ordered[min(len(ordered) - 1, int(0.975 * len(ordered)))]


def bootstrap(values, resamples, seed):
    rng = random.Random(seed)
    return interval([mean(rng.choices(values, k=len(values))) for _ in range(resamples)])


def total(values):
    present = [value for value in values if value is not None]
    return (sum(present), len(present)) if present else (None, 0)


def summarize(grouped, tasks, resamples, seed):
    rates = [mean([trial.solved for trial in grouped[task]]) for task in tasks]
    trials = [trial for task in tasks for trial in grouped[task]]
    depth = max(len(grouped[task]) for task in tasks)
    attempt_rates = [mean([grouped[task][index].solved for task in tasks if len(grouped[task]) > index]) for index in range(depth)]
    input_sum, input_n = total(trial.input_tokens for trial in trials)
    cached_sum, cached_n = total(trial.cached_tokens for trial in trials)
    output_sum, output_n = total(trial.output_tokens for trial in trials)
    cost_sum, cost_n = total(trial.cost for trial in trials)
    calls_sum, calls_n = total(trial.calls for trial in trials)
    cached_pairs = [(trial.cached_tokens, trial.input_tokens) for trial in trials if trial.cached_tokens is not None and trial.input_tokens]
    solved = sum(trial.solved for trial in trials)
    walls = [trial.wall for trial in trials if trial.wall is not None]
    setups = [trial.setup for trial in trials if trial.setup is not None]
    low, high = bootstrap(rates, resamples, seed)
    return {
        "tasks": len(tasks),
        "attempts": len(trials),
        "errored_attempts": sum(trial.errored for trial in trials),
        "solved_attempts": solved,
        "pass_at_1": mean(rates),
        "pass_at_1_ci": [low, high],
        "attempt_pass_rates": attempt_rates,
        "attempt_spread": max(attempt_rates) - min(attempt_rates),
        "input_tokens_per_attempt": input_sum / input_n if input_n else None,
        "cached_tokens_per_attempt": cached_sum / cached_n if cached_n else None,
        "output_tokens_per_attempt": output_sum / output_n if output_n else None,
        "cache_hit_rate": sum(c for c, _ in cached_pairs) / sum(i for _, i in cached_pairs) if cached_pairs else None,
        "model_calls_per_attempt": calls_sum / calls_n if calls_n else None,
        "cost_per_attempt": cost_sum / cost_n if cost_n else None,
        "cost_per_solved_task": cost_sum / solved if cost_n == len(trials) and solved else None,
        "attempts_without_cost": len(trials) - cost_n,
        "median_agent_wall_seconds": statistics.median(walls) if walls else None,
        "median_setup_seconds": statistics.median(setups) if setups else None,
        "task_rates": dict(zip(tasks, rates)),
    }


def compare(candidate, baseline, resamples, seed):
    tasks = sorted(set(candidate["task_rates"]) & set(baseline["task_rates"]))
    deltas = [candidate["task_rates"][task] - baseline["task_rates"][task] for task in tasks]
    low, high = bootstrap(deltas, resamples, seed)
    if candidate["pass_at_1_ci"][0] > baseline["pass_at_1_ci"][1]:
        verdict = "better"
    elif candidate["pass_at_1_ci"][1] < baseline["pass_at_1_ci"][0]:
        verdict = "worse"
    else:
        verdict = "no difference shown"
    return {"tasks": len(tasks), "difference": mean(deltas), "difference_ci": [low, high], "verdict": verdict}


def pct(value):
    return "n/a" if value is None else f"{value * 100:.1f}%"


def number(value, digits=0):
    return "n/a" if value is None else f"{value:,.{digits}f}"


def money(value):
    return "n/a" if value is None else f"${value:,.2f}"


def render(label, summary):
    low, high = summary["pass_at_1_ci"]
    rates = " ".join(pct(rate) for rate in summary["attempt_pass_rates"])
    priced = "" if not summary["attempts_without_cost"] else f", {summary['attempts_without_cost']} attempts without cost"
    cached = summary["cached_tokens_per_attempt"]
    uncached = None if cached is None or summary["input_tokens_per_attempt"] is None else summary["input_tokens_per_attempt"] - cached
    return "\n".join([
        f"== {label} ==",
        f"tasks {summary['tasks']}, attempts {summary['attempts']}, errored attempts {summary['errored_attempts']}",
        f"pass@1 {pct(summary['pass_at_1'])}, 95% CI [{pct(low)}, {pct(high)}] (bootstrap over tasks)",
        f"attempt pass rates {rates}, spread {summary['attempt_spread'] * 100:.1f} points",
        f"tokens per attempt: input {number(summary['input_tokens_per_attempt'])} (cached {number(cached)}, uncached {number(uncached)}), output {number(summary['output_tokens_per_attempt'])}",
        f"cache hit rate {pct(summary['cache_hit_rate'])}",
        f"model calls per attempt {number(summary['model_calls_per_attempt'], 1)}",
        f"cost per attempt {money(summary['cost_per_attempt'])}, per solved task {money(summary['cost_per_solved_task'])} (Harbor's estimate from token counts{priced})",
        f"median agent wall time {number(summary['median_agent_wall_seconds'])} s, median setup {number(summary['median_setup_seconds'])} s",
    ])


def render_comparison(label, baseline_label, result):
    low, high = result["difference_ci"]
    return "\n".join([
        f"== {label} vs {baseline_label} ({result['tasks']} common tasks) ==",
        f"pass@1 difference {result['difference'] * 100:+.1f} points, 95% CI [{low * 100:+.1f}, {high * 100:+.1f}] (paired bootstrap over tasks)",
        f"interval rule: {result['verdict']}",
    ])


def parse_arm(text):
    label, separator, path = text.partition("=")
    if not separator:
        return Path(text).name, Path(text)
    return label, Path(path)


def main(argv=None):
    parser = argparse.ArgumentParser(description="Score Harbor jobs: pass@1 with bootstrap intervals, tokens, cache hits, cost and wall time.")
    parser.add_argument("arms", nargs="+", metavar="[LABEL=]JOB_DIR", help="a Harbor job directory per arm; the first is the baseline unless --baseline names another")
    parser.add_argument("--baseline", help="label of the arm to compare the others with")
    parser.add_argument("--attempts", type=int, default=3, help="attempts expected per task (default 3)")
    parser.add_argument("--common", action="store_true", help="score only tasks that every arm ran")
    parser.add_argument("--resamples", type=int, default=10000)
    parser.add_argument("--seed", type=int, default=0)
    parser.add_argument("--json", action="store_true", help="print JSON instead of text")
    args = parser.parse_args(argv)
    arms = [parse_arm(text) for text in args.arms]
    labels = [label for label, _ in arms]
    if len(set(labels)) != len(labels):
        parser.error("arm labels must be unique")
    baseline_label = args.baseline or labels[0]
    if baseline_label not in labels:
        parser.error(f"--baseline {baseline_label!r} is not one of {labels}")
    grouped = {label: by_task(load_job(path)) for label, path in arms}
    tasks = set.intersection(*(set(tasks) for tasks in grouped.values())) if args.common else None
    summaries = {}
    notes = []
    for label, tasks_of in grouped.items():
        chosen = sorted(tasks if tasks is not None else tasks_of)
        if not chosen:
            parser.error(f"{label} has no tasks in common with the other arms")
        summaries[label] = summarize(tasks_of, chosen, args.resamples, args.seed)
        short = [task for task in chosen if len(tasks_of[task]) != args.attempts]
        if short:
            notes.append(f"{label}: {len(short)} tasks have a number of attempts other than {args.attempts}")
    comparisons = {label: compare(summaries[label], summaries[baseline_label], args.resamples, args.seed) for label in labels if label != baseline_label}
    if args.json:
        printable = {label: {key: value for key, value in summary.items() if key != "task_rates"} for label, summary in summaries.items()}
        print(json.dumps({"arms": printable, "baseline": baseline_label, "comparisons": comparisons, "notes": notes}, indent=2))
        return 0
    blocks = [render(label, summary) for label, summary in summaries.items()]
    blocks += [render_comparison(label, baseline_label, result) for label, result in comparisons.items()]
    blocks += [f"note: {note}" for note in notes]
    print("\n\n".join(blocks))
    return 0


if __name__ == "__main__":
    sys.exit(main())
