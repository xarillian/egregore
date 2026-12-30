#!/usr/bin/env python3
"""Plan and score cargo-mutants runs against .cargo/mutants-policy.toml."""

from __future__ import annotations

import argparse
import dataclasses
import json
import math
import pathlib
import re
import subprocess
import sys
import tomllib

MAX_SUMMARY_MISSED_LINES = 500

# The artifact a weekly job uploads, such as `mutants-subsystem-Swarm` or `mutants-subsystem-Ui-shard-0-of-8`.
RESULTS_NAME = re.compile(r"mutants-subsystem-(?P<subsystem>.+?)(-shard-(?P<shard>\d+)-of-(?P<shards>\d+))?")


@dataclasses.dataclass(frozen=True)
class Policy:
    baseline_floor: float
    pr_min_viable: int
    pr_max_mutants: dict[str, int]
    pr_mutants_per_shard: dict[str, int]
    subsystems: dict[str, tuple[str, ...]]
    excluded_packages: frozenset[str]
    packages: dict[str, float]
    recorded: dict[str, float]

    def floor_for(self, package: str) -> float:
        return self.packages.get(package, self.baseline_floor)

    def weekly_floor_for(self, package: str) -> float:
        """Returns the score the whole package must keep, which is below its floor while its tests catch up."""
        return self.recorded.get(package, self.floor_for(package))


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
        pr_max_mutants={name: int(most) for name, most in raw["pr_max_mutants"].items()},
        pr_mutants_per_shard={name: int(most) for name, most in raw["pr_mutants_per_shard"].items()},
        subsystems={name: tuple(dirs) for name, dirs in raw.get("subsystems", {}).items()},
        excluded_packages=frozenset(defaults.get("excluded_packages", [])),
        packages=packages,
        recorded={name: float(score) for name, score in raw.get("recorded", {}).items()},
    )


def packages_for_subsystem(policy: Policy, subsystem: str, metadata: dict[str, object]) -> list[str]:
    workspace_root = pathlib.Path(str(metadata["workspace_root"]))
    directories = policy.subsystems.get(subsystem.lower(), ())
    matched: list[str] = []
    for pkg in metadata.get("packages", []):
        if not isinstance(pkg, dict):
            continue
        name = str(pkg["name"])
        if name in policy.excluded_packages:
            continue
        manifest = pathlib.Path(str(pkg["manifest_path"]))
        try:
            rel = manifest.relative_to(workspace_root)
        except ValueError:
            continue
        if any(rel.is_relative_to(directory) for directory in directories):
            matched.append(name)
    return sorted(matched)


def subsystem_package_args(policy: Policy, subsystem: str, metadata: dict[str, object]) -> list[str]:
    packages = packages_for_subsystem(policy, subsystem, metadata)
    if not packages:
        raise ValueError(f"no tracked packages found for subsystem {subsystem!r}")
    return [item for package in packages for item in ("-p", package)]


def sampling_divisor(policy: Policy, workspace: str, mutant_count: int) -> int:
    """Returns `n` when a run takes one mutant in `n`, which keeps it within the budget of `workspace`."""
    return max(1, math.ceil(mutant_count / policy.pr_max_mutants[workspace]))


def plan_pr_run(policy: Policy, workspace: str, mutant_count: int, shard: str = "0/1") -> dict[str, object]:
    """Plans one `shard` of the run, such as `2/4`. Together, the shards run the mutants that `0/1` would."""
    index, shards = (int(part) for part in shard.split("/"))
    divisor = sampling_divisor(policy, workspace, mutant_count)
    if index * divisor >= mutant_count:
        return {
            "run": False,
            "mutant_count": 0,
            "shard_arg": "",
            "capped_warning": "",
        }
    capped_warning = (
        f"Diff matched {mutant_count} mutants, exceeding the budget ({policy.pr_max_mutants[workspace]}); sampling shard 0/{divisor}."
        if divisor > 1
        else ""
    )
    return {
        "run": True,
        "mutant_count": mutant_count,
        "shard_arg": f"{index * divisor}/{shards * divisor}" if shards * divisor > 1 else "",
        "capped_warning": capped_warning,
    }


def pr_shards(policy: Policy, mutant_counts: dict[str, int]) -> list[dict[str, object]]:
    """Returns one matrix entry for each job that a pull request needs, and none for a workspace without mutants."""
    entries: list[dict[str, object]] = []
    for workspace, mutant_count in mutant_counts.items():
        run = math.ceil(mutant_count / sampling_divisor(policy, workspace, mutant_count))
        shards = math.ceil(run / policy.pr_mutants_per_shard[workspace])
        entries.extend({"workspace": workspace, "shard": shard, "shards": shards} for shard in range(shards))
    return entries


def mutant_count_of(argument: str) -> tuple[str, int]:
    """Reads a workspace and its mutant count, such as `ui=134`."""
    workspace, _, count = argument.partition("=")
    return workspace, int(count)


def collect_outcomes(results_dir: pathlib.Path) -> tuple[list[pathlib.Path], list[str], list[str]]:
    outcome_files = sorted(results_dir.glob("**/outcomes.json"))
    shards_found: dict[str, set[int]] = {}
    shards_expected: dict[str, int] = {}
    for path in outcome_files:
        if name := RESULTS_NAME.fullmatch(path.parent.name):
            subsystem = name["subsystem"].lower()
            shards_found.setdefault(subsystem, set()).add(int(name["shard"] or 0))
            shards_expected[subsystem] = int(name["shards"] or 1)
    # A subsystem without all of its shards counts as missing, since the rest would score only part of it.
    subsystems_found = [name for name, shards in shards_found.items() if len(shards) == shards_expected[name]]
    missed_lines: list[str] = []
    for missed_file in sorted(results_dir.glob("**/missed.txt")):
        for line in missed_file.read_text(encoding="utf-8").splitlines():
            stripped = line.strip()
            if stripped:
                missed_lines.append(stripped)
    missed_lines.sort()
    return outcome_files, sorted(subsystems_found), missed_lines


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
        lines.append(f"... {remaining} more missed mutants in workflow artifacts ...")
    lines.append("```")
    return lines


def raise_recorded_score(policy: Policy, package: str, score: float) -> str:
    if score >= policy.floor_for(package):
        return "Remove its [recorded] line, so that its floor applies."
    return f"Raise its [recorded] line to {math.floor(score)}."


def score_weekly(policy: Policy, results_dir: pathlib.Path) -> ScoreResult:
    outcome_files, subsystems_found, missed_lines = collect_outcomes(results_dir)
    per_package = aggregate_by_package(outcome_files)
    failures: list[str] = []
    warnings: list[str] = []

    expected_subsystems = list(policy.subsystems)
    if expected_subsystems:
        missing = [p for p in expected_subsystems if p not in subsystems_found]
        if missing:
            failures.append(
                f"Missing outcomes from subsystem jobs: {', '.join(missing)} "
                f"({len(subsystems_found)} of {len(expected_subsystems)} completed)."
            )

    rows: list[tuple[str, float, Counts, str]] = []
    total = Counts()
    for pkg in sorted(per_package):
        if pkg in policy.excluded_packages:
            continue
        counts = per_package[pkg]
        total.add(counts)
        floor = policy.weekly_floor_for(pkg)
        if pkg not in policy.packages:
            warnings.append(
                f"Package `{pkg}` is missing from .cargo/mutants-policy.toml; "
                f"evaluated against baseline floor ({floor:.0f}%)."
            )
        if pkg in policy.recorded and counts.score > floor:
            warnings.append(
                f"`{pkg}` scored {counts.score:.2f}%, above the {floor:g}% that [recorded] holds. "
                f"{raise_recorded_score(policy, pkg, counts.score)}"
            )
        if counts.viable == 0:
            status = "SKIP"
        elif counts.score >= floor:
            status = "PASS"
        else:
            status = "FAIL"
            failures.append(f"`{pkg}` scored {counts.score:.2f}% (floor {floor:.0f}%).")
        rows.append((pkg, floor, counts, status))

    reported = len(subsystems_found) if expected_subsystems else len(outcome_files)
    total_groups = len(expected_subsystems) if expected_subsystems else len(outcome_files)
    md: list[str] = [
        f"## Weekly mutation score: {total.score:.2f}% ({reported}/{total_groups} subsystems)",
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


def score_pr(policy: Policy, results_dir: pathlib.Path, warning_banner: str = "") -> ScoreResult:
    outcome_files, _, missed_lines = collect_outcomes(results_dir)
    per_package = aggregate_by_package(outcome_files)
    failures: list[str] = []
    warnings: list[str] = []
    if warning_banner:
        warnings.append(warning_banner)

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
        for warning in warnings:
            md.append(f"> Warning: {warning}")
        return ScoreResult(
            passed=True,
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

    plan_cmd = subparsers.add_parser("plan-pr", help="Plan a PR diff run, or one shard of it.")
    plan_cmd.add_argument("--policy", type=pathlib.Path, required=True)
    plan_cmd.add_argument("--workspace", required=True)
    plan_cmd.add_argument("--mutant-count", type=int, required=True)
    plan_cmd.add_argument("--shard", default="0/1")
    plan_cmd.add_argument("--github-output", type=pathlib.Path)

    shards_cmd = subparsers.add_parser("pr-shards", help="List the jobs a PR diff run needs.")
    shards_cmd.add_argument("--policy", type=pathlib.Path, required=True)
    shards_cmd.add_argument("--mutants", type=mutant_count_of, action="append", required=True)
    shards_cmd.add_argument("--github-output", type=pathlib.Path)

    subsystem_cmd = subparsers.add_parser("subsystem-packages", help="List tracked Cargo packages in one subsystem.")
    subsystem_cmd.add_argument("--policy", type=pathlib.Path, required=True)
    subsystem_cmd.add_argument("--subsystem", required=True)
    subsystem_cmd.add_argument("--manifest-path", type=pathlib.Path, default=pathlib.Path("Cargo.toml"))

    score_cmd = subparsers.add_parser("score", help="Score uploaded cargo-mutants results.")
    score_cmd.add_argument("--mode", choices=("weekly", "pr"), required=True)
    score_cmd.add_argument("--policy", type=pathlib.Path, required=True)
    score_cmd.add_argument("--results-dir", type=pathlib.Path, required=True)
    score_cmd.add_argument("--warning", default="")
    score_cmd.add_argument("--summary-file", type=pathlib.Path)

    args = parser.parse_args(argv)
    policy = load_policy(args.policy)

    if args.command == "plan-pr":
        plan = plan_pr_run(policy, args.workspace, args.mutant_count, args.shard)
        if args.github_output:
            write_github_output(args.github_output, plan)
        print(json.dumps(plan))
        return 0

    if args.command == "pr-shards":
        shards = pr_shards(policy, dict(args.mutants))
        workspaces = list(dict.fromkeys(entry["workspace"] for entry in shards))
        if args.github_output:
            write_github_output(args.github_output, {"shards": shards, "workspaces": workspaces})
        print(json.dumps(shards))
        return 0

    if args.command == "subsystem-packages":
        raw = subprocess.check_output(
            ["cargo", "metadata", "--no-deps", "--format-version", "1", "--manifest-path", str(args.manifest_path)],
            text=True,
        )
        try:
            package_args = subsystem_package_args(policy, args.subsystem, json.loads(raw))
        except ValueError as err:
            print(f"ERROR: {err}", file=sys.stderr)
            return 1
        print(" ".join(package_args))
        return 0

    if args.mode == "weekly":
        result = score_weekly(policy, args.results_dir)
    else:
        result = score_pr(policy, args.results_dir, warning_banner=args.warning)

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
