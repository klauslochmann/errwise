#!/usr/bin/env python3
"""Evaluate run-to-run stability of Errwise findings.

Reads N run directories (each produced by `errwise review repo`) and answers one
question: given identical model, prompt and sampling parameters, how much does
the classification move between runs?

Instability can only come from three places, so the report separates them:

  1. Detection   - which findings appear at all          (anchor presence)
  2. Category    - which EH id a finding gets            (pattern agreement)
  3. Facts       - the eight facts behind the priority   (per-field agreement)

Priority is a deterministic function of the facts, so a priority change is only
meaningful together with the facts that caused it. Every unstable priority is
therefore reported next to the facts that differed.

Usage:  python3 analyze_stability.py runs/run-1 runs/run-2 ... [--json out.json]
"""

from __future__ import annotations

import argparse
import json
import sys
from collections import Counter, defaultdict
from itertools import combinations
from pathlib import Path

FACT_FIELDS = [
    "failure_point",
    "failure_effect",
    "data_class",
    "blast_radius",
    "exposure",
    "test_covers_path",
    "observability",
    "recoverability",
]
PATTERN_IDS = [f"EH{i:02d}" for i in range(1, 13)]
# How many lines apart the *start lines* of two findings for the same file may
# be and still be matched to the same defect across runs. Line numbers drift
# when the model picks a neighbouring statement in the same error-handling
# block, so this slack is only valid between runs (`union_keys`), never inside
# one run, where every finding is already a distinct detection.
LINE_TOLERANCE = 5


def load_run(path: Path) -> dict:
    """Load one run directory into a normalised structure."""
    run = json.loads((path / "run.json").read_text())
    scored = json.loads((path / "findings.scored.json").read_text())
    findings = []
    for finding in scored["findings"]:
        findings.append(
            {
                "path": finding["path"],
                "pattern_id": finding["pattern_id"],
                "line_start": finding["line_start"],
                "line_end": finding["line_end"],
                "priority": finding["priority"],
                "matched_rule": finding.get("matched_rule"),
                "unverified": finding.get("unverified", False),
                "facts": finding["facts"],
                "facts_used": finding.get("facts_used", []),
                "confidence": finding.get("confidence"),
                "message": finding.get("message", ""),
                "evidence": finding.get("evidence", []),
            }
        )
    # The run environment is flattened into run.json (`#[serde(flatten)]`), so
    # the reproducibility fields sit at the top level next to the run summary.
    environment = {
        key: run.get(key)
        for key in (
            "requested_model",
            "temperature",
            "provider_slug",
            "reasoning_enabled",
            "max_output_tokens",
            "max_unit_chars",
            "max_file_bytes",
            "context_lines",
            "max_units",
            "repo_head",
            "repo_tree",
            "policy_sha256",
            "schema_sha256",
            "system_prompt_sha256",
            "started_at",
            "finished_at",
        )
    }
    if isinstance(run.get("environment"), dict):
        environment.update(run["environment"])
    return {
        "name": path.name,
        "path": path,
        "status": run.get("status"),
        "findings": findings,
        "run": run,
        "environment": environment,
        "usage": collect_usage(path),
    }


def leaf_run_dirs(path: Path) -> list[Path]:
    """Directories that each hold exactly one review.

    A single-review output directory has `run.json` and `units/` directly
    inside it. A multi-run (`--runs N`) output directory instead holds the
    union artifacts at the top level and the N individual reviews in `run-N/`
    subdirectories. Costs, upstream metadata and the observed model live in
    those leaves, so both shapes are normalised here.
    """
    if (path / "units").is_dir():
        return [path]
    nested = sorted(p for p in path.glob("run-*") if (p / "units").is_dir())
    return nested or [path]


def collect_usage(path: Path) -> list[dict]:
    """All billable calls for one invocation, including LLM adjudication.

    Multi-run reviews bill three inner reviews plus the dedup calls; the inner
    reviews' usage is not surfaced in the top-level `run.json`, so it is read
    from each leaf. Dedup usage (`run.json.dedup.usage`) is added when present.
    """
    usage: list[dict] = []
    for leaf in leaf_run_dirs(path):
        leaf_run = json.loads((leaf / "run.json").read_text())
        usage.extend(leaf_run.get("usage") or [])
    top = json.loads((path / "run.json").read_text())
    dedup = top.get("dedup")
    if isinstance(dedup, dict):
        usage.extend(dedup.get("usage") or [])
    return usage


def observed_models(path: Path) -> set:
    """The model the provider actually reported, per leaf review."""
    models: set = set()
    for leaf in leaf_run_dirs(path):
        leaf_run = json.loads((leaf / "run.json").read_text())
        models.add(leaf_run.get("model"))
    return models


def evidence_lines(finding: dict) -> set:
    return {(e.get("path"), e.get("line")) for e in finding.get("evidence", [])}


def spec_lines(finding: dict) -> set:
    return set(range(finding["line_start"], finding["line_end"] + 1))


def anchors(run: dict) -> dict:
    """Group one run's findings into anchor clusters.

    Two findings belong to the same anchor when they share a path and their
    line ranges overlap. Within a single run that is the only safe rule: every
    entry is already a distinct detection (the run deduped its own output), so
    a gap of a few lines is a *different* defect, not drift. Merging by
    proximity here would fuse a low-priority finding into an adjacent
    high-priority one and invent a priority no single finding carried.

    Cross-run drift is handled separately by `union_keys`, which is the only
    place `LINE_TOLERANCE` applies.
    """
    findings = run["findings"]
    parent = list(range(len(findings)))

    def find(i: int) -> int:
        while parent[i] != i:
            parent[i] = parent[parent[i]]
            i = parent[i]
        return i

    def union(i: int, j: int) -> None:
        ri, rj = find(i), find(j)
        if ri != rj:
            parent[max(ri, rj)] = min(ri, rj)

    for i, j in combinations(range(len(findings)), 2):
        if findings[i]["path"] != findings[j]["path"]:
            continue
        # Overlap only: a shared line means the same defect.
        if not spec_lines(findings[i]).isdisjoint(spec_lines(findings[j])):
            union(i, j)

    clusters: dict[tuple, list] = defaultdict(list)
    for index, finding in enumerate(findings):
        root = find(index)
        clusters[(finding["path"], root)].append(finding)

    result = {}
    for (path, _root), members in clusters.items():
        start = min(m["line_start"] for m in members)
        key = (path, start)
        result[key] = members
    return result


def union_keys(keys: list[tuple]) -> tuple[list[tuple], dict[tuple, tuple]]:
    """Merge anchor keys across runs that refer to the same defect.

    Within a run, anchors are exact. Across runs the start line drifts, so keys
    with the same path and a start line within LINE_TOLERANCE are merged.

    Returns the canonical anchors and a map from every input key to its
    canonical anchor. Callers must use the map rather than re-matching by
    tolerance, otherwise a key that joined a group via a member other than the
    group's representative would be counted inconsistently.
    """
    unique = sorted(set(keys))
    groups: list[list[tuple]] = []
    for key in unique:
        for group in groups:
            if group[0][0] == key[0] and any(
                abs(k[1] - key[1]) <= LINE_TOLERANCE for k in group
            ):
                group.append(key)
                break
        else:
            groups.append([key])
    canonical: list[tuple] = []
    mapping: dict[tuple, tuple] = {}
    for group in groups:
        rep = (group[0][0], min(k[1] for k in group))
        canonical.append(rep)
        for k in group:
            mapping[k] = rep
    return canonical, mapping


def fleiss_kappa(ratings: list[list[str]], categories: list[str]) -> float | None:
    """Fleiss' kappa for n subjects each rated by m raters.

    Only subjects rated by the same number of raters can be pooled, so ragged
    subjects are skipped. Returns None when kappa is undefined.
    """
    full = [r for r in ratings if len(r) >= 2]
    if not full:
        return None
    m = len(full[0])
    full = [r for r in full if len(r) == m]
    if not full or m < 2:
        return None
    n = len(full)
    index = {c: i for i, c in enumerate(categories)}
    counts = [[0] * len(categories) for _ in range(n)]
    for i, row in enumerate(full):
        for value in row:
            counts[i][index[value]] += 1
    p_i = [
        (sum(c * c for c in row) - m) / (m * (m - 1)) for row in counts
    ]
    p_bar = sum(p_i) / n
    p_j = [
        sum(counts[i][j] for i in range(n)) / (n * m)
        for j in range(len(categories))
    ]
    p_e = sum(p * p for p in p_j)
    if p_e == 1:
        return 1.0
    return (p_bar - p_e) / (1 - p_e)


def jaccard(a: set, b: set) -> float:
    if not a and not b:
        return 1.0
    return len(a & b) / len(a | b)


def token_set(text: str) -> set:
    return set(text.lower().split())


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("runs", nargs="+", type=Path)
    parser.add_argument("--json", type=Path, help="write the full report as JSON")
    args = parser.parse_args()

    runs = [load_run(path) for path in args.runs]
    runs = [r for r in runs if r["status"]]
    n_runs = len(runs)
    if n_runs < 2:
        print("need at least two run directories", file=sys.stderr)
        return 2

    report: dict = {"runs": [r["name"] for r in runs], "run_count": n_runs}

    print(f"Runs: {n_runs} ({', '.join(r['name'] for r in runs)})")

    # --- Input identity: prove the runs saw the same code and parameters -----
    print("\n== Run parameters and input identity ==")
    envs = [r["environment"] for r in runs]
    for field in (
        "requested_model",
        "temperature",
        "provider_slug",
        "reasoning_enabled",
        "max_output_tokens",
        "max_unit_chars",
        "context_lines",
        "policy_sha256",
        "schema_sha256",
        "system_prompt_sha256",
        "repo_head",
        "repo_tree",
    ):
        values = {json.dumps(env.get(field), sort_keys=True) for env in envs}
        marker = "same" if len(values) == 1 else "DIFFERS"
        shown = next(iter(values))[:24]
        print(f"  {field:22} {marker:8} {shown}")
        report.setdefault("environment", {})[field] = sorted(values)
    models: set = set()
    for r in runs:
        models |= observed_models(r["path"])
    print(f"  {'observed_model':22} {'same' if len(models)==1 else 'DIFFERS':8} {sorted(models)}")
    report["observed_models"] = sorted(models)

    # --- Serving upstream per call -------------------------------------------
    print("\n== Serving upstream per review unit ==")
    upstream: dict[int, list] = defaultdict(list)
    truncated = 0
    total_attempts = 0
    for run in runs:
        for leaf in leaf_run_dirs(run["path"]):
            for unit_dir in sorted((leaf / "units").glob("unit-*")):
                status = json.loads((unit_dir / "status.json").read_text())
                for attempt in status.get("attempts", []):
                    total_attempts += 1
                    meta = attempt.get("metadata") or {}
                    provider = meta.get("serving_provider") or "?"
                    upstream[status["unit"]].append(provider)
                    if meta.get("finish_reason") == "length":
                        truncated += 1
    for unit in sorted(upstream):
        counts = Counter(upstream[unit])
        detail = ", ".join(f"{k} x{v}" for k, v in sorted(counts.items()))
        stable = "same" if len(counts) == 1 else "VARIES"
        print(f"  unit {unit:02}: {stable:6} {detail}")
    report["upstream_per_unit"] = {str(k): dict(Counter(v)) for k, v in upstream.items()}
    print(
        f"  calls: {total_attempts}, truncated by output budget: {truncated} "
        f"({truncated/max(total_attempts,1)*100:.0f}%)"
    )
    report["attempts_total"] = total_attempts
    report["attempts_truncated"] = truncated

    # --- Finding counts -------------------------------------------------------
    print("\n== Findings per run ==")
    counts = [len(r["findings"]) for r in runs]
    for run, count in zip(runs, counts):
        prio = Counter(f["priority"] for f in run["findings"])
        print(
            f"  {run['name']:8} {count:3} findings  "
            f"P0={prio.get('P0',0)} P1={prio.get('P1',0)} "
            f"P2={prio.get('P2',0)} P3={prio.get('P3',0)}"
        )
    report["findings_per_run"] = counts
    report["findings_min"] = min(counts)
    report["findings_max"] = max(counts)
    report["findings_spread"] = max(counts) - min(counts)
    print(f"  spread: {max(counts)-min(counts)} ({min(counts)}..{max(counts)})")

    # --- Anchors across runs --------------------------------------------------
    run_anchors = [anchors(run) for run in runs]
    all_keys: list[tuple] = []
    for anchor_map in run_anchors:
        all_keys.extend(anchor_map.keys())
    canonical, key_to_canonical = union_keys(all_keys)

    # A canonical anchor is "seen" by a run when any of that run's keys maps to
    # it. Every comparison below uses this same mapping, so the per-run sets,
    # the union and the presence counts can no longer disagree.
    presence = []
    for anchor in canonical:
        seen = []
        for anchor_map in run_anchors:
            members = []
            for key, value in anchor_map.items():
                if key_to_canonical[key] == anchor:
                    members.extend(value)
            if members:
                seen.append(members)
        presence.append((anchor, seen))

    stable = [a for a, seen in presence if len(seen) == n_runs]
    partial = [a for a, seen in presence if 0 < len(seen) < n_runs]

    print("\n== Detection stability (anchor presence) ==")
    print(f"  anchors total:      {len(canonical)}")
    print(f"  in all {n_runs} runs:      {len(stable)}")
    print(f"  in some runs:       {len(partial)}")
    for anchor, seen in presence:
        if 0 < len(seen) < n_runs:
            print(f"    intermittent {anchor[0]}:{anchor[1]} in {len(seen)}/{n_runs} runs")
    report["anchors_total"] = len(canonical)
    report["anchors_stable"] = len(stable)
    report["anchors_intermittent"] = [f"{a[0]}:{a[1]}" for a in partial]

    # Pairwise anchor Jaccard, over the same canonical anchor space.
    def run_anchor_set(anchor_map: dict) -> set:
        return {key_to_canonical[key] for key in anchor_map}

    pairwise_jaccard = []
    anchor_sets = [run_anchor_set(m) for m in run_anchors]
    for i, j in combinations(range(n_runs), 2):
        value = jaccard(anchor_sets[i], anchor_sets[j])
        pairwise_jaccard.append(value)
        print(f"  Jaccard({runs[i]['name']},{runs[j]['name']}) = {value:.3f}")
    mean_jaccard = sum(pairwise_jaccard) / len(pairwise_jaccard)
    print(f"  mean pairwise Jaccard: {mean_jaccard:.3f}")
    report["pairwise_jaccard"] = pairwise_jaccard
    report["mean_jaccard"] = mean_jaccard

    # --- Per-anchor classification stability ---------------------------------
    print("\n== Per-anchor classification stability (stable anchors) ==")
    unstable_patterns = []
    unstable_priorities = []
    unstable_facts = []
    per_anchor = []
    pattern_ratings = []
    fact_agreement: dict[str, list[bool]] = {f: [] for f in FACT_FIELDS}
    anchor_fact_agreement: dict[str, list[bool]] = {f: [] for f in FACT_FIELDS}

    for anchor, seen in presence:
        if len(seen) != n_runs:
            continue
        pattern_votes = []
        priority_votes = []
        fact_votes: dict[str, list] = defaultdict(list)
        # One pattern id per run, so Fleiss' kappa sees a subject rated by
        # exactly n_runs raters. If a run labelled the same defect with several
        # ids, the most common one wins and ties break to the lowest id.
        anchor_rating = []
        for members in seen:
            per_pattern: dict[str, list] = defaultdict(list)
            for member in members:
                per_pattern[member["pattern_id"]].append(member)
            pattern_votes.append(per_pattern)
            rated = sorted(
                per_pattern.items(),
                key=lambda item: (-len(item[1]), item[0]),
            )[0][0]
            anchor_rating.append(rated)
            # Priority of the anchor is the most severe reported in that run.
            priority_votes.append(min(m["priority"] for m in members))
            # Facts are tracked per pattern id, using the first member.
            for pid, grouped in per_pattern.items():
                for field in FACT_FIELDS:
                    fact_votes[(pid, field)].append(grouped[0]["facts"][field])
        # Anchor-level facts: the representative is the most-severe member, so
        # facts are compared across runs even when the EH id differs. This is
        # what explains a priority shift when the category itself moved.
        anchor_representative = []
        for members in seen:
            worst = min(members, key=lambda m: str(m["priority"]))
            anchor_representative.append(worst["facts"])
        pattern_ratings.append(anchor_rating)

        priorities = [str(p) for p in priority_votes]
        priority_stable = len(set(priorities)) == 1
        pattern_sets = {tuple(sorted(votes.keys())) for votes in pattern_votes}
        pattern_stable = len(pattern_sets) == 1
        entry = {
            "anchor": f"{anchor[0]}:{anchor[1]}",
            "patterns": sorted({pid for votes in pattern_votes for pid in votes}),
            "priorities": priorities,
            "priority_stable": priority_stable,
        }
        if not pattern_stable:
            unstable_patterns.append(entry)
        if not priority_stable:
            unstable_priorities.append(entry)

        # Facts: only meaningful when the pattern id is shared.
        fact_detail = {}
        for key, values in fact_votes.items():
            if len(values) < 2:
                continue
            agreed = len(set(values)) == 1
            fact_agreement[key[1]].append(agreed)
            fact_detail[f"{key[0]}.{key[1]}"] = {
                "values": values,
                "stable": agreed,
            }
            if not agreed:
                unstable_facts.append(
                    {"anchor": entry["anchor"], "field": f"{key[0]}.{key[1]}", "values": values}
                )
        # Pattern-independent fact agreement over the anchor representative.
        anchor_fact_detail = {}
        anchor_fact_stable = True
        for field in FACT_FIELDS:
            values = [facts[field] for facts in anchor_representative]
            agreed = len(set(values)) == 1
            anchor_fact_stable = anchor_fact_stable and agreed
            anchor_fact_detail[field] = {"values": values, "stable": agreed}
            anchor_fact_agreement[field].append(agreed)
        entry["facts"] = fact_detail
        entry["anchor_facts"] = anchor_fact_detail
        entry["anchor_facts_stable"] = anchor_fact_stable
        if not anchor_fact_stable and priority_stable:
            # Facts moved but the priority did not: harmless for the product
            # claim, but it tells us which facts are on a knife edge.
            unstable_facts.append(
                {
                    "anchor": entry["anchor"],
                    "field": "anchor (priority unchanged)",
                    "values": [
                        facts for facts in anchor_representative
                    ],
                }
            )
        per_anchor.append(entry)

    print(f"  anchors analysed: {len(per_anchor)}")
    print(f"  stable priority:  {len(per_anchor)-len(unstable_priorities)}/{len(per_anchor)}")
    print(f"  stable pattern id:{len(per_anchor)-len(unstable_patterns)}/{len(per_anchor)}")
    report["anchors_analysed"] = len(per_anchor)
    report["unstable_priorities"] = unstable_priorities
    report["unstable_patterns"] = unstable_patterns
    report["per_anchor"] = per_anchor

    if unstable_priorities:
        print("\n  PRIORITY SHIFT (the product claim is about this):")
        for entry in unstable_priorities:
            print(f"    {entry['anchor']}: {entry['priorities']}")

    print("\n== Fact-field agreement, per pattern id (over stable anchors) ==")
    report["fact_agreement"] = {}
    for field in FACT_FIELDS:
        values = fact_agreement[field]
        if not values:
            continue
        rate = sum(values) / len(values)
        report["fact_agreement"][field] = rate
        print(f"  {field:20} {rate*100:5.1f}%  (n={len(values)})")

    print("\n== Fact-field agreement, pattern-independent (anchor level) ==")
    report["anchor_fact_agreement"] = {}
    for field in FACT_FIELDS:
        values = anchor_fact_agreement[field]
        if not values:
            continue
        rate = sum(values) / len(values)
        report["anchor_fact_agreement"][field] = rate
        print(f"  {field:20} {rate*100:5.1f}%  (n={len(values)})")
    report["unstable_facts"] = unstable_facts
    if unstable_facts:
        print("\n  fields that moved:")
        for item in unstable_facts:
            print(f"    {item['anchor']} {item['field']}: {item['values']}")

    print("\n== Category agreement (Fleiss' kappa over EH ids) ==")
    kappa = fleiss_kappa(pattern_ratings, PATTERN_IDS)
    if kappa is None:
        print("  undefined (too few comparable anchors)")
    else:
        print(f"  kappa = {kappa:.3f}")
    report["pattern_kappa"] = kappa

    # --- Unique findings per run (detection noise) ---------------------------
    print("\n== Coverage of the union of anchors ==")
    # Same canonical space as the detection section, so `union size` now equals
    # `anchors total` above instead of being an independent, order-dependent
    # merge of the per-run key sets.
    union = set(canonical)
    print(f"  union size: {len(union)}")
    report["union_size"] = len(union)
    for run, anchor_set in zip(runs, anchor_sets):
        missing = union - anchor_set
        print(
            f"  {run['name']:8} covers {len(anchor_set)}/{len(union)} "
            f"missing {len(missing)}"
        )

    # --- Cost of the whole experiment ---------------------------------------
    print("\n== Cost and duration ==")
    total_cost = 0.0
    total_tokens = 0
    for run in runs:
        run_meta = run["run"]
        usage = run.get("usage", [])
        cost = sum(u.get("cost", 0) or 0 for u in usage)
        tokens = sum(u.get("total_tokens", 0) or 0 for u in usage)
        total_cost += cost
        total_tokens += tokens
        calls = len(usage)
        print(
            f"  {run['name']:8} {run_meta.get('duration_ms',0)/1000:7.1f}s  "
            f"{calls:3} call(s)  {tokens:8} tokens  ${cost:.5f}  "
            f"retries={run_meta.get('protocol_retries',0)} "
            f"repairs={run_meta.get('repair_attempts',0)}"
        )
    print(f"  total: {total_tokens} tokens, ${total_cost:.5f}")
    report["total_cost_usd"] = total_cost
    report["total_tokens"] = total_tokens

    if args.json:
        args.json.write_text(json.dumps(report, indent=2, sort_keys=False) + "\n")
        print(f"\nfull report: {args.json}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
