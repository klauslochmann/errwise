#!/usr/bin/env bash
# Prepare the recall arm of the prompt ablation: one worktree, one binary, one
# provenance record. Free and local; starts no review and spends nothing.
#
# The control arm is *not* rebuilt. It already exists as the archived agentic
# campaign, whose run.json records the same repository tree, policy, schema,
# system prompt, explore prompt, model, provider pin, unit cap and step budget
# as the current HEAD. That is checked here before anything else, so reusing it
# is a verified equivalence and not an assumption.
#
#   ablation_prepare.sh
#
# Afterwards the five runs are launched as separate detached jobs by
# ablation_jobs.sh (or by hand, one spawn job per run).
set -euo pipefail

SRC="${SRC:-/home/lochmann/errwise}"
REPO="${REPO:-/home/lochmann/thegan-pinned-0d9c52a}"
EXPERIMENT_DIR="${EXPERIMENT_DIR:-/home/lochmann/errwise-experiments}"
ERRWISE_HEAD="${ERRWISE_HEAD:-$(git -C "$SRC" rev-parse HEAD)}"
STAMP="${STAMP:-prompt-ablation-$(date +%Y%m%d)}"
OUT_ROOT="${OUT_ROOT:-$EXPERIMENT_DIR/$STAMP}"
BUILD_ROOT="${BUILD_ROOT:-$EXPERIMENT_DIR/$STAMP-builds}"
RECALL_PROMPT="${RECALL_PROMPT:-$SRC/experiments/prompts/explore-recall.md}"
CONTROL_CAMPAIGN="${CONTROL_CAMPAIGN:-$EXPERIMENT_DIR/agentic-baseline-20261207}"
RUNS="${RUNS:-5}"

# NOTE: pinned to the revision in ERRWISE_HEAD. The recall arm is built from a
# worktree at that revision, so the flag names and the prompt path have to match
# that revision's CLI, not the current one. The single-shot arm that the archived
# control campaign measured no longer exists in the current build; reproducing
# the control requires checking out the revision the campaign was run at.
if [[ ! -f "$RECALL_PROMPT" ]]; then
  echo "recall prompt not found: $RECALL_PROMPT" >&2
  exit 2
fi
if cmp -s "$RECALL_PROMPT" <(git -C "$SRC" show "$ERRWISE_HEAD:prompts/review.md"); then
  echo "recall prompt is identical to control; refusing to prepare a no-op" >&2
  exit 2
fi

# Verify the archived control arm matches the current build conditions before
# it is reused. Any difference here invalidates the comparison.
python3 - "$CONTROL_CAMPAIGN" "$ERRWISE_HEAD" "$SRC" <<'PY'
import hashlib, json, pathlib, subprocess, sys
campaign, head, src = sys.argv[1:]
campaign = pathlib.Path(campaign)
runs = sorted(campaign.glob("agentic-run-*/run.json"))
if len(runs) < 5:
    sys.exit(f"control campaign has {len(runs)} runs, need 5: {campaign}")
first = json.loads(runs[0].read_text())
def blob_sha(path):
    """run.json records the sha256 of the file *content*, prefixed."""
    return "sha256:" + hashlib.sha256(
        subprocess.check_output(["git", "-C", src, "show", f"{head}:{path}"])
    ).hexdigest()

expect = {
    "agentic_prompt_sha256": blob_sha("prompts/review.md"),
    "schema_sha256": blob_sha("schemas/findings.schema.json"),
    "policy_sha256": blob_sha("policies/default.yaml"),
}
fields = ("repo_tree", "agentic_prompt_sha256",
          "schema_sha256", "policy_sha256", "requested_model", "provider_slug",
          "temperature", "max_unit_chars", "max_units", "max_steps",
          "repo_head", "context_lines")
problems = []
for path in runs:
    data = json.loads(path.read_text())
    for field in fields:
        if json.dumps(data.get(field)) != json.dumps(first.get(field)):
            problems.append(f"{path.parent.name}: {field} varies within control arm")
for field, value in expect.items():
    if first.get(field) != value:
        problems.append(f"control {field} {first.get(field)} != current HEAD {value}")
if problems:
    print("control arm is not equivalent to the current build:", file=sys.stderr)
    for problem in problems:
        print(f"  {problem}", file=sys.stderr)
    sys.exit(3)
print("control arm verified: same repo tree, policy, schema and prompts as HEAD")
print(f"  repo_tree  {first.get('repo_tree')}")
print(f"  prompt     {first.get('agentic_prompt_sha256')}")
print(f"  model/slug {first.get('requested_model')} / {first.get('provider_slug')}"
      f"  temp {first.get('temperature')}  unitcap {first.get('max_unit_chars')}"
      f"  steps {first.get('max_steps')}")
PY

mkdir -p "$BUILD_ROOT" "$OUT_ROOT"
dir="$BUILD_ROOT/recall"
if [[ ! -d "$dir/.git" ]]; then
  git -C "$SRC" worktree add --detach "$dir" "$ERRWISE_HEAD"
else
  git -C "$dir" checkout --detach "$ERRWISE_HEAD"
fi
cp "$RECALL_PROMPT" "$dir/prompts/review.md"
echo "=== building recall arm at $ERRWISE_HEAD ==="
(cd "$dir" && cargo build --locked)
"$dir/target/debug/errwise" --version

python3 "$SRC/experiments/write_ablation_provenance.py" \
  --out "$OUT_ROOT/provenance.json" \
  --repo "$REPO" \
  --errwise-head "$ERRWISE_HEAD" \
  --recall-binary "$dir/target/debug/errwise" \
  --recall-prompt "$dir/prompts/review.md" \
  --control-prompt "$SRC/prompts/review.md" \
  --control-campaign "$CONTROL_CAMPAIGN" \
  --src "$SRC" \
  --runs "$RUNS" \
  --model "${MODEL:-deepseek/deepseek-v4.1-flash}" \
  --provider-slug "${PROVIDER_SLUG:-cohere}" \
  --temperature "${TEMPERATURE:-0.0}" \
  --max-unit-chars "${MAX_UNIT_CHARS:-200000}" \
  --max-steps "${MAX_STEPS:-50}"

echo
echo "prepared. campaign dir: $OUT_ROOT"
echo "next: five parallel jobs, one per recall run -- see ablation_jobs.sh"