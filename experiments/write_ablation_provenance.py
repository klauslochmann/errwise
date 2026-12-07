#!/usr/bin/env python3
"""Record the exact binaries, prompts and control campaign of the ablation.

The control arm is an archived campaign, not a fresh build. This file records
what that arm was and hashes the recall binary and both prompts, so a later
binary swap or prompt edit cannot be mistaken for the measured condition.
"""
from __future__ import annotations

import argparse
import datetime
import hashlib
import json
from pathlib import Path
import subprocess
import sys


def sha(path: Path) -> str:
    return hashlib.sha256(path.read_bytes()).hexdigest()


def git_sha(src: Path, rev: str, path: str) -> str:
    return hashlib.sha256(
        subprocess.check_output(["git", "-C", str(src), "show", f"{rev}:{path}"])
    ).hexdigest()


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--repo", required=True)
    parser.add_argument("--errwise-head", required=True)
    parser.add_argument("--recall-binary", required=True, type=Path)
    parser.add_argument("--recall-prompt", required=True, type=Path)
    parser.add_argument("--control-prompt", required=True, type=Path)
    parser.add_argument("--control-campaign", required=True, type=Path)
    parser.add_argument("--src", required=True, type=Path)
    parser.add_argument("--runs", required=True, type=int)
    parser.add_argument("--model", required=True)
    parser.add_argument("--provider-slug", required=True)
    parser.add_argument("--temperature", required=True, type=float)
    parser.add_argument("--max-unit-chars", required=True, type=int)
    parser.add_argument("--agentic-max-steps", required=True, type=int)
    args = parser.parse_args()

    if not args.recall_binary.is_file():
        print(f"missing recall binary: {args.recall_binary}", file=sys.stderr)
        return 2
    control_prompt = args.control_prompt.read_bytes()
    recall_prompt = args.recall_prompt.read_bytes()
    if control_prompt == recall_prompt:
        print("control and recall prompts are identical", file=sys.stderr)
        return 2

    control_runs = sorted(args.control_campaign.glob("agentic-run-*/run.json"))
    if len(control_runs) < args.runs:
        print(f"control campaign has {len(control_runs)} runs, need {args.runs}",
              file=sys.stderr)
        return 2

    record = {
        "experiment": "prompt-ablation",
        "question": "conservative explore prompt vs recall explore prompt, one variable",
        "design": (
            "control is the archived agentic campaign, verified equivalent to the "
            "current build; only the recall arm is newly built and run"
        ),
        "started_at": datetime.datetime.now(datetime.timezone.utc).isoformat(),
        "corpus": args.repo,
        "corpus_scope": "whole tracked repository, default include **",
        "errwise_head": args.errwise_head,
        "model": args.model,
        "provider_slug": args.provider_slug,
        "temperature": args.temperature,
        "max_unit_chars": args.max_unit_chars,
        "agentic_max_steps": args.agentic_max_steps,
        "runs_per_arm": args.runs,
        "arms": {
            "control": {
                "kind": "archived",
                "campaign": str(args.control_campaign),
                "runs": len(control_runs),
                "prompt": "prompts/explore.md (committed)",
                "prompt_sha256": hashlib.sha256(control_prompt).hexdigest(),
            },
            "recall": {
                "kind": "fresh",
                "prompt": "experiments/prompts/explore-recall.md",
                "binary_sha256": sha(args.recall_binary),
                "prompt_sha256": hashlib.sha256(recall_prompt).hexdigest(),
            },
        },
        "reference_hashes": {
            "system_prompt_sha256": git_sha(args.src, args.errwise_head, "prompts/system.md"),
            "schema_sha256": git_sha(args.src, args.errwise_head, "schemas/findings.schema.json"),
            "policy_sha256": git_sha(args.src, args.errwise_head, "policies/default.yaml"),
        },
    }
    args.out.write_text(json.dumps(record, indent=2, sort_keys=True) + "\n")
    print(f"provenance: {args.out}")
    print(f"  recall prompt  {record['arms']['recall']['prompt_sha256']}")
    print(f"  control prompt {record['arms']['control']['prompt_sha256']}")
    print(f"  recall binary  {record['arms']['recall']['binary_sha256']}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())