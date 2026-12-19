#!/usr/bin/env python3
"""Plan and score cargo-mutants runs against .cargo/mutants-policy.toml."""

from __future__ import annotations

import argparse
import dataclasses
import json
import math
import pathlib
import re
import sys
import tomllib

MAX_SUMMARY_MISSED_LINES = 500
SHARD_DIR_RE = re.compile(r"shard-(\d+)$")


@dataclasses.dataclass(frozen=True)
class Policy:
    baseline_floor: float
    pr_min_viable: int
    pr_single_runner_cap: int
    pr_max_shards: int
    weekly_min_shards: int
    weekly_total_shards: int
    excluded_packages: frozenset[str]
    packages: dict[str, float]

    def floor_for(self, package: str) -> float:
        return self.packages.get(package, self.baseline_floor)


@dataclasses.dataclass
class Counts:
    caught: int = 0
    timeout: int = 0
    missed: int = 0
    unviable: int = 0

    @property
    def viable(self) -> int:
        return self.caught + self.timeout + self.missed

    @property
    def score(self) -> float:
        if self.viable == 0:
            return 100.0
        return math.floor(((self.caught + self.timeout) * 100.0 / self.viable) * 100.0) / 100.0

    def add(self, other: Counts) -> None:
        self.caught += other.caught
        self.timeout += other.timeout
        self.missed += other.missed
        self.unviable += other.unviable


@dataclasses.dataclass(frozen=True)
class ScoreResult:
    passed: bool
    summary_markdown: str
    failures: list[str]
    warnings: list[str]


def load_policy(path: pathlib.Path) -> Policy:
    with path.open("rb") as handle:
        raw = tomllib.load(handle)
    defaults = raw["defaults"]
    packages = {name: float(floor) for name, floor in raw.get("packages", {}).items()}
    return Policy(
        baseline_floor=float(defaults["baseline_floor"]),
        pr_min_viable=int(defaults["pr_min_viable"]),
        pr_single_runner_cap=int(defaults["pr_single_runner_cap"]),
        pr_max_shards=int(defaults["pr_max_shards"]),
        weekly_min_shards=int(defaults["weekly_min_shards"]),
        weekly_total_shards=int(defaults["weekly_total_shards"]),
        excluded_packages=frozenset(defaults.get("excluded_packages", [])),
        packages=packages,
    )


def plan_pr_run(policy: Policy, mutant_count: int) -> dict[str, object]:
    if mutant_count <= 0:
        return {
            "run": False,
            "shards": [],
            "total_shards": 0,
            "mutant_count": 0,
            "capped_warning": "",
        }
    if mutant_count <= policy.pr_single_runner_cap:
        shard_count = 1
    else:
        needed = math.ceil(mutant_count / policy.pr_single_runner_cap)
        shard_count = min(policy.pr_max_shards, needed)
    max_budget = policy.pr_single_runner_cap * policy.pr_max_shards
    capped_warning = ""
    if mutant_count > max_budget:
        capped_warning = (
            f"Diff matched {mutant_count} mutants, exceeding the "
            f"{policy.pr_max_shards}-shard target budget ({max_budget})."
        )
    return {
        "run": True,
        "shards": list(range(shard_count)),
        "total_shards": shard_count,
        "mutant_count": mutant_count,
        "capped_warning": capped_warning,
    }


def collect_shards(shards_dir: pathlib.Path) -> tuple[list[pathlib.Path], list[int], list[str]]:
    outcome_files = sorted(shards_dir.glob("**/outcomes.json"))
    shard_indices: list[int] = []
    for path in outcome_files:
        match = SHARD_DIR_RE.search(path.parent.name)
        if match:
            shard_indices.append(int(match.group(1)))
    missed_lines: list[str] = []
    for missed_file in sorted(shards_dir.glob("**/missed.txt")):
        for line in missed_file.read_text(encoding="utf-8").splitlines():
            stripped = line.strip()
            if stripped:
                missed_lines.append(stripped)
    missed_lines.sort()
    return outcome_files, sorted(set(shard_indices)), missed_lines


def aggregate_by_package(outcome_files: list[pathlib.Path]) -> dict[str, Counts]:
    per_package: dict[str, Counts] = {}
    summary_map = {
        "CaughtMutant": "caught",
        "MissedMutant": "missed",
        "Timeout": "timeout",
        "Unviable": "unviable",
    }
    for path in outcome_files:
        payload = json.loads(path.read_text(encoding="utf-8"))
        for outcome in payload.get("outcomes", []):
            scenario = outcome.get("scenario")
            if not isinstance(scenario, dict) or "Mutant" not in scenario:
                continue
            package = scenario["Mutant"]["package"]
            field = summary_map.get(outcome.get("summary"))
            if field is None:
                continue
            counts = per_package.setdefault(package, Counts())
            setattr(counts, field, getattr(counts, field) + 1)
    return per_package


def render_table(
    rows: list[tuple[str, float, Counts, str]],
    total_counts: Counts,
    total_floor_label: str,
) -> list[str]:
    lines = [
        "| Package | Floor | Caught | Timed out | Missed | Unviable | Viable | Score | Status |",
        "|---|---:|---:|---:|---:|---:|---:|---:|---|",
    ]
    for pkg, floor, counts, status in rows:
        lines.append(
            f"| `{pkg}` | {floor:.0f}% | {counts.caught} | {counts.timeout} | "
            f"{counts.missed} | {counts.unviable} | {counts.viable} | {counts.score:.2f}% | {status} |"
        )
    lines.append(
        f"| **Total** | {total_floor_label} | {total_counts.caught} | {total_counts.timeout} | "
        f"{total_counts.missed} | {total_counts.unviable} | {total_counts.viable} | {total_counts.score:.2f}% | - |"
    )
    return lines


def render_missed(missed_lines: list[str]) -> list[str]:
    if not missed_lines:
        return []
    lines = ["", "### Missed mutants", "", "```"]
    shown = missed_lines[:MAX_SUMMARY_MISSED_LINES]
    lines.extend(shown)
    if len(missed_lines) > MAX_SUMMARY_MISSED_LINES:
        remaining = len(missed_lines) - MAX_SUMMARY_MISSED_LINES
        lines.append(f"... {remaining} more missed mutants in shard artifacts ...")
    lines.append("```")
    return lines


def score_weekly(policy: Policy, shards_dir: pathlib.Path) -> ScoreResult:
    outcome_files, shard_indices, missed_lines = collect_shards(shards_dir)
    per_package = aggregate_by_package(outcome_files)
    failures: list[str] = []
    warnings: list[str] = []

    shard_count = len(outcome_files)
    if shard_count < policy.weekly_min_shards:
        failures.append(
            f"Only {shard_count} of {policy.weekly_total_shards} shards uploaded outcomes.json "
            f"(minimum quorum is {policy.weekly_min_shards})."
        )
    elif shard_count < policy.weekly_total_shards:
        missing = [idx for idx in range(policy.weekly_total_shards) if idx not in shard_indices]
        warnings.append(
            f"Completed {shard_count} of {policy.weekly_total_shards} shards "
            f"(missing shards: {', '.join(str(m) for m in missing)})."
        )

    rows: list[tuple[str, float, Counts, str]] = []
    total = Counts()
    for pkg in sorted(per_package):
        if pkg in policy.excluded_packages:
            continue
        counts = per_package[pkg]
        total.add(counts)
        floor = policy.floor_for(pkg)
        if pkg not in policy.packages:
            warnings.append(
                f"Package `{pkg}` is missing from .cargo/mutants-policy.toml; "
                f"evaluated against baseline floor ({floor:.0f}%)."
            )
        if counts.viable == 0:
            status = "SKIP"
        elif counts.score >= floor:
            status = "PASS"
        else:
            status = "FAIL"
            failures.append(f"`{pkg}` scored {counts.score:.2f}% (floor {floor:.0f}%).")
        rows.append((pkg, floor, counts, status))

    md: list[str] = [
        f"## Weekly mutation score: {total.score:.2f}% ({shard_count}/{policy.weekly_total_shards} shards)",
        "",
    ]
    if warnings:
        for warning in warnings:
            md.append(f"> Warning: {warning}")
        md.append("")
    if failures:
        for failure in failures:
            md.append(f"> Failure: {failure}")
        md.append("")
    md.extend(render_table(rows, total, "per-package"))
    md.extend(render_missed(missed_lines))
    return ScoreResult(passed=not failures, summary_markdown="\n".join(md) + "\n", failures=failures, warnings=warnings)


def score_pr(policy: Policy, shards_dir: pathlib.Path, expected_shards: int) -> ScoreResult:
    outcome_files, _, missed_lines = collect_shards(shards_dir)
    per_package = aggregate_by_package(outcome_files)
    failures: list[str] = []
    warnings: list[str] = []

    if expected_shards > 0 and len(outcome_files) < expected_shards:
        failures.append(
            f"Only {len(outcome_files)} of {expected_shards} PR shards uploaded outcomes.json."
        )

    rows: list[tuple[str, float, Counts, str]] = []
    total = Counts()
    touched_floors: list[float] = []
    for pkg in sorted(per_package):
        if pkg in policy.excluded_packages:
            continue
        counts = per_package[pkg]
        if counts.viable == 0 and counts.unviable == 0:
            continue
        total.add(counts)
        floor = policy.floor_for(pkg)
        if counts.viable > 0:
            touched_floors.append(floor)
        if pkg not in policy.packages:
            warnings.append(
                f"Package `{pkg}` is missing from .cargo/mutants-policy.toml; "
                f"evaluated against baseline floor ({floor:.0f}%)."
            )
        rows.append((pkg, floor, counts, "PENDING"))

    if total.viable == 0:
        md = ["## Pull request mutation score: no viable mutants in diff", ""]
        if failures:
            for failure in failures:
                md.append(f"> Failure: {failure}")
        return ScoreResult(
            passed=not failures,
            summary_markdown="\n".join(md) + "\n",
            failures=failures,
            warnings=warnings,
        )

    combined_floor = min(touched_floors) if touched_floors else policy.baseline_floor
    advisory = total.viable < policy.pr_min_viable
    final_rows: list[tuple[str, float, Counts, str]] = []
    for pkg, floor, counts, _ in rows:
        if advisory or counts.viable < policy.pr_min_viable:
            status = "ADVISORY" if counts.score < floor else "PASS"
        elif counts.score >= floor:
            status = "PASS"
        else:
            status = "FAIL"
            failures.append(f"`{pkg}` scored {counts.score:.2f}% in diff (floor {floor:.0f}%).")
        final_rows.append((pkg, floor, counts, status))

    if not advisory and total.score < combined_floor:
        failures.append(
            f"Combined diff scored {total.score:.2f}% across {total.viable} viable mutants "
            f"(floor {combined_floor:.0f}%)."
        )

    mode_label = "advisory" if advisory else f"floor {combined_floor:.0f}%"
    md = [f"## Pull request mutation score: {total.score:.2f}% ({mode_label})", ""]
    if advisory:
        md.append(
            f"> Advisory only: {total.viable} viable mutants in diff "
            f"(enforcement starts at {policy.pr_min_viable})."
        )
        md.append("")
    if warnings:
        for warning in warnings:
            md.append(f"> Warning: {warning}")
        md.append("")
    if failures:
        for failure in failures:
            md.append(f"> Failure: {failure}")
        md.append("")
    md.extend(render_table(final_rows, total, f"{combined_floor:.0f}%"))
    md.extend(render_missed(missed_lines))
    return ScoreResult(passed=not failures, summary_markdown="\n".join(md) + "\n", failures=failures, warnings=warnings)


def write_github_output(output_path: pathlib.Path, values: dict[str, object]) -> None:
    lines = []
    for key, value in values.items():
        if isinstance(value, bool):
            encoded = "true" if value else "false"
        elif isinstance(value, (list, dict)):
            encoded = json.dumps(value)
        else:
            encoded = str(value)
        lines.append(f"{key}={encoded}")
    with output_path.open("a", encoding="utf-8") as handle:
        handle.write("\n".join(lines) + "\n")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Plan and score cargo-mutants runs.")
    subparsers = parser.add_subparsers(dest="command", required=True)

    plan_cmd = subparsers.add_parser("plan-pr", help="Plan shard matrix for a PR diff run.")
    plan_cmd.add_argument("--policy", type=pathlib.Path, required=True)
    plan_cmd.add_argument("--mutant-count", type=int, required=True)
    plan_cmd.add_argument("--github-output", type=pathlib.Path)

    score_cmd = subparsers.add_parser("score", help="Score uploaded cargo-mutants shard artifacts.")
    score_cmd.add_argument("--mode", choices=("weekly", "pr"), required=True)
    score_cmd.add_argument("--policy", type=pathlib.Path, required=True)
    score_cmd.add_argument("--shards-dir", type=pathlib.Path, required=True)
    score_cmd.add_argument("--expected-shards", type=int, default=0)
    score_cmd.add_argument("--summary-file", type=pathlib.Path)

    args = parser.parse_args(argv)
    policy = load_policy(args.policy)

    if args.command == "plan-pr":
        plan = plan_pr_run(policy, args.mutant_count)
        if args.github_output:
            write_github_output(args.github_output, plan)
        print(json.dumps(plan))
        return 0

    if args.mode == "weekly":
        result = score_weekly(policy, args.shards_dir)
    else:
        result = score_pr(policy, args.shards_dir, args.expected_shards)

    if args.summary_file:
        with args.summary_file.open("a", encoding="utf-8") as handle:
            handle.write(result.summary_markdown)
    else:
        print(result.summary_markdown)

    if not result.passed:
        for failure in result.failures:
            print(f"ERROR: {failure}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
