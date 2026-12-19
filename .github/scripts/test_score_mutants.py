#!/usr/bin/env python3
"""Unit tests for .github/scripts/score_mutants.py."""

from __future__ import annotations

import json
import pathlib
import tempfile
import unittest

import score_mutants as sm

REPO_POLICY = pathlib.Path(__file__).resolve().parents[2] / ".cargo" / "mutants-policy.toml"


def write_shard(root: pathlib.Path, name: str, outcomes: list[tuple[str, str]], missed: list[str] | None = None) -> None:
    shard_dir = root / name
    shard_dir.mkdir(parents=True, exist_ok=True)
    payload = {
        "outcomes": [
            {"scenario": {"Mutant": {"package": pkg}}, "summary": summary}
            for pkg, summary in outcomes
        ]
    }
    (shard_dir / "outcomes.json").write_text(json.dumps(payload), encoding="utf-8")
    if missed:
        (shard_dir / "missed.txt").write_text("\n".join(missed) + "\n", encoding="utf-8")


class ScoreMutantsTests(unittest.TestCase):
    def setUp(self) -> None:
        self.policy = sm.load_policy(REPO_POLICY)

    def test_plan_pr_skips_zero_mutants_and_caps_shards(self) -> None:
        # Setup / Execute
        zero = sm.plan_pr_run(self.policy, 0)
        small = sm.plan_pr_run(self.policy, 40)
        medium = sm.plan_pr_run(self.policy, 600)
        huge = sm.plan_pr_run(self.policy, 5000)

        # Assert
        self.assertFalse(zero["run"])
        self.assertEqual(zero["shards"], [])
        self.assertTrue(small["run"])
        self.assertEqual(small["shards"], [0])
        self.assertEqual(small["total_shards"], 1)
        self.assertEqual(medium["shards"], [0, 1, 2])
        self.assertEqual(medium["total_shards"], 3)
        self.assertEqual(huge["total_shards"], self.policy.pr_max_shards)
        self.assertTrue(huge["capped_warning"])

    def test_pr_small_diff_is_advisory_even_below_floor(self) -> None:
        # Setup
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            write_shard(
                root,
                "pr-mutants-shard-0",
                [("egregore-contracts", "CaughtMutant"), ("egregore-contracts", "MissedMutant")],
                missed=["foundation/contracts/src/lib.rs:10: missed"],
            )

            # Execute
            result = sm.score_pr(self.policy, root, expected_shards=1)

            # Assert
            self.assertTrue(result.passed)
            self.assertIn("Advisory only", result.summary_markdown)
            self.assertIn("foundation/contracts/src/lib.rs:10: missed", result.summary_markdown)

    def test_pr_enforces_tier1_floor_when_ten_or_more_viable(self) -> None:
        # Setup: 9/10 caught = 90% in a 95% crate
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            outcomes = [("egregore-divining-rank", "CaughtMutant")] * 9 + [
                ("egregore-divining-rank", "MissedMutant")
            ]
            write_shard(root, "pr-mutants-shard-0", outcomes)

            # Execute
            result = sm.score_pr(self.policy, root, expected_shards=1)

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
            write_shard(root, "pr-mutants-shard-0", outcomes)

            # Execute
            result = sm.score_pr(self.policy, root, expected_shards=1)

            # Assert
            self.assertFalse(result.passed)
            self.assertEqual(len(result.failures), 1)
            self.assertIn("egregore-factory-rules", result.failures[0])

    def test_weekly_fails_below_shard_quorum_and_warns_above_quorum(self) -> None:
        # Setup
        with tempfile.TemporaryDirectory() as tmp:
            low_root = pathlib.Path(tmp) / "low"
            for i in range(43):
                write_shard(low_root, f"mutants-shard-{i}", [("egregore-contracts", "CaughtMutant")])
            ok_root = pathlib.Path(tmp) / "ok"
            for i in range(45):
                write_shard(ok_root, f"mutants-shard-{i}", [("egregore-contracts", "CaughtMutant")])

            # Execute
            low_result = sm.score_weekly(self.policy, low_root)
            ok_result = sm.score_weekly(self.policy, ok_root)

            # Assert
            self.assertFalse(low_result.passed)
            self.assertIn("minimum quorum", low_result.failures[0])
            self.assertTrue(ok_result.passed)
            self.assertIn("missing shards: 45, 46, 47", ok_result.warnings[0])

    def test_weekly_fails_when_any_package_is_under_floor(self) -> None:
        # Setup
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            for i in range(48):
                outcomes = [("egregore-contracts", "CaughtMutant")]
                if i < 38:
                    outcomes.append(("egregore-factory-forge", "CaughtMutant"))
                else:
                    outcomes.append(("egregore-factory-forge", "MissedMutant"))
                write_shard(root, f"mutants-shard-{i}", outcomes)

            # Execute
            result = sm.score_weekly(self.policy, root)

            # Assert
            self.assertFalse(result.passed)
            self.assertEqual(len(result.failures), 1)
            self.assertIn("egregore-factory-forge", result.failures[0])


if __name__ == "__main__":
    unittest.main()
