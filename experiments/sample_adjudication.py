#!/usr/bin/env python3
"""Draw the stratified adjudication sample for the agentic-vs-baseline run.

Agreement between two reviewers is not quality: two tools can agree on the
same wrong thing, and a tool that reports three times as many anchors overlaps
with itself more by construction. This script turns anchors into something that
can be *judged*.

Strata (fixed in docs/agentic-vs-baseline.md before the sample was drawn):

  1. shared_all   - the anchor is in the union of all three arms
  2. single_only  - single-shot reports it, neither agentic nor pi does
  3. agentic_only - agentic reports it, neither single-shot nor pi does
  4. pi_only      - pi reports it, neither Errwise arm does

The point of the strata is that "the loop finds more" and "the loop finds more
*that is real*" are different claims. Stratum 4 is where the cross-tool
baseline's recall argument lives; stratum 3 is where the agentic mode's does.

Each sampled anchor carries every finding message attached to it, so the
adjudicator judges the claim and not a summary of it. Labels are written back
into the same file by hand or by a judging pass; the sampling rule and the
seed are recorded so the draw can be repeated exactly.

Usage:
  sample_adjudication.py --out sample.json [--per-stratum 12] [--seed 7]
"""

from __future__ import annotations

import argparse
import json
import random
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from analyze_stability import anchors, union_keys  # noqa: E402

DEFAULT_PER_STRATUM = 12


def load_errwise(path: Path) -> dict:
    scored = json.loads((path / "findings.scored.json").read_text())
    return {
        "findings": [
            {
                "path": f["path"],
                "line_start": f["line_start"],
                "line_end": f["line_end"],
                "priority": f["priority"],
                "pattern_id": f.get("pattern_id"),
                "message": f.get("message", ""),
            }
            for f in scored["findings"]
        ]
    }


def load_pi(path: Path) -> dict:
    findings = json.loads((path / "findings.json").read_text())
    return {
        "findings": [
            {
                "path": f["path"],
                "line_start": f["line_start"],
                "line_end": f["line_end"],
                "priority": f["priority"],
                "pattern_id": None,
                "message": f.get("message", ""),
            }
            for f in findings
        ]
    }


def arm_union(runs: list[dict], canonical_map: dict) -> set:
    """Canonical anchor set of one arm inside the shared space."""
    return {canonical_map[key] for run in runs for key in anchors(run).keys()}


def messages_for(runs: list[dict], canonical_map: dict, anchor: tuple) -> list[dict]:
    """Every finding message that landed on this anchor, from every run."""
    seen: set[str] = set()
    out: list[dict] = []
    for index, run in enumerate(runs, start=1):
        for finding in run["findings"]:
            key = (finding["path"], finding["line_start"])
            if canonical_map.get(key) != anchor:
                continue
            text = finding["message"].strip()
            if not text or text in seen:
                continue
            seen.add(text)
            out.append(
                {
                    "arm_run": index,
                    "priority": finding["priority"],
                    "pattern_id": finding["pattern_id"],
                    "message": text,
                }
            )
    return out


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--errwise", nargs="+", required=True, type=Path)
    parser.add_argument("--agentic", nargs="+", required=True, type=Path)
    parser.add_argument("--pi", nargs="+", required=True, type=Path)
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--per-stratum", type=int, default=DEFAULT_PER_STRATUM)
    parser.add_argument("--seed", type=int, default=7)
    args = parser.parse_args()

    ss_runs = [load_errwise(p) for p in args.errwise]
    ag_runs = [load_errwise(p) for p in args.agentic]
    pi_runs = [load_pi(p) for p in args.pi]

    # One canonical anchor space for all three arms. Cutting the strata out of
    # three separately canonicalised spaces would make "agentic only" mean
    # "agentic only under agentic's own line tolerance", which is not the
    # question and can put the same anchor in two strata at once.
    all_keys = [key for runs in (ss_runs, ag_runs, pi_runs) for run in runs for key in anchors(run).keys()]
    canonical, canonical_map = union_keys(all_keys)

    ss_set = arm_union(ss_runs, canonical_map)
    ag_set = arm_union(ag_runs, canonical_map)
    pi_set = arm_union(pi_runs, canonical_map)

    strata = {
        "shared_all": sorted(ss_set & ag_set & pi_set),
        "single_only": sorted(ss_set - ag_set - pi_set),
        "agentic_only": sorted(ag_set - ss_set - pi_set),
        "pi_only": sorted(pi_set - ss_set - ag_set),
    }

    rng = random.Random(args.seed)
    sample: list[dict] = []
    counts: dict[str, int] = {}
    for name, anchors_ in strata.items():
        counts[name] = len(anchors_)
        picked = rng.sample(anchors_, min(args.per_stratum, len(anchors_)))
        for anchor in sorted(picked):
            path, start = anchor
            entry = {
                "stratum": name,
                "path": path,
                "line_start": start,
                "claims": {
                    "single_shot": messages_for(ss_runs, canonical_map, anchor),
                    "agentic": messages_for(ag_runs, canonical_map, anchor),
                    "pi": messages_for(pi_runs, canonical_map, anchor),
                },
                # Filled in by the adjudication pass.
                "verdict": None,
                "actionable": None,
                "note": None,
            }
            sample.append(entry)

    document = {
        "seed": args.seed,
        "per_stratum": args.per_stratum,
        "stratum_sizes": counts,
        "canonical_union": len(canonical),
        "arm_union_sizes": {
            "single_shot": len(ss_set),
            "agentic": len(ag_set),
            "pi": len(pi_set),
        },
        "sample_size": len(sample),
        "anchors": sample,
    }
    args.out.write_text(json.dumps(document, indent=2) + "\n")
    print(f"stratum sizes: {counts}")
    print(f"sampled {len(sample)} anchors -> {args.out}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
