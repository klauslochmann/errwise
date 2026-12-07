#!/usr/bin/env bash
# Run the agentic arm over a narrowed corpus: source only, no prose.
#
# Why this exists. `docs/agentic-vs-baseline.md` measured the agentic mode over
# the whole repository (61 files, 834 259 bytes) and found that the mode reads
# selectively in exactly one unit — the 32-file unit whose inventory is mostly
# `.github/` templates, licences and site stubs — and submits with 16 of those
# files unread. Units 2-6 are pure source and were read in full, every run.
#
# So the recall loss has a candidate explanation that has nothing to do with the
# mode's prompt: the agent is declining to read non-code, in a corpus that is
# mostly non-code. Narrowing the corpus to `src/**/*.rs` removes the thing it
# skips. If the mode then matches single-shot, the loss was corpus-driven; if it
# still trails, the mode's own prompt or budget is at fault.
#
# The single-shot arm is run here too, on the same narrowed corpus, so the
# comparison is a comparison and not two experiments subtracted from each other.
# Reusing the whole-repo single-shot arm would be wrong: the corpus is the
# variable under test.
#
# Everything else is pinned exactly as in the whole-repo campaign: the same
# revision, model, provider slug, temperature, unit cap, round budget, and the
# same `--runs 1` so the campaign supplies the repetition.
set -euo pipefail

RUNS="${RUNS:-5}"
MODEL="${MODEL:-deepseek/deepseek-v4.1-flash}"
PROVIDER_SLUG="${PROVIDER_SLUG:-cohere}"
REPO="${REPO:-/home/lochmann/thegan-pinned-0d9c52a}"
EXPERIMENT_DIR="${EXPERIMENT_DIR:-/home/lochmann/errwise-experiments}"
BIN="${BIN:-/home/lochmann/errwise/target/debug/errwise}"
ERRWISE_ENV="${ERRWISE_ENV:-/home/lochmann/.config/thegan/env}"
INCLUDE="${INCLUDE:-src/**/*.rs}"
MAX_UNIT_CHARS="${MAX_UNIT_CHARS:-200000}"
TEMPERATURE="${TEMPERATURE:-0.0}"
MAX_STEPS="${MAX_STEPS:-50}"

STAMP="${STAMP:-agentic-rust-src-$(date +%Y%m%d)}"
OUT_ROOT="$EXPERIMENT_DIR/$STAMP"
mkdir -p "$OUT_ROOT"

if [[ ! -x "$BIN" ]]; then
  echo "errwise binary not found at $BIN" >&2
  exit 2
fi

set -a
# shellcheck disable=SC1090
. "$ERRWISE_ENV"
set +a
if [[ -z "${OPENROUTER_API_KEY:-}" ]]; then
  echo "OPENROUTER_API_KEY is not set" >&2
  exit 2
fi

REPO_HEAD="$(git -C "$REPO" rev-parse HEAD)"
echo "frozen revision: $REPO_HEAD"
echo "include: $INCLUDE  runs: $RUNS  model: $MODEL  slug: $PROVIDER_SLUG"

python3 - "$OUT_ROOT/provenance.json" "$BIN" "$REPO_HEAD" "$INCLUDE" <<'PY'
import hashlib, json, subprocess, sys, datetime, pathlib
target, binary, head, include = sys.argv[1:5]
src = pathlib.Path("/home/lochmann/errwise")
def sha(path):
    return hashlib.sha256(pathlib.Path(path).read_bytes()).hexdigest()
record = {
    "campaign": pathlib.Path(target).parent.name,
    "kind": "errwise-agentic-vs-single-shot",
    "corpus": include,
    "started_at": datetime.datetime.now(datetime.timezone.utc).isoformat(),
    "repo_head": head,
    "binary_sha256": sha(binary),
    "git_head": subprocess.run(["git", "-C", str(src), "rev-parse", "HEAD"],
                               capture_output=True, text=True).stdout.strip(),
    "git_dirty": bool(subprocess.run(["git", "-C", str(src), "status", "--porcelain"],
                                     capture_output=True, text=True).stdout.strip()),
    "artifacts_sha256": {
        name: sha(src / name)
        for name in ("prompts/review.md",
                     "schemas/read-file.schema.json", "schemas/findings.schema.json")
    },
}
pathlib.Path(target).write_text(json.dumps(record, indent=2, sort_keys=True) + "\n")
PY

# NOTE: this script drove two arms, single-shot and agentic, to measure the
# difference between them. The single-shot path is gone from the current build,
# so from this revision on there is one arm and `--max-steps` is the only knob.
# The archived campaign in ~/errwise-experiments was produced by the revision
# that still had both arms.
FAILED=()
run_one() {  # $1 arm, $2 index
  local arm="$1" i="$2"
  local out="$OUT_ROOT/$arm-run-$i"
  if [[ -f "$out/findings.scored.json" && "${FORCE:-0}" != "1" ]]; then
    echo "=== $arm run $i already complete, keeping $out ==="
    return 0
  fi
  rm -rf "$out"
  echo "=== $arm run $i/$RUNS -> $out ==="
  local extra=(--max-steps "$MAX_STEPS")
  set +e
  "$BIN" review repo \
    --repo "$REPO" \
    --provider openrouter \
    --model "$MODEL" \
    --provider-slug "$PROVIDER_SLUG" \
    --temperature "$TEMPERATURE" \
    --include "$INCLUDE" \
    --max-unit-chars "$MAX_UNIT_CHARS" \
    --runs 1 \
    "${extra[@]}" \
    --output "$out" >> "$out/run.log" 2>&1
  local code=$?
  set -e
  echo "  exit code: $code"
  [[ $code -gt 1 ]] && FAILED+=("$arm-$i")
  local now; now="$(git -C "$REPO" rev-parse HEAD)"
  if [[ "$now" != "$REPO_HEAD" ]]; then
    echo "repository HEAD changed during the experiment: $REPO_HEAD -> $now" >&2
    exit 3
  fi
}

for i in $(seq 1 "$RUNS"); do
  run_one single-shot "$i"
  run_one agentic "$i"
done

echo "=== deterministic scoring check ==="
for d in "$OUT_ROOT"/*-run-*; do
  [[ -f "$d/findings.raw.json" ]] || continue
  "$BIN" score --input "$d/findings.raw.json" --output "$d/rescore" >/dev/null || true
  if diff -q <(python3 -c "import json;print(json.dumps(json.load(open('$d/findings.scored.json')),sort_keys=True))") \
             <(python3 -c "import json;print(json.dumps(json.load(open('$d/rescore/findings.scored.json')),sort_keys=True))") >/dev/null; then
    echo "$(basename "$d"): scoring reproduced exactly"
  else
    echo "$(basename "$d"): SCORING DIFFERS (policy is not deterministic)" >&2
  fi
done

echo "=== per-arm stability ==="
for arm in single-shot agentic; do
  dirs=()
  for d in "$OUT_ROOT/$arm"-run-*; do
    [[ -f "$d/findings.scored.json" ]] && dirs+=("$d")
  done
  if [[ ${#dirs[@]} -lt 2 ]]; then
    echo "$arm: only ${#dirs[@]} complete run(s), skipping" >&2
    continue
  fi
  echo "--- $arm (${#dirs[@]} runs)"
  python3 "$EXPERIMENT_DIR/analyze_stability.py" "${dirs[@]}" \
    --json "$OUT_ROOT/$arm-stability.json" | tee "$OUT_ROOT/$arm-stability.txt"
done

echo "=== agentic round diagnostics ==="
python3 - "$OUT_ROOT" <<'PY'
import json, sys, pathlib
root = pathlib.Path(sys.argv[1])
for run in sorted(root.glob("agentic-run-*"), key=lambda p: int(p.name.split("-")[-1])):
    rounds = reads = rejected = trunc = stalls = compactions = 0
    unread = {}
    for status in sorted((run / "units").glob("unit-*/status.json")):
        data = json.loads(status.read_text())
        summary = data.get("summary", {})
        stalls += summary.get("stalls") or 0
        trunc += summary.get("truncated_rounds") or 0
        compactions += summary.get("compactions") or 0
        read_paths = set()
        last = None
        for line in (status.parent / "rounds.jsonl").open():
            step = json.loads(line)
            last = step
            read_paths.update(step.get("read_paths") or [])
        if last is None:
            continue
        rounds += last.get("rounds") or last.get("round") or 0
        reads += last.get("reads") or 0
        rejected += last.get("rejected_rounds") or 0
        skipped = [f for f in data.get("files", []) if f not in read_paths]
        if skipped:
            unread[status.parent.name] = len(skipped)
    print(f"{run.name}: {rounds} rounds, {reads} reads, {rejected} rejected, "
          f"{trunc} truncated, {stalls} stalls, {compactions} compactions, "
          f"units with unread files: {unread or 'none'}")
PY

echo "campaign dir: $OUT_ROOT"
if [[ ${#FAILED[@]} -gt 0 ]]; then
  echo "note: ${#FAILED[@]} run(s) hit a technical error: ${FAILED[*]}" >&2
fi
