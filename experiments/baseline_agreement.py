#!/usr/bin/env python3
"""Cross-tool agreement between Errwise and an independent reviewer.

The existing stability analysis answers "how much does Errwise move between
runs". This answers a different question on the same anchors: "how much do two
independent, equally capable tools agree about the same code". That number is a
ceiling, not a target: it bounds what any non-deterministic reviewer could
reach, which is exactly the claim a stability table implicitly makes.

Raters are pooled: k Errwise runs plus k pi runs. Because the two tools find
different anchors, the rating matrix is ragged, so two coefficients are
reported:

  - Fleiss' kappa on the anchors seen by *every* rater (the subset where the
    classic formula applies), and
  - Krippendorff's alpha on all shared anchors, which tolerates missing values
    and is therefore the fair number for a cross-tool comparison.

Priorities (P0..P3) are the category, not Errwise's EH ids: an independent
reviewer does not share that vocabulary, so kappa over EH ids would measure
prompt compliance.

Usage:
  baseline_agreement.py --errwise RUN_DIR... --pi PI_RUN_DIR... [--json out.json]
"""

from __future__ import annotations

import argparse
import json
import sys
from collections import Counter, defaultdict
from itertools import combinations
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from analyze_stability import anchors, fleiss_kappa, jaccard, union_keys  # noqa: E402

PRIORITIES = ["P0", "P1", "P2", "P3"]


def load_errwise(path: Path) -> dict:
    scored = json.loads((path / "findings.scored.json").read_text())
    findings = [
        {
            "path": f["path"],
            "line_start": f["line_start"],
            "line_end": f["line_end"],
            "priority": str(f["priority"]),
            "message": f.get("message", ""),
            "pattern_id": f.get("pattern_id"),
        }
        for f in scored["findings"]
    ]
    return {"name": path.name, "kind": "errwise", "findings": findings}


def load_pi(path: Path) -> dict:
    findings = json.loads((path / "findings.json").read_text())
    findings = [
        {
            "path": f["path"],
            "line_start": f["line_start"],
            "line_end": f["line_end"],
            "priority": str(f["priority"]),
            "message": f.get("message", ""),
            "pattern_id": None,
        }
        for f in findings
    ]
    return {"name": path.name, "kind": "pi", "findings": findings}


def krippendorff_alpha(units: list[list[str]], categories: list[str]) -> float | None:
    """Nominal Krippendorff's alpha, tolerant of missing ratings.

    `units` is one list per subject holding the ratings that exist for it
    (raters that did not flag the subject simply do not appear). This is the
    coefficient that survives the ragged matrix a cross-tool comparison always
    produces.
    """
    index = {c: i for i, c in enumerate(categories)}
    coincidence = [[0.0] * len(categories) for _ in categories]
    for votes in units:
        m = len(votes)
        if m < 2:
            continue
        counts = Counter(votes)
        for a in votes:
            for b in votes:
                if a == b:
                    coincidence[index[a]][index[b]] += (counts[a] - 1) / (m - 1)
                else:
                    coincidence[index[a]][index[b]] += counts[b] / (m - 1)
    total = sum(sum(row) for row in coincidence)
    if total == 0:
        return None
    n_c = [sum(coincidence[i]) for i in range(len(categories))]
    expected = sum(n * n for n in n_c)
    if expected == total * total:
        return 1.0
    observed = sum(coincidence[i][i] for i in range(len(categories)))
    return (observed - expected / total) / (total - expected / total)


def pair_sets(raters: list[dict], mapping: dict) -> list[set]:
    return [
        {mapping[key] for key in anchors(rater).keys()}
        for rater in raters
    ]


def mean_pairwise(sets: list[set], indices: list[int]) -> float | None:
    values = [jaccard(sets[i], sets[j]) for i, j in combinations(indices, 2)]
    return sum(values) / len(values) if values else None


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--errwise", nargs="+", type=Path, required=True)
    parser.add_argument("--pi", nargs="+", type=Path, required=True)
    parser.add_argument("--json", type=Path)
    args = parser.parse_args()

    raters = [load_errwise(p) for p in args.errwise] + [load_pi(p) for p in args.pi]
    n = len(raters)
    all_keys = [key for r in raters for key in anchors(r).keys()]
    canonical, mapping = union_keys(all_keys)
    sets = pair_sets(raters, mapping)
    canonical = sorted(set(canonical))

    report: dict = {
        "raters": [{"name": r["name"], "kind": r["kind"], "findings": len(r["findings"])} for r in raters],
        "anchors_total": len(canonical),
    }

    print(f"Raters: {n} ({sum(1 for r in raters if r['kind']=='errwise')} errwise, "
          f"{sum(1 for r in raters if r['kind']=='pi')} pi)")
    for r in raters:
        print(f"  {r['kind']:8} {r['name']:12} {len(r['findings']):3} finding(s), "
              f"{len(sets[raters.index(r)])} anchor(s)")

    print("\n== Anchor counts ==")
    print(f"  union of all anchors: {len(canonical)}")
    report["union_anchors"] = len(canonical)

    err_idx = [i for i, r in enumerate(raters) if r["kind"] == "errwise"]
    pi_idx = [i for i, r in enumerate(raters) if r["kind"] == "pi"]

    print("\n== Mean pairwise Jaccard over canonical anchors ==")
    for label, idx in (("errwise x errwise", err_idx), ("pi x pi", pi_idx), ("errwise x pi", err_idx + pi_idx)):
        if label == "errwise x pi":
            values = [jaccard(sets[i], sets[j]) for i in err_idx for j in pi_idx]
            value = sum(values) / len(values) if values else None
        else:
            value = mean_pairwise(sets, idx)
        shown = f"{value:.3f}" if value is not None else "n/a"
        print(f"  {label:18} {shown}")
        report[f"jaccard_{label.replace(' ', '_').replace('x', 'x')}"] = value

    # --- Classifications on shared anchors -----------------------------------
    membership: dict[tuple, list] = defaultdict(dict)
    for i, raters_anchors in enumerate(anchors(r) for r in raters):
        for key, members in raters_anchors.items():
            subject = mapping[key]
            priority = min(m["priority"] for m in members)
            existing = membership[subject].get(i)
            # Several drift-mapped keys can land on one subject; keep the worst.
            if existing is None or priority < existing:
                membership[subject][i] = priority

    full = [
        [membership[s][i] for i in range(n) if i in membership[s]]
        for s in canonical
        if len(membership[s]) == n
    ]
    ragged = [list(membership[s].values()) for s in canonical if len(membership[s]) >= 2]

    print("\n== Priority agreement ==")
    print(f"  anchors seen by all {n} raters: {len(full)}")
    unanimous = sum(1 for votes in full if len(set(votes)) == 1)
    print(f"  unanimous priority: {unanimous}/{len(full)}"
          + (f" ({unanimous/len(full)*100:.0f}%)" if full else ""))
    kappa = fleiss_kappa(full, PRIORITIES)
    alpha = krippendorff_alpha(ragged, PRIORITIES)
    print(f"  Fleiss' kappa (all raters, {len(full)} anchors): "
          + (f"{kappa:.3f}" if kappa is not None else "undefined"))
    print(f"  Krippendorff alpha (>=2 raters, {len(ragged)} anchors): "
          + (f"{alpha:.3f}" if alpha is not None else "undefined"))
    report["shared_all_raters"] = len(full)
    report["unanimous_priority"] = unanimous
    report["fleiss_kappa_priority"] = kappa
    report["krippendorff_alpha_priority"] = alpha

    # Per-tool, over the anchors each tool flagged at all.
    for label, idx in (("errwise", err_idx), ("pi", pi_idx)):
        subset = [
            [membership[s][i] for i in idx if i in membership[s]]
            for s in canonical
        ]
        subset = [row for row in subset if len(row) >= 2]
        value = krippendorff_alpha(subset, PRIORITIES)
        counted = Counter(v for row in subset for v in row)
        print(f"  {label:8} alpha (within tool): "
              + (f"{value:.3f}" if value is not None else "undefined")
              + f"  distribution {dict(sorted(counted.items()))}")
        report[f"krippendorff_alpha_{label}"] = value

    print("\n== Findings per rater (priority distribution) ==")
    for r in raters:
        dist = Counter(f["priority"] for f in r["findings"])
        print(f"  {r['kind']:8} {r['name']:12} {dict(sorted(dist.items()))}")

    if args.json:
        args.json.write_text(json.dumps(report, indent=2, sort_keys=True) + "\n")
        print(f"\nfull report: {args.json}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
