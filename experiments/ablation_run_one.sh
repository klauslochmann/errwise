#!/usr/bin/env bash
# One run of the prompt ablation. Built to be launched as a single detached
# spawn job per run, so the five runs of the campaign proceed in parallel
# instead of one after another.
#
#   ablation_run_one.sh <control|recall> <index>
#
# The script refuses to do anything expensive until the campaign provenance
# exists: the provenance hashes both binaries and both prompts, and a run that
# started before it was written could not be attributed to a condition.
set -euo pipefail

ARM="${1:?usage: ablation_run_one.sh <control|recall> <index>}"
INDEX="${2:?usage: ablation_run_one.sh <control|recall> <index>}"
if [[ "$ARM" != "control" && "$ARM" != "recall" ]]; then
  echo "arm must be control or recall, got: $ARM" >&2
  exit 2
fi
if ! [[ "$INDEX" =~ ^[0-9]+$ ]]; then
  echo "index must be a number, got: $INDEX" >&2
  exit 2
fi

MODEL="${MODEL:-deepseek/deepseek-v4.1-flash}"
PROVIDER_SLUG="${PROVIDER_SLUG:-cohere}"
REPO="${REPO:-/home/lochmann/thegan-pinned-0d9c52a}"
EXPERIMENT_DIR="${EXPERIMENT_DIR:-/home/lochmann/errwise-experiments}"
ERRWISE_ENV="${ERRWISE_ENV:-/home/lochmann/.config/thegan/env}"
MAX_UNIT_CHARS="${MAX_UNIT_CHARS:-200000}"
TEMPERATURE="${TEMPERATURE:-0.0}"
MAX_STEPS="${MAX_STEPS:-50}"
STAMP="${STAMP:-prompt-ablation-$(date +%Y%m%d)}"
OUT_ROOT="${OUT_ROOT:-$EXPERIMENT_DIR/$STAMP}"
BUILD_ROOT="${BUILD_ROOT:-$EXPERIMENT_DIR/$STAMP-builds}"
BIN="$BUILD_ROOT/$ARM/target/debug/errwise"
OUT="$OUT_ROOT/$ARM-run-$INDEX"

if [[ ! -f "$OUT_ROOT/provenance.json" ]]; then
  echo "provenance missing: $OUT_ROOT/provenance.json" >&2
  echo "run experiments/ablation_prepare.sh first" >&2
  exit 2
fi
if [[ ! -x "$BIN" ]]; then
  echo "binary missing: $BIN" >&2
  exit 2
fi

if [[ -f "$OUT/findings.scored.json" && "${FORCE:-0}" != "1" ]]; then
  echo "=== $ARM run $INDEX already complete, keeping $OUT ==="
  exit 0
fi

set -a
# shellcheck disable=SC1090
. "$ERRWISE_ENV"
set +a
if [[ -z "${OPENROUTER_API_KEY:-}" ]]; then
  echo "OPENROUTER_API_KEY is not set" >&2
  exit 2
fi

# NOTE: the binary this runs is the recall arm, built at ERRWISE_HEAD by
# ablation_prepare.sh. Keep the flags in step with that revision, not with the
# current one.
REPO_HEAD="$(git -C "$REPO" rev-parse HEAD)"
rm -rf "$OUT"
mkdir -p "$OUT"
echo "=== $ARM run $INDEX -> $OUT ==="
echo "corpus $REPO at $REPO_HEAD"
echo "binary $BIN sha256:$(sha256sum "$BIN" | cut -d' ' -f1)"

started="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
set +e
"$BIN" review repo \
  --repo "$REPO" \
  --provider openrouter \
  --model "$MODEL" \
  --provider-slug "$PROVIDER_SLUG" \
  --temperature "$TEMPERATURE" \
  --max-unit-chars "$MAX_UNIT_CHARS" \
  --runs 1 \
  --max-steps "$MAX_STEPS" \
  --output "$OUT" >> "$OUT/run.log" 2>&1
code=$?
set -e
finished="$(date -u +%Y-%m-%dT%H:%M:%SZ)"
echo "exit code: $code"

# Exit 1 means a blocking finding, which is the expected outcome, not an error.
# Exit 2 is a technical error and has to be visible in the job list.
python3 - "$OUT/job.json" "$ARM" "$INDEX" "$code" "$started" "$finished" \
  "$REPO_HEAD" "$MODEL" "$PROVIDER_SLUG" "$MAX_UNIT_CHARS" "$MAX_STEPS" <<'PY'
import json, pathlib, sys
out, arm, index, code, started, finished, repo_head, model, slug, unitcap, steps = sys.argv[1:]
record = {
    "arm": arm,
    "index": int(index),
    "exit_code": int(code),
    "started_at": started,
    "finished_at": finished,
    "thegan_repo_head": repo_head,
    "model": model,
    "provider_slug": slug,
    "max_unit_chars": int(unitcap),
    "max_steps": int(steps),
    "technical_error": int(code) > 1,
}
pathlib.Path(out).write_text(json.dumps(record, indent=2, sort_keys=True) + "\n")
PY

# Local, free determinism check: re-score the raw findings and compare. A
# difference here means the policy layer, not the model, is unstable.
if [[ -f "$OUT/findings.raw.json" ]]; then
  "$BIN" score --input "$OUT/findings.raw.json" --output "$OUT/rescore" >/dev/null 2>&1 || true
  if [[ -f "$OUT/rescore/findings.scored.json" ]] && diff -q \
    <(python3 -c "import json;print(json.dumps(json.load(open('$OUT/findings.scored.json')),sort_keys=True))") \
    <(python3 -c "import json;print(json.dumps(json.load(open('$OUT/rescore/findings.scored.json')),sort_keys=True))") >/dev/null; then
    echo "scoring reproduced exactly"
  else
    echo "SCORING DIFFERS" >&2
  fi
fi

if [[ "$(git -C "$REPO" rev-parse HEAD)" != "$REPO_HEAD" ]]; then
  echo "thegan revision moved during the run: $REPO_HEAD" >&2
  exit 3
fi
echo "=== $ARM run $INDEX done (exit $code) ==="
exit "$code"