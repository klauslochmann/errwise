#!/usr/bin/env bash
# Run the Errwise stability experiment: N identical reviews of one frozen
# revision, then check that the deterministic part really is deterministic.
#
# Every knob that could explain a difference is pinned here. Nothing is left to
# the provider: the upstream is pinned to a single OpenRouter endpoint and
# fallbacks are disabled, so a change in routing cannot masquerade as model
# disagreement.
set -euo pipefail

RUNS="${RUNS:-5}"
MODEL="${MODEL:-deepseek/deepseek-v4.1-flash}"
PROVIDER_SLUG="${PROVIDER_SLUG:-cohere}"
REPO="${REPO:-/home/lochmann/thegan}"
EXPERIMENT_DIR="${EXPERIMENT_DIR:-/home/lochmann/errwise-experiments}"
BIN="${BIN:-/home/lochmann/errwise/target/debug/errwise}"
ERRWISE_ENV="${ERRWISE_ENV:-/home/lochmann/.config/thegan/env}"
MAX_UNIT_CHARS="${MAX_UNIT_CHARS:-200000}"
TEMPERATURE="${TEMPERATURE:-0.0}"
# DeepSeek reasons at effort "high" and its reasoning tokens come out of this
# same budget. At 16000 the reasoning alone consumed the whole allowance on the
# larger units, so the model never reached the submit_findings call and the run
# died with a technical error. The budget only costs anything if it is used, so
# it is set far above the observed need rather than just above it.
MAX_OUTPUT_TOKENS="${MAX_OUTPUT_TOKENS:-65536}"

RUNS_DIR="$EXPERIMENT_DIR/runs"
mkdir -p "$RUNS_DIR"

if [[ ! -x "$BIN" ]]; then
  echo "errwise binary not found at $BIN" >&2
  exit 2
fi

# Load the OpenRouter key without echoing it.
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
echo "runs: $RUNS  model: $MODEL  provider: $PROVIDER_SLUG  max_unit_chars: $MAX_UNIT_CHARS  max_output_tokens: $MAX_OUTPUT_TOKENS"
FAILED_RUNS=()

for i in $(seq 1 "$RUNS"); do
  out="$RUNS_DIR/run-$i"
  rm -rf "$out"
  echo "=== run $i/$RUNS -> $out ==="
  set +e
  "$BIN" review repo \
    --repo "$REPO" \
    --provider openrouter \
    --model "$MODEL" \
    --provider-slug "$PROVIDER_SLUG" \
    --temperature "$TEMPERATURE" \
    --max-output-tokens "$MAX_OUTPUT_TOKENS" \
    --max-unit-chars "$MAX_UNIT_CHARS" \
    --output "$out"
  code=$?
  set -e
  # Exit 1 means a blocking finding, which is expected; exit 2 is a technical
  # error (for example an aborted unit). Record it and keep going so one bad
  # run does not throw away the whole experiment.
  echo "run $i exit code: $code"
  if [[ $code -eq 2 ]]; then
    echo "run $i failed with a technical error" >&2
    FAILED_RUNS+=("$i")
  fi
  # Guard against the repository moving under us mid-experiment.
  now="$(git -C "$REPO" rev-parse HEAD)"
  if [[ "$now" != "$REPO_HEAD" ]]; then
    echo "repository HEAD changed during the experiment: $REPO_HEAD -> $now" >&2
    exit 3
  fi
done

echo "=== deterministic scoring check ==="
# Re-score every run's raw findings with the same policy and confirm the
# priorities are reproduced exactly. This proves the policy layer is stable and
# isolates any instability to the model's facts.
for i in $(seq 1 "$RUNS"); do
  out="$RUNS_DIR/run-$i"
  if [[ ! -f "$out/findings.raw.json" ]]; then
    echo "run $i: no findings.raw.json (run aborted), skipping"
    continue
  fi
  # `score` exits 1 when it finds blocking findings, which is not an error here.
  "$BIN" score --input "$out/findings.raw.json" --output "$out/rescore" >/dev/null || true
  if diff -q <(python3 -c "import json,sys;print(json.dumps(json.load(open('$out/findings.scored.json')),sort_keys=True))") \
             <(python3 -c "import json,sys;print(json.dumps(json.load(open('$out/rescore/findings.scored.json')),sort_keys=True))") >/dev/null; then
    echo "run $i: scoring reproduced exactly"
  else
    echo "run $i: SCORING DIFFERS (policy is not deterministic)" >&2
  fi
done

echo "=== analysis ==="
usable=()
for i in $(seq 1 "$RUNS"); do
  [[ -f "$RUNS_DIR/run-$i/findings.scored.json" ]] && usable+=("$RUNS_DIR/run-$i")
done
if [[ ${#usable[@]} -lt 2 ]]; then
  echo "fewer than 2 complete runs (${#usable[@]}); nothing to compare" >&2
  exit 4
fi
echo "analysing ${#usable[@]} complete run(s)"
python3 "$EXPERIMENT_DIR/analyze_stability.py" "${usable[@]}" \
  --json "$EXPERIMENT_DIR/stability.json" | tee "$EXPERIMENT_DIR/stability.txt"

if [[ ${#FAILED_RUNS[@]} -gt 0 ]]; then
  echo "note: ${#FAILED_RUNS[@]} run(s) aborted: ${FAILED_RUNS[*]}" >&2
fi
