#!/usr/bin/env python3
"""Compare the arms of the controlled explore-prompt ablation.

The design is one variable: the compiled explore system prompt. Everything the
report depends on (repository tree, unit split, model, provider pin, policy,
schema, system prompt, step budget) must be identical across arms; only the
explore prompt hash may differ. The analysis refuses to report a prompt effect
if that does not hold.

Arms are given as explicit globs, because a legitimate arm may be recorded
elsewhere: the committed-prompt arm already exists as the earlier campaign's
agentic runs, so it does not have to be re-run to be the control.

Usage:
  analyze_prompt_ablation.py \
      --arm control='/home/lochmann/errwise-experiments/agentic-baseline-20261207/agentic-run-*' \
      --arm recall='/home/lochmann/errwise-experiments/prompt-ablation-20261207/recall-run-*' \
      [--baseline-errwise DIR] [--baseline-pi DIR] [--repo DIR] [--json OUT]

This measures detection, stability and cost. It does not measure precision: no
new anchor carries an adjudication label.
"""
from __future__ import annotations

import argparse
import glob as globlib
import itertools
import json
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
from analyze_stability import anchors, jaccard, load_run, union_keys  # noqa: E402

SHARED_FIELDS = (
    "repo_tree", "policy_sha256", "schema_sha256", "system_prompt_sha256",
    "requested_model", "provider_slug", "temperature", "max_unit_chars",
    "max_file_bytes", "max_units", "repo_head",
)


def parse_arm(spec: str) -> tuple[str, str]:
    if "=" not in spec:
        raise argparse.ArgumentTypeError("arm must be NAME=GLOB")
    name, pattern = spec.split("=", 1)
    if not name or not pattern:
        raise argparse.ArgumentTypeError("arm must be NAME=GLOB")
    return name, pattern


def run_dirs(pattern: str) -> list[Path]:
    dirs = [Path(p) for p in globlib.glob(pattern)]
    return sorted(
        (p for p in dirs if (p / "findings.scored.json").is_file()),
        key=lambda p: int(p.name.rsplit("-", 1)[-1]) if p.name.rsplit("-", 1)[-1].isdigit() else p.name,
    )


def arm_union(runs: list[dict], mapping: dict[tuple, tuple]) -> set[tuple]:
    return {mapping[key] for run in runs for key in anchors(run)}


def mean_or_none(values: list[float]) -> float | None:
    return sum(values) / len(values) if values else None


def run_cost(run_dir: Path) -> tuple[float, int, int]:
    data = json.loads((run_dir / "run.json").read_text())
    usage = data.get("usage") or []
    return (
        sum(float(call.get("cost") or 0.0) for call in usage),
        sum(int(call.get("total_tokens") or 0) for call in usage),
        int(data.get("duration_ms") or 0),
    )


def unit_stats(run_dir: Path) -> dict:
    rounds = reads = rejected = stalls = compactions = trunc = attempts = 0
    failed_units = 0
    per_unit = {}
    files_by_unit = {}
    for status_path in sorted((run_dir / "units").glob("unit-*/status.json")):
        data = json.loads(status_path.read_text())
        summary = data.get("summary") or {}
        rounds += int(summary.get("rounds") or 0)
        reads += int(summary.get("reads") or 0)
        rejected += int(summary.get("rejected_rounds") or 0)
        stalls += int(summary.get("stalls") or 0)
        compactions += int(summary.get("compactions") or 0)
        trunc += int(summary.get("truncated_rounds") or 0)
        attempts += len(data.get("attempts") or [])
        if data.get("status") != "ok":
            failed_units += 1
        unit = status_path.parent.name
        per_unit[unit] = {
            "status": data.get("status"),
            "summary": summary,
            "attempts": len(data.get("attempts") or []),
            "files": data.get("files") or [],
        }
        files_by_unit[unit] = data.get("files") or []
    return {
        "rounds": rounds,
        "reads": reads,
        "rejected_rounds": rejected,
        "stalls": stalls,
        "compactions": compactions,
        "truncated_rounds": trunc,
        "attempt_records": attempts,
        "failed_units": failed_units,
        "per_unit": per_unit,
        "files_by_unit": files_by_unit,
    }


def load_arm(pattern: str) -> dict:
    dirs = run_dirs(pattern)
    runs = [load_run(path) for path in dirs]
    costs = [run_cost(path) for path in dirs]
    stats = [unit_stats(path) for path in dirs]
    return {
        "dirs": dirs,
        "runs": runs,
        "cost": sum(c[0] for c in costs),
        "tokens": sum(c[1] for c in costs),
        "duration_ms": sum(c[2] for c in costs),
        "unit_stats": stats,
        "raw_findings": [
            len(json.loads((path / "findings.raw.json").read_text())["findings"])
            if (path / "findings.raw.json").is_file() else None
            for path in dirs
        ],
    }


def fmt(value, digits=3):
    if value is None:
        return "n/a"
    if isinstance(value, float):
        return f"{value:.{digits}f}"
    return str(value)


def pi_runs(path: Path) -> list[dict]:
    runs = []
    for run_dir in sorted(path.glob("pi-run-*"),
                          key=lambda p: int(p.name.rsplit("-", 1)[-1])):
        raw = json.loads((run_dir / "findings.json").read_text())
        runs.append({
            "name": run_dir.name,
            "findings": [
                {"path": f["path"], "line_start": f["line_start"],
                 "line_end": f["line_end"], "priority": str(f["priority"]),
                 "message": f.get("message", "")}
                for f in raw
            ],
        })
    return runs


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--arm", action="append", required=True, type=parse_arm,
                        help="NAME=GLOB, repeatable; the first is the reference arm")
    parser.add_argument("--baseline-errwise", type=Path,
                        default=Path.home() / "errwise-experiments/runs",
                        help="single-shot run-1..5, the other non-pi arm")
    parser.add_argument("--baseline-pi", type=Path,
                        help="pi campaign root with pi-run-1..5")
    parser.add_argument("--repo", type=Path,
                        default=Path("/home/lochmann/thegan-pinned-0d9c52a"),
                        help="frozen source tree for per-unit line counts")
    parser.add_argument("--json", type=Path)
    args = parser.parse_args()

    arms = {name: load_arm(pattern) for name, pattern in args.arm}
    if len(arms) < 2:
        print("at least two arms are required", file=sys.stderr)
        return 2
    empty = {name: pattern for (name, pattern), arm in zip(args.arm, arms.values())
             if not arm["runs"]}
    if empty:
        print(f"no complete runs for: {empty}", file=sys.stderr)
        return 2

    arm_names = list(arms)
    reference = arm_names[0]

    # Validity guard: exactly one variable may differ. A mismatch published as a
    # prompt effect would be worse than no result.
    condition_errors = []
    condition_values = {}
    for field in SHARED_FIELDS:
        values = {
            name: sorted({json.dumps(arm["runs"][i]["run"].get(field), sort_keys=True)
                          for i in range(len(arm["runs"]))})
            for name, arm in arms.items()
        }
        condition_values[field] = values
        combined = set().union(*map(set, values.values()))
        if len(combined) != 1 or any(len(v) != 1 for v in values.values()):
            condition_errors.append(f"{field} differs: {values}")
    prompt_hashes = {}
    for name, arm in arms.items():
        hashes = {run["run"].get("agentic_prompt_sha256") for run in arm["runs"]}
        prompt_hashes[name] = sorted(hashes)
        condition_values[f"{name}_agentic_prompt_sha256"] = sorted(hashes)
        if len(hashes) != 1:
            condition_errors.append(f"{name}: prompt changed within arm: {sorted(hashes)}")
    distinct = {tuple(v) for v in prompt_hashes.values()}
    if len(distinct) != len(arms):
        condition_errors.append("two arms share the same explore prompt hash")
    files_by_unit = {name: arm["unit_stats"][0]["files_by_unit"] for name, arm in arms.items()}
    if len({json.dumps(m, sort_keys=True) for m in files_by_unit.values()}) != 1:
        condition_errors.append("unit file membership differs between arms")

    print("condition check")
    for name in arm_names:
        print(f"  {name:8s} prompt {prompt_hashes[name][0]}  runs {len(arms[name]['runs'])}")
    if condition_errors:
        for error in condition_errors:
            print(f"  MISMATCH {error}")
        print("  refusing to report a prompt effect: more than one condition differs")
        return 3
    print("  one variable only: repo tree, units, model, policy, schema and "
          "system prompt match")
    print()

    # One canonical space across every arm; per-arm spaces would inflate
    # disagreement.
    all_runs = [run for arm in arms.values() for run in arm["runs"]]
    canonical, mapping = union_keys([key for run in all_runs for key in anchors(run)])
    unions = {name: arm_union(arm["runs"], mapping) for name, arm in arms.items()}
    run_sets = {name: [{mapping[key] for key in anchors(run)} for run in arm["runs"]]
                for name, arm in arms.items()}

    line_counts = {}
    for files in files_by_unit[reference].values():
        for path in files:
            source = args.repo / path
            if source.is_file():
                line_counts[path] = sum(1 for _ in source.open(errors="replace"))
    anchor_unit = {}
    for unit, files in files_by_unit[reference].items():
        for path in files:
            for key in canonical:
                if key[0] == path:
                    anchor_unit[key] = unit

    report = {
        "arms": {},
        "canonical_union": len(canonical),
        "condition_check": {"errors": condition_errors, "values": condition_values},
        "warning": "detection/stability/cost only; no precision claim without adjudication",
    }
    print("=== prompt ablation ===")
    print("arms: " + "; ".join(f"{n} = {p}" for n, p in args.arm))
    print()

    for name in arm_names:
        arm = arms[name]
        sets = run_sets[name]
        pairs = [jaccard(sets[i], sets[j])
                 for i, j in itertools.combinations(range(len(sets)), 2)]
        union = unions[name]
        stable = sum(1 for key in union if all(key in s for s in sets))
        once = sum(1 for key in union if sum(key in s for s in sets) == 1)
        by_unit = {}
        for key in union:
            by_unit[anchor_unit.get(key, "?")] = by_unit.get(anchor_unit.get(key, "?"), 0) + 1
        stats = arm["unit_stats"]
        arm_report = {
            "runs": len(arm["runs"]),
            "findings_per_run": [len(run["findings"]) for run in arm["runs"]],
            "raw_findings_per_run": arm["raw_findings"],
            "union_anchors": len(union),
            "in_all_runs": stable,
            "in_exactly_one_run": once,
            "within_jaccard_mean": mean_or_none(pairs),
            "within_jaccard_pairs": pairs,
            "cost_total": arm["cost"],
            "cost_per_run": arm["cost"] / len(arm["runs"]),
            "tokens_per_run": arm["tokens"] / len(arm["runs"]),
            "wall_seconds_per_run": arm["duration_ms"] / len(arm["runs"]) / 1000,
            "reads_per_run": [s["reads"] for s in stats],
            "rounds_per_run": [s["rounds"] for s in stats],
            "stalls": sum(s["stalls"] for s in stats),
            "rejected_rounds": sum(s["rejected_rounds"] for s in stats),
            "compactions": sum(s["compactions"] for s in stats),
            "truncated_rounds": sum(s["truncated_rounds"] for s in stats),
            "attempt_records": sum(s["attempt_records"] for s in stats),
            "failed_units": sum(s["failed_units"] for s in stats),
            "anchors_by_unit": by_unit,
        }
        report["arms"][name] = arm_report
        print(f"{name}: {len(arm['runs'])} runs")
        print(f"  findings/run   {arm_report['findings_per_run']}  raw {arm['raw_findings']}")
        print(f"  union anchors  {len(union)}  in all runs {stable}  in exactly one {once}")
        print(f"  within Jaccard {fmt(arm_report['within_jaccard_mean'])}  pairs "
              f"{[round(x, 3) for x in pairs]}")
        print(f"  cost/run       ${arm_report['cost_per_run']:.4f}"
              f"  tokens/run {arm_report['tokens_per_run']:.0f}"
              f"  wall/run {arm_report['wall_seconds_per_run']:.0f}s")
        print(f"  reads/run      {arm_report['reads_per_run']}")
        print(f"  rounds/run     {arm_report['rounds_per_run']}")
        print(f"  stalls {arm_report['stalls']}  rejected {arm_report['rejected_rounds']}"
              f"  compactions {arm_report['compactions']}  truncated {arm_report['truncated_rounds']}"
              f"  attempt records {arm_report['attempt_records']}"
              f"  failed units {arm_report['failed_units']}")
        print(f"  anchors/unit   {dict(sorted(by_unit.items()))}")
        print()

    for a, b in itertools.combinations(arm_names, 2):
        inter = unions[a] & unions[b]
        report.setdefault("between", {})[f"{a}_vs_{b}"] = {
            "shared": len(inter),
            f"{a}_only": len(unions[a] - unions[b]),
            f"{b}_only": len(unions[b] - unions[a]),
            f"{a}_covered_by_{b}": (len(inter) / len(unions[a])) if unions[a] else None,
            f"{b}_covered_by_{a}": (len(inter) / len(unions[b])) if unions[b] else None,
            "jaccard_mean": mean_or_none(
                [jaccard(x, y) for x in run_sets[a] for y in run_sets[b]]),
        }
        print(f"between {a} and {b}")
        print(f"  shared {len(inter)}  {a} only {len(unions[a] - unions[b])}"
              f"  {b} only {len(unions[b] - unions[a])}")
        print(f"  {a} covered by {b}: "
              f"{fmt(report['between'][f'{a}_vs_{b}'][f'{a}_covered_by_{b}'])}")
        print(f"  Jaccard mean {fmt(report['between'][f'{a}_vs_{b}']['jaccard_mean'])}")
        print()

    if args.baseline_pi and args.baseline_pi.is_dir():
        single_shot = []
        if args.baseline_errwise.is_dir():
            for path in sorted(args.baseline_errwise.glob("run-*"),
                               key=lambda p: int(p.name.rsplit("-", 1)[-1])):
                if (path / "findings.scored.json").is_file():
                    single_shot.append(load_run(path))
        pi = pi_runs(args.baseline_pi)
        _, joint_map = union_keys(
            [key for run in all_runs + single_shot + pi for key in anchors(run)])
        ss_union = arm_union(single_shot, joint_map) if single_shot else set()
        # The reference arm may itself be the old agentic campaign; only count
        # an anchor as pi-only if no Errwise arm reports it.
        errwise_union = set().union(*[arm_union(arm["runs"], joint_map)
                                      for arm in arms.values()])
        pi_union = arm_union(pi, joint_map)
        pi_only = pi_union - (errwise_union | ss_union)
        joint = {name: arm_union(arm["runs"], joint_map) for name, arm in arms.items()}
        report["against_pi"] = {
            "errwise_union": len(errwise_union),
            "single_shot_union": len(ss_union),
            "pi_union": len(pi_union),
            "pi_only": len(pi_only),
            "coverage": {name: (len(joint[name] & pi_only), len(pi_only)) for name in arm_names},
        }
        print("against the pi baseline (same canonical space)")
        print(f"  errwise union {len(errwise_union)}  single-shot {len(ss_union)}"
              f"  pi {len(pi_union)}  pi-only {len(pi_only)}")
        for name in arm_names:
            hit, total = report["against_pi"]["coverage"][name]
            print(f"  {name} covers pi-only: {hit}/{total}")
        print()

    print("Reminder: detection and stability only, not precision.")
    print("No new anchor has an adjudication label.")
    if args.json:
        args.json.write_text(json.dumps(report, indent=2, sort_keys=True) + "\n")
        print(f"json: {args.json}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())