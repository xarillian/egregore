#!/usr/bin/env python3
"""Print where one shard spent its time. Only the tester branch of #759 has this file."""

import collections
import json
import pathlib
import re
import sys

root = pathlib.Path(sys.argv[1])
totals = collections.defaultdict(lambda: collections.defaultdict(float))
counts = collections.Counter()
for outcome in json.loads((root / "outcomes.json").read_text())["outcomes"]:
    counts[outcome["summary"]] += 1
    for phase in outcome["phase_results"]:
        totals[outcome["summary"]][phase["phase"]] += phase["duration"]
for summary, phases in totals.items():
    parts = ", ".join(f"{name} {seconds:.0f}s ({seconds / counts[summary]:.1f}s each)" for name, seconds in phases.items())
    print(f"TIMES {summary} x{counts[summary]}: {parts}")
for outcome in json.loads((root / "outcomes.json").read_text())["outcomes"]:
    if isinstance(outcome["scenario"], dict):
        phases = " ".join(f"{phase['phase']} {phase['duration']:.0f}s" for phase in outcome["phase_results"])
        log = re.sub(r"\x1b\[[0-9;]*m", "", (root / outcome["log_path"]).read_text(errors="replace"))
        failed = sorted(set(re.findall(r"(?:FAIL|TRY 3 FAIL|TIMEOUT) \[\s*[\d.]+s\].*", log)))[:4]
        print(f"TIMES mutant {phases} {outcome['scenario']['Mutant']['name']} :: {failed}")
tests = []
for line in re.sub(r"\x1b\[[0-9;]*m", "", (root / "log" / "baseline.log").read_text(errors="replace")).splitlines():
    if found := re.search(r"PASS \[\s*([\d.]+)s\]\s+(?:\(.*?\)\s+)?(.*)", line):
        tests.append((float(found[1]), found[2]))
tests.sort(reverse=True)
print(f"TIMES baseline: {len(tests)} tests, {sum(t for t, _ in tests):.0f}s of test time")
for seconds, name in tests[:45]:
    print(f"TIMES {seconds:.2f}s {name}")
for log in ("baseline.log",):
    for line in (root / "log" / log).read_text(errors="replace").splitlines():
        if re.search(r"Compiling|Finished|Summary|Starting", line):
            print("TIMES", line)
