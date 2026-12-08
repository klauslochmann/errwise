#!/usr/bin/env python3
"""Derive a rule file from a policy, mechanically.

`docs/rule-lifecycle.md` folds `policies/*.yaml` into the rule file: the priority
rules become the softening conditions, and `review` reads only the rule file. This
script is the transition — it writes the first rule file out of a policy that is
already in force, so the two can be compared before anything is deleted.

What it cannot derive, it leaves empty rather than inventing:

- `idiom_hints` and `benign_twins` are knowledge about real code. A policy never
  had them. Every rule therefore arrives unable to block, and the run log says so.
  Anchoring them is curation's job, from exploration files.
- `evidence` is the same: nothing in a policy records where a rule was learned.

Usage: scripts/derive-rules-from-policy.py policies/default.yaml rules/error-handling.yaml
"""

import sys

import yaml

HEADER = """\
# Derived mechanically from {source} (policy `{policy}` v{version}).
#
# Every rule keeps its policy id, its `because` text and a prose rendering of its
# condition, and the disposition follows the priority it used to assign:
# {blocking} blocking, {advisory} advisory.
#
# No rule carries `idiom_hints`, `benign_twins` or `evidence`: a policy never had
# them, and inventing them here would be the guessing this design removes. A
# blocking rule without an idiom cannot be anchored, so it can only advise until
# curation adds anchors from real code. `review --rules` says so on every run.
#
# The policy's fallback was `{unknown_rule}`; with two levels the rule's own
# `default` is the decision and a fact that cannot be established softens nothing.
"""


def render_pattern(value) -> str:
    if isinstance(value, dict):
        value = value.get("in") or value.get("eq") or []
    if isinstance(value, str):
        value = [value]
    return " or ".join(str(v) for v in value)


def render_condition(node) -> str:
    if not isinstance(node, dict):
        return str(node)
    if "all" in node:
        return " and ".join(render_condition(part) for part in node["all"])
    if "any" in node:
        return " or ".join(f"({render_condition(part)})" for part in node["any"])
    if "any_other" in node:
        return "no other rule matched"
    if "pattern_id" in node:
        return f"the pattern is {render_pattern(node['pattern_id'])}"
    if "fact" in node:
        fact = node["fact"]
        if "eq" in node:
            return f"{fact} is {node['eq']}"
        if "in" in node:
            return f"{fact} is one of {', '.join(map(str, node['in']))}"
        if "not_in" in node:
            return f"{fact} is not one of {', '.join(map(str, node['not_in']))}"
    return str(node)


def pattern_ids(node, found):
    if isinstance(node, dict):
        for key, value in node.items():
            if key == "pattern_id":
                if isinstance(value, dict):
                    value = value.get("in") or value.get("eq") or []
                if isinstance(value, str):
                    value = [value]
                found.extend(str(v) for v in value)
            else:
                pattern_ids(value, found)
    elif isinstance(node, list):
        for item in node:
            pattern_ids(item, found)
    return found


def main(source: str, target: str) -> int:
    with open(source, encoding="utf-8") as handle:
        policy = yaml.safe_load(handle)

    rules = []
    blocking = advisory = 0
    for rule in policy["rules"]:
        if rule["then"] in ("P0", "P1"):
            disposition = "blocking"
            blocking += 1
        else:
            disposition = "advisory"
            advisory += 1
        condition = render_condition(rule["when"])
        statement = f"{rule['because'].rstrip('.')}. Applies when {condition}."
        rules.append(
            {
                "id": rule["id"],
                "statement": statement,
                "default": disposition,
                "gym_labels": pattern_ids(rule["when"], []),
                "idiom_hints": [],
                "evidence": [],
                "benign_twins": [],
            }
        )

    document = {
        "kind": "errwise-rules",
        "version": 1,
        "scope": policy["policy"],
        "applies_to": ["**"],
        "rules": rules,
    }
    header = HEADER.format(
        source=source,
        policy=policy["policy"],
        version=policy["version"],
        blocking=blocking,
        advisory=advisory,
        unknown_rule=policy.get("unknown_rule", "-"),
    )
    with open(target, "w", encoding="utf-8") as handle:
        handle.write(header)
        yaml.safe_dump(document, handle, sort_keys=False, allow_unicode=True, width=100)
    print(f"{target}: {len(rules)} rule(s), {blocking} blocking, {advisory} advisory")
    return 0


if __name__ == "__main__":
    if len(sys.argv) != 3:
        print(__doc__)
        raise SystemExit(2)
    raise SystemExit(main(sys.argv[1], sys.argv[2]))
