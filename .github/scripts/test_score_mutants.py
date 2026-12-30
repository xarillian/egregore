#!/usr/bin/env python3
"""Unit tests for .github/scripts/score_mutants.py."""

from __future__ import annotations

import contextlib
import dataclasses
import io
import json
import pathlib
import tempfile
import unittest
from unittest import mock

import score_mutants as sm

REPO_POLICY = pathlib.Path(__file__).resolve().parents[2] / ".cargo" / "mutants-policy.toml"


def write_results(root: pathlib.Path, name: str, outcomes: list[tuple[str, str]], missed: list[str] | None = None) -> None:
    out_dir = root / name
    out_dir.mkdir(parents=True, exist_ok=True)
    payload = {
        "outcomes": [
            {"scenario": {"Mutant": {"package": pkg}}, "summary": summary}
            for pkg, summary in outcomes
        ]
    }
    (out_dir / "outcomes.json").write_text(json.dumps(payload), encoding="utf-8")
    if missed:
        (out_dir / "missed.txt").write_text("\n".join(missed) + "\n", encoding="utf-8")


class ScoreMutantsTests(unittest.TestCase):
    def setUp(self) -> None:
        self.policy = sm.load_policy(REPO_POLICY)

    def test_plan_pr_skips_zero_runs_normal_uncapped_and_samples_huge_diffs(self) -> None:
        # Setup / Execute
        zero = sm.plan_pr_run(self.policy, "egregore", 0)
        normal = sm.plan_pr_run(self.policy, "egregore", 120)
        huge = sm.plan_pr_run(self.policy, "egregore", 1200)

        # Assert
        self.assertFalse(zero["run"])
        self.assertEqual(zero["shard_arg"], "")
        self.assertTrue(normal["run"])
        self.assertEqual(normal["shard_arg"], "")
        self.assertEqual(normal["capped_warning"], "")
        self.assertTrue(huge["run"])
        self.assertEqual(huge["shard_arg"], "0/3")
        self.assertIn("sampling shard 0/3", str(huge["capped_warning"]))

    def test_plan_pr_samples_a_diff_by_the_budget_of_its_workspace(self) -> None:
        # Setup
        policy = dataclasses.replace(self.policy, pr_max_mutants={"egregore": 500, "ui": 150})

        # Execute
        shards = [sm.plan_pr_run(policy, workspace, 400)["shard_arg"] for workspace in ("egregore", "ui")]

        # Assert
        self.assertEqual(shards, ["", "0/3"])

    def test_the_shards_of_a_pr_run_cover_exactly_the_mutants_of_the_whole_run(self) -> None:
        # Setup
        policy = dataclasses.replace(self.policy, pr_max_mutants={"ui": 150})

        def selected(count: int, shard: str) -> list[int]:
            plan = sm.plan_pr_run(policy, "ui", count, shard)
            if not plan["run"]:
                return []
            index, shards = map(int, str(plan["shard_arg"] or "0/1").split("/"))
            return [mutant for mutant in range(count) if mutant % shards == index]

        for count in (0, 1, 3, 10, 150, 151, 7223):
            # Execute
            whole = selected(count, "0/1")
            shards = [selected(count, f"{index}/4") for index in range(4)]

            # Assert
            self.assertEqual(sorted(sum(shards, [])), whole)
            sizes = [len(shard) for shard in shards]
            self.assertLessEqual(max(sizes) - min(sizes), 1)

    def test_a_pr_starts_more_shards_for_more_mutants_up_to_the_budget_and_none_without_mutants(self) -> None:
        # Setup
        policy = dataclasses.replace(self.policy, pr_max_mutants={"ui": 150}, pr_mutants_per_shard={"ui": 10})

        for count, expected in [(0, 0), (1, 1), (10, 1), (11, 2), (150, 15), (151, 8), (7223, 15)]:
            with self.subTest(count=count):
                # Execute
                shards = sm.pr_shards(policy, {"ui": count})

                # Assert
                self.assertEqual(
                    shards, [{"workspace": "ui", "shard": shard, "shards": expected} for shard in range(expected)]
                )

    def test_pr_shards_writes_the_job_matrix_and_the_workspaces_to_score(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            # Setup
            output = pathlib.Path(tmp) / "output"
            arguments = ["pr-shards", "--policy", str(REPO_POLICY), "--mutants", "egregore=0", "--mutants", "ui=1"]

            # Execute
            with contextlib.redirect_stdout(io.StringIO()):
                code = sm.main([*arguments, "--github-output", str(output)])

            # Assert
            self.assertEqual(code, 0)
            self.assertEqual(
                output.read_text(encoding="utf-8"),
                'shards=[{"workspace": "ui", "shard": 0, "shards": 1}]\nworkspaces=["ui"]\n',
            )

    def test_a_pr_shard_without_mutants_does_not_run(self) -> None:
        # Setup / Execute
        runs = [sm.plan_pr_run(self.policy, "ui", 2, f"{index}/4")["run"] for index in range(4)]

        # Assert
        self.assertEqual(runs, [True, True, False, False])

    def test_pr_scores_the_shards_of_a_run_together(self) -> None:
        # Setup: 5/10 caught in one shard, 10/10 in the other -> 75% of 20 against 80%
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            caught, missed = ("egregore-ui", "CaughtMutant"), ("egregore-ui", "MissedMutant")
            write_results(root, "pr-mutants-ui-0", [caught] * 5 + [missed] * 5)
            write_results(root, "pr-mutants-ui-1", [caught] * 10)

            # Execute
            result = sm.score_pr(self.policy, root)

            # Assert
            self.assertFalse(result.passed)
            self.assertIn("scored 75.00% in diff", result.failures[0])

    def test_packages_for_subsystem_excludes_non_production_crates(self) -> None:
        # Setup
        metadata = {
            "workspace_root": "/repo",
            "packages": [
                {"name": "egregore-contracts", "manifest_path": "/repo/crates/foundation/contracts/Cargo.toml"},
                {"name": "egregore-contracts-gen", "manifest_path": "/repo/crates/foundation/contracts-gen/Cargo.toml"},
                {"name": "egregore-test-support", "manifest_path": "/repo/crates/foundation/test-support/Cargo.toml"},
                {"name": "egregore", "manifest_path": "/repo/crates/egregore/Cargo.toml"},
                {"name": "egregore-integration", "manifest_path": "/repo/crates/integration/Cargo.toml"},
            ],
        }

        # Execute
        foundation = sm.packages_for_subsystem(self.policy, "Foundation", metadata)
        egregore = sm.packages_for_subsystem(self.policy, "Egregore", metadata)

        # Assert
        self.assertEqual(foundation, ["egregore-contracts"])
        self.assertEqual(egregore, ["egregore"])

    def test_subsystem_packages_rejects_subsystems_without_tracked_packages(self) -> None:
        # Setup
        metadata = {
            "workspace_root": "/repo",
            "packages": [{"name": "egregore-contracts", "manifest_path": "/repo/crates/foundation/contracts/Cargo.toml"}],
        }
        stderr = io.StringIO()

        # Execute
        with mock.patch.object(sm.subprocess, "check_output", return_value=json.dumps(metadata)):
            with contextlib.redirect_stderr(stderr):
                status = sm.main(["subsystem-packages", "--policy", str(REPO_POLICY), "--subsystem", "Unknown"])

        # Assert
        self.assertEqual(status, 1)
        self.assertIn("no tracked packages found for subsystem 'Unknown'", stderr.getvalue())

    def test_pr_small_diff_is_advisory_even_below_floor(self) -> None:
        # Setup
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            write_results(
                root,
                "mutants.out",
                [("egregore-contracts", "CaughtMutant"), ("egregore-contracts", "MissedMutant")],
                missed=["crates/foundation/contracts/src/lib.rs:10: missed"],
            )

            # Execute
            result = sm.score_pr(self.policy, root)

            # Assert
            self.assertTrue(result.passed)
            self.assertIn("Advisory only", result.summary_markdown)
            self.assertIn("crates/foundation/contracts/src/lib.rs:10: missed", result.summary_markdown)

    def test_pr_enforces_tier1_floor_when_ten_or_more_viable(self) -> None:
        # Setup: 9/10 caught = 90% in a 95% crate
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            outcomes = [("egregore-divining-rank", "CaughtMutant")] * 9 + [
                ("egregore-divining-rank", "MissedMutant")
            ]
            write_results(root, "mutants.out", outcomes)

            # Execute
            result = sm.score_pr(self.policy, root)

            # Assert
            self.assertFalse(result.passed)
            self.assertTrue(any("egregore-divining-rank" in f for f in result.failures))

    def test_pr_enforces_combined_and_per_package_floors_on_mixed_diff(self) -> None:
        # Setup: 10/10 in 80% crate, 8/10 in 90% crate -> combined 90% passes 80%, per-package fails 90%
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            outcomes = (
                [("egregore-factory-forge", "CaughtMutant")] * 10
                + [("egregore-factory-rules", "CaughtMutant")] * 8
                + [("egregore-factory-rules", "MissedMutant")] * 2
            )
            write_results(root, "mutants.out", outcomes)

            # Execute
            result = sm.score_pr(self.policy, root)

            # Assert
            self.assertFalse(result.passed)
            self.assertEqual(len(result.failures), 1)
            self.assertIn("egregore-factory-rules", result.failures[0])

    def test_weekly_fails_when_any_subsystem_is_missing(self) -> None:
        # Setup
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            for subsystem in self.policy.subsystems.keys() - {"egregore"}:
                write_results(root, f"mutants-subsystem-{subsystem}", [("egregore-contracts", "CaughtMutant")])

            # Execute
            result = sm.score_weekly(self.policy, root)

            # Assert
            self.assertFalse(result.passed)
            self.assertIn("Missing outcomes from subsystem jobs: egregore", result.failures[0])

    def test_weekly_fails_when_any_package_is_under_floor(self) -> None:
        # Setup
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            for subsystem in self.policy.subsystems:
                outcomes = [("egregore-contracts", "CaughtMutant")]
                if subsystem == "factory":
                    outcomes.extend([("egregore-factory-forge", "CaughtMutant")] * 7)
                    outcomes.extend([("egregore-factory-forge", "MissedMutant")] * 3)
                write_results(root, f"mutants-subsystem-{subsystem}", outcomes)

            # Execute
            result = sm.score_weekly(self.policy, root)

            # Assert
            self.assertFalse(result.passed)
            self.assertEqual(len(result.failures), 1)
            self.assertIn("egregore-factory-forge", result.failures[0])

    def test_weekly_counts_a_sharded_subsystem_only_when_every_shard_reports(self) -> None:
        for reported, passed in [((0, 1), True), ((0,), False)]:
            with self.subTest(reported=reported), tempfile.TemporaryDirectory() as tmp:
                # Setup
                root = pathlib.Path(tmp)
                for subsystem in self.policy.subsystems.keys() - {"ui"}:
                    write_results(root, f"mutants-subsystem-{subsystem}", [("egregore-contracts", "CaughtMutant")])
                for shard in reported:
                    write_results(root, f"mutants-subsystem-Ui-shard-{shard}-of-2", [("terminal", "CaughtMutant")])

                # Execute
                result = sm.score_weekly(self.policy, root)

                # Assert
                self.assertEqual(result.passed, passed, result.failures)
                self.assertEqual("Missing outcomes from subsystem jobs: ui" in result.summary_markdown, not passed)

    def test_weekly_holds_a_package_to_its_recorded_score_and_asks_to_raise_it(self) -> None:
        # Setup
        policy = dataclasses.replace(self.policy, subsystems={}, recorded={"terminal": 40.0})
        cases = [
            (3, False, "`terminal` scored 30.00% (floor 40%)"),
            (4, True, "| 40.00% | PASS |"),
            (6, True, "Raise its [recorded] line to 60."),
            (9, True, "Remove its [recorded] line"),
        ]
        for caught, passed, message in cases:
            with self.subTest(caught=caught), tempfile.TemporaryDirectory() as tmp:
                root = pathlib.Path(tmp)
                outcomes = [("terminal", "CaughtMutant")] * caught + [("terminal", "MissedMutant")] * (10 - caught)
                write_results(root, "mutants.out", outcomes)

                # Execute
                result = sm.score_weekly(policy, root)

                # Assert
                self.assertEqual(result.passed, passed)
                self.assertIn(message, result.summary_markdown)

    def test_pr_holds_changed_lines_to_the_floor_whatever_the_recorded_score(self) -> None:
        # Setup
        policy = dataclasses.replace(self.policy, recorded={"terminal": 40.0})
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            outcomes = [("terminal", "CaughtMutant")] * 6 + [("terminal", "MissedMutant")] * 4
            write_results(root, "mutants.out", outcomes)

            # Execute
            result = sm.score_pr(policy, root)

            # Assert
            self.assertFalse(result.passed)


if __name__ == "__main__":
    unittest.main()
