#!/usr/bin/env python3
"""Turn `pi --mode json` transcripts into one findings array per unit.

`pi` writes JSON events, one per line. The model's answer is the `text` content
of the final assistant message; a session can contain several assistant
messages when the agent uses tools, so the last non-empty text wins.

Robustness matters more than elegance here: the model is asked for bare JSON but
may wrap it in a code fence or add a sentence, and a malformed unit must not
abort the whole campaign. Anything that cannot be recovered is recorded in a
per-unit `<unit>.error` and the run continues.

Usage:  extract_pi_findings.py <baseline-dir>
"""

from __future__ import annotations

import json
import re
import sys
from pathlib import Path

PRIORITIES = {"P0", "P1", "P2", "P3"}


def last_text(jsonl: Path) -> str | None:
    text = None
    for line in jsonl.read_text().splitlines():
        line = line.strip()
        if not line:
            continue
        try:
            event = json.loads(line)
        except json.JSONDecodeError:
            continue
        if event.get("type") != "message_end":
            continue
        message = event.get("message") or {}
        if message.get("role") != "assistant":
            continue
        parts = [
            block.get("text", "")
            for block in message.get("content", [])
            if block.get("type") == "text"
        ]
        joined = "".join(parts).strip()
        if joined:
            text = joined
    return text


def parse_array(raw: str) -> list[dict] | None:
    """Recover a JSON array from text that may be fenced or padded."""
    candidates = []
    fenced = re.search(r"```(?:json)?\s*(.*?)```", raw, re.DOTALL)
    if fenced:
        candidates.append(fenced.group(1))
    candidates.append(raw)
    start, end = raw.find("["), raw.rfind("]")
    if start != -1 and end > start:
        candidates.append(raw[start : end + 1])
    for candidate in candidates:
        try:
            value = json.loads(candidate.strip())
        except json.JSONDecodeError:
            continue
        if isinstance(value, list):
            return value
    return None


def normalise(items: list[dict]) -> tuple[list[dict], list[str]]:
    out, errors = [], []
    for item in items:
        if not isinstance(item, dict):
            errors.append(f"not an object: {item!r}")
            continue
        try:
            path = str(item["path"])
            start = int(item["line_start"])
            end = int(item.get("line_end", start))
            priority = str(item["priority"]).upper().strip()
        except (KeyError, TypeError, ValueError) as exc:
            errors.append(f"missing/invalid field: {item!r} ({exc})")
            continue
        if priority not in PRIORITIES:
            errors.append(f"unknown priority {priority!r}")
            continue
        if end < start:
            start, end = end, start
        out.append(
            {
                "path": path,
                "line_start": start,
                "line_end": end,
                "priority": priority,
                "message": str(item.get("message", "")).strip(),
            }
        )
    return out, errors


def main() -> int:
    root = Path(sys.argv[1])
    runs = sorted(p for p in root.glob("pi-run-*") if p.is_dir())
    if not runs:
        print(f"no pi-run-* directories under {root}", file=sys.stderr)
        return 2
    total = 0
    for run in runs:
        run_findings: list[dict] = []
        for jsonl in sorted(run.glob("unit-*.jsonl")):
            unit = jsonl.stem
            raw = last_text(jsonl)
            if raw is None:
                (run / f"{unit}.error").write_text("no assistant text\n")
                print(f"  {run.name}/{unit}: no answer")
                continue
            parsed = parse_array(raw)
            if parsed is None:
                (run / f"{unit}.raw").write_text(raw)
                (run / f"{unit}.error").write_text("no JSON array found\n")
                print(f"  {run.name}/{unit}: unparsable (kept {unit}.raw)")
                continue
            findings, errors = normalise(parsed)
            if errors:
                (run / f"{unit}.error").write_text("\n".join(errors) + "\n")
            for finding in findings:
                finding["unit"] = unit
            run_findings.extend(findings)
            print(
                f"  {run.name}/{unit}: {len(findings)} finding(s)"
                + (f", {len(errors)} rejected" if errors else "")
            )
        (run / "findings.json").write_text(
            json.dumps(run_findings, indent=2, sort_keys=True) + "\n"
        )
        total += len(run_findings)
        print(f"{run.name}: {len(run_findings)} findings -> findings.json")
    print(f"total: {total} findings across {len(runs)} run(s)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
