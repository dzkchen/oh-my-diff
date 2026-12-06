import contextlib
import importlib.util
import io
import json
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location("harbor_score", ROOT / "benchmarks" / "harbor" / "score.py")
score = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(score)


def write_trial(job, task, attempt, solved, usage=True):
    directory = job / f"{task}__{attempt}"
    (directory / "agent").mkdir(parents=True)
    result = {
        "task_name": task,
        "trial_name": directory.name,
        "reward_valid": True,
        "verifier_result": {"rewards": {"reward": 1.0 if solved else 0.0}},
        "started_at": f"2026-01-01T00:0{attempt}:00Z",
        "finished_at": f"2026-01-01T00:0{attempt}:30Z",
        "agent_setup": {"started_at": f"2026-01-01T00:0{attempt}:00Z", "finished_at": f"2026-01-01T00:0{attempt}:10Z"},
        "agent_execution": {"started_at": f"2026-01-01T00:0{attempt}:10Z", "finished_at": f"2026-01-01T00:0{attempt}:30Z"},
        "exception_info": None,
    }
    if usage:
        result["agent_result"] = {"n_input_tokens": 1000, "n_cache_tokens": 800, "n_output_tokens": 100, "cost_usd": 0.1}
        (directory / "agent" / "trajectory.json").write_text(json.dumps({"steps": [{"metrics": {"prompt_tokens": 2}}, {"metrics": {"prompt_tokens": 1}}, {"message": "no usage"}]}))
    (directory / "result.json").write_text(json.dumps(result))


def write_job(base, name, outcomes, usage=True):
    job = base / name
    job.mkdir()
    (job / "result.json").write_text(json.dumps({"stats": {}}))
    for task, attempts in outcomes.items():
        for attempt, solved in enumerate(attempts):
            write_trial(job, task, attempt, solved, usage)
    return job


class HarborScoreTests(unittest.TestCase):
    def test_summary_metrics(self):
        with tempfile.TemporaryDirectory() as temporary:
            job = write_job(Path(temporary), "upstream", {"a": [1, 1, 1], "b": [1, 0, 1], "c": [0, 0, 0], "d": [0, 0, 0]})
            grouped = score.by_task(score.load_job(job))
            summary = score.summarize(grouped, sorted(grouped), 200, 0)
        self.assertEqual(summary["attempts"], 12)
        self.assertAlmostEqual(summary["pass_at_1"], (1 + 2 / 3) / 4)
        self.assertEqual(summary["attempt_pass_rates"], [0.5, 0.25, 0.5])
        self.assertAlmostEqual(summary["attempt_spread"], 0.25)
        self.assertAlmostEqual(summary["cache_hit_rate"], 0.8)
        self.assertEqual(summary["model_calls_per_attempt"], 2)
        self.assertAlmostEqual(summary["cost_per_attempt"], 0.1)
        self.assertAlmostEqual(summary["cost_per_solved_task"], 1.2 / 5)
        self.assertEqual(summary["median_agent_wall_seconds"], 20)
        self.assertEqual(summary["median_setup_seconds"], 10)
        low, high = summary["pass_at_1_ci"]
        self.assertLessEqual(low, summary["pass_at_1"])
        self.assertGreaterEqual(high, summary["pass_at_1"])

    def test_interval_rule_and_cli(self):
        tasks = [f"t{index}" for index in range(6)]
        with tempfile.TemporaryDirectory() as temporary:
            base = Path(temporary)
            weak = write_job(base, "weak", {task: [0, 0, 0] for task in tasks}, usage=False)
            strong = write_job(base, "strong", {task: [1, 1, 1] for task in tasks[:5]}, usage=False)
            output = io.StringIO()
            with contextlib.redirect_stdout(output):
                code = score.main([f"upstream={weak}", f"omd={strong}", "--common", "--json", "--resamples", "100"])
        report = json.loads(output.getvalue())
        self.assertEqual(code, 0)
        self.assertEqual(report["comparisons"]["omd"]["verdict"], "better")
        self.assertEqual(report["comparisons"]["omd"]["tasks"], 5)
        self.assertEqual(report["arms"]["omd"]["tasks"], 5)
        self.assertIsNone(report["arms"]["omd"]["cost_per_solved_task"])
        self.assertIn("cache hit rate n/a", score.render("omd", report["arms"]["omd"]))

    def test_overlapping_intervals_show_no_difference(self):
        with tempfile.TemporaryDirectory() as temporary:
            base = Path(temporary)
            first = write_job(base, "first", {"a": [1, 1, 1], "b": [0, 0, 0]}, usage=False)
            second = write_job(base, "second", {"a": [1, 1, 1], "b": [0, 0, 1]}, usage=False)
            summaries = []
            for job in (first, second):
                grouped = score.by_task(score.load_job(job))
                summaries.append(score.summarize(grouped, sorted(grouped), 200, 0))
        self.assertEqual(score.compare(summaries[1], summaries[0], 200, 0)["verdict"], "no difference shown")


if __name__ == "__main__":
    unittest.main()
