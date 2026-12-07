#!/usr/bin/env python3
"""How stable is the *blocking* set of a review campaign?

The campaigns in this directory were analyzed for anchors, Jaccard and
Krippendorff alpha over the whole finding set. That is not what a CI gate
uses. `errwise review` exits non-zero when any finding carries a priority in
`--fail-on` (default P0,P1) and is not downgraded to `P2-unverified`, so the
only set that decides a merge is:

    blocking = priority in fail-on and not unverified

This script measures that set instead. It answers three questions a customer
asks after the first month of use, none of which the anchor analysis answers:

  1. With `--runs N`, does the gate fire at all? (block rate)
  2. Which findings does it fire on, and how often does each of them survive?
     (anchor frequency inside the blocking set)
  3. Does the *reason* for the block change between runs? (status flips)

Anchors are grouped exactly as in `experiments/analyze_stability.py`: same
path, line distance <= window (default 5), connected components over all runs.

No network, no model call, no cost. Reads only `findings.scored.json` (falls
back to `findings.raw.json`, which has no priority and is reported as such).

Usage:
    analyze_blocking_stability.py agentic-run-* runs/run-* --json out.json
    analyze_blocking_stability.py --fail-on P0 dirs...      # P0-only gate
    analyze_blocking_stability.py --all-files dirs...       # no .rs filter
"""

from __future__ import annotations

import argparse
import collections
import itertools
import json
import os
import statistics
import sys

DEFAULT_FAIL_ON = ("P0", "P1")


def load_run(directory: str) -> tuple[list[dict], str]:
    """Return (findings, source_file). Prefers scored over raw."""
    for name in ("findings.scored.json", "findings.raw.json", "findings.json"):
        path = os.path.join(directory, name)
        if not os.path.exists(path):
            continue
        with open(path) as handle:
            data = json.load(handle)
        findings = data.get("findings", data) if isinstance(data, dict) else data
        return list(findings), name
    return [], "missing"


def blocking_filter(findings, fail_on, rs_only):
    out = []
    for f in findings:
        if f.get("priority") not in fail_on:
            continue
        if f.get("unverified"):
            # Downgraded by the policy (a P0/P1 rule whose decisive fact is
            # "unknown" becomes P2-unverified). Not a blocker.
            continue
        if rs_only and not str(f.get("path", "")).endswith(".rs"):
            continue
        out.append(f)
    return out


def cluster(runs: list[list[tuple[str, int]]], window: int):
    """Connected components over (path, line) with a line tolerance.

    runs[i] is the finding list of run i as (path, line_start) pairs.
    Returns a list of (key, sorted run indices, member tuples).
    """
    points = [(i, p, ln) for i, run in enumerate(runs) for (p, ln) in run]
    parent = list(range(len(points)))

    def find(a: int) -> int:
        while parent[a] != a:
            parent[a] = parent[parent[a]]
            a = parent[a]
        return a

    for a in range(len(points)):
        for b in range(a + 1, len(points)):
            if points[a][1] != points[b][1]:
                continue
            if abs(points[a][2] - points[b][2]) <= window:
                ra, rb = find(a), find(b)
                if ra != rb:
                    parent[rb] = ra

    groups: dict[int, dict] = {}
    for idx, (run, path, line) in enumerate(points):
        root = find(idx)
        g = groups.setdefault(root, {"path": path, "runs": set(), "lines": set()})
        g["runs"].add(run)
        g["lines"].add(line)
    out = []
    for g in groups.values():
        out.append(((g["path"], min(g["lines"])), sorted(g["runs"]), sorted(g["lines"])))
    out.sort(key=lambda t: (-len(t[1]), t[0]))
    return out


def within_run_dedup(findings, window: int):
    """Collapse findings of one run into (path, line) keys, 5-line window.

    Mirrors what the tool itself does with --runs: findings in one run that
    describe the same site are one finding, not three.
    """
    keys: list[tuple[str, int]] = []
    for f in sorted(findings, key=lambda x: (x["path"], x["line_start"])):
        path, line = f["path"], int(f["line_start"])
        if keys and keys[-1][0] == path and abs(keys[-1][1] - line) <= window:
            continue
        keys.append((path, line))
    return keys


def union_of(keysets, indices, window: int):
    """Union of the given runs, merged across runs with the same window."""
    merged: list[tuple[str, int]] = []
    for i in indices:
        for path, line in keysets[i]:
            if any(path == p and abs(line - l) <= window for p, l in merged):
                continue
            merged.append((path, line))
    return merged


def analyze(dirs, fail_on, window, expected_runs, rs_only, label):
    runs_raw, sources = [], []
    for d in dirs:
        findings, source = load_run(d)
        runs_raw.append(blocking_filter(findings, fail_on, rs_only))
        sources.append(source)

    keysets = [within_run_dedup(f, window) for f in runs_raw]
    per_run = [len(k) for k in keysets]
    per_run_findings = [len(f) for f in runs_raw]
    anchors = cluster(keysets, window)

    n = len(dirs)
    freq = collections.Counter(len(a[1]) for a in anchors)
    k = min(expected_runs, n)
    combos = list(itertools.combinations(range(n), k)) if k else []
    gate_sizes, gate_block, perm_coverage = [], 0, collections.Counter()
    for combo in combos:
        merged = union_of(keysets, combo, window)
        gate_sizes.append(len(merged))
        if merged:
            gate_block += 1
        covered = set()
        for path, line in merged:
            for key, runs_of_anchor, lines in anchors:
                if key[0] == path and any(abs(line - l) <= window for l in lines):
                    covered.add(key)
        for key in covered:
            perm_coverage[key] += 1

    report = {
        "label": label,
        "runs": n,
        "run_dirs": dirs,
        "sources": sorted(set(sources)),
        "fail_on": list(fail_on),
        "only_rs_files": rs_only,
        "window": window,
        "blocking_findings_per_run": per_run_findings,
        "blocking_sites_per_run": per_run,
        "blocking_anchors": len(anchors),
        "anchor_frequency": {str(x): freq.get(x, 0) for x in range(1, n + 1)},
        "anchors_in_all_runs": freq.get(n, 0),
        "anchors_in_at_least_three": sum(v for x, v in freq.items() if x >= 3),
        "anchor_list": [
            {
                "path": key[0],
                "line": key[1],
                f"runs_of_{n}": len(runs_of_anchor),
                "runs": [i + 1 for i in runs_of_anchor],
                "in_permutations": perm_coverage.get(key, 0),
                "permutations_total": len(combos),
            }
            for key, runs_of_anchor, _ in anchors
        ],
        "expected_runs_in_gate": k,
        "permutations": len(combos),
        "gate_size": {
            "min": min(gate_sizes) if gate_sizes else 0,
            "median": statistics.median(gate_sizes) if gate_sizes else 0,
            "max": max(gate_sizes) if gate_sizes else 0,
            "mean": round(statistics.mean(gate_sizes), 2) if gate_sizes else 0,
        },
        "gate_blocks": f"{gate_block}/{len(combos)}",
        "gate_never_blocks": gate_block == 0,
    }
    return report, anchors, runs_raw, keysets


def status_flips(runs_raw, anchors, fail_on: set[str], window: int):
    """On anchors seen by >=2 runs: does the *reason* (priority/unverified)
    change between runs? A gate that blocks a different thing each run."""
    multi = [a for a in anchors if len(a[1]) >= 2]
    prio_diff, block_diff = 0, 0
    for key, runs_of_anchor, lines in multi:
        by_run: dict[int, set[tuple[str, bool]]] = collections.defaultdict(set)
        for run in runs_of_anchor:
            for f in runs_raw[run]:
                if f["path"] != key[0]:
                    continue
                if abs(int(f["line_start"]) - key[1]) <= window:
                    by_run[run].add((f["priority"], bool(f.get("unverified"))))
        if not by_run:
            continue
        prios = {p for s in by_run.values() for p, _ in s}
        blocking = {p in fail_on and not u for s in by_run.values() for p, u in s}
        if len(prios) > 1:
            prio_diff += 1
        if len(blocking) > 1:
            block_diff += 1
    return {
        "anchors_seen_by_two_or_more_runs": len(multi),
        "priority_differs": prio_diff,
        "priority_differs_share": round(prio_diff / len(multi), 3) if multi else None,
        "blocking_status_differs": block_diff,
        "blocking_status_differs_share": round(block_diff / len(multi), 3) if multi else None,
    }


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("dirs", nargs="+", help="run directories containing findings.scored.json")
    ap.add_argument("--fail-on", default=",".join(DEFAULT_FAIL_ON), help="comma-separated blocking priorities")
    ap.add_argument("--window", type=int, default=5, help="line tolerance for one anchor")
    ap.add_argument("--expected-runs", type=int, default=3, help="runs the CI performs (union size)")
    ap.add_argument("--all-files", action="store_true", help="do not restrict to .rs files")
    ap.add_argument("--json", help="write the full report here")
    ap.add_argument("--label", default=None, help="campaign label for the report")
    args = ap.parse_args(argv)

    fail_on = tuple(p.strip() for p in args.fail_on.split(",") if p.strip())
    dirs = [d.rstrip("/") for d in args.dirs]
    label = args.label or os.path.basename(os.path.dirname(os.path.commonpath(dirs))) or "campaign"

    report, anchors, runs_raw, _ = analyze(
        dirs, fail_on, args.window, args.expected_runs, not args.all_files, label
    )
    report["status_stability"] = status_flips(runs_raw, anchors, set(fail_on), args.window)

    print(f"=== {label}: blocking set (fail-on {','.join(fail_on)}"
          f"{'' if args.all_files else ', .rs only'}), {report['runs']} runs")
    print(f"blocking findings per run : {report['blocking_findings_per_run']}")
    print(f"blocking sites per run    : {report['blocking_sites_per_run']}")
    print(f"distinct blocking anchors : {report['blocking_anchors']} "
          f"(frequency 1..{report['runs']}: "
          f"{[report['anchor_frequency'][str(i)] for i in range(1, report['runs'] + 1)]})")
    print(f"in >=3 of {report['runs']} runs     : {report['anchors_in_at_least_three']}")
    g = report["gate_size"]
    print(f"{report['expected_runs_in_gate']}-run union (CI gate)   : "
          f"min {g['min']}  median {g['median']}  mean {g['mean']}  max {g['max']}")
    print(f"gate blocks               : {report['gate_blocks']} of {report['permutations']} permutations")
    s = report["status_stability"]
    if s["anchors_seen_by_two_or_more_runs"]:
        print(f"flips on shared anchors   : priority {s['priority_differs']}"
              f"/{s['anchors_seen_by_two_or_more_runs']}"
              f" ({s['priority_differs_share']:.0%}), blocking status "
              f"{s['blocking_status_differs']}/{s['anchors_seen_by_two_or_more_runs']}"
              f" ({s['blocking_status_differs_share']:.0%})")
    print("anchors (frequency | permutations | site):")
    for a in report["anchor_list"]:
        print(f"  {a[f'runs_of_{report['runs']}']}/{report['runs']} | "
              f"{a['in_permutations']}/{a['permutations_total']} | {a['path']}:{a['line']}")

    if args.json:
        with open(args.json, "w") as handle:
            json.dump(report, handle, indent=2, sort_keys=True)
            handle.write("\n")
        print(f"written: {args.json}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
