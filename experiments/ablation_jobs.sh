#!/usr/bin/env bash
# Print the five commands that make up the recall arm of the prompt ablation,
# so each can be launched as its own detached spawn job and run in parallel.
#
#   ablation_jobs.sh            # print the commands (nothing started)
#   ablation_jobs.sh --run-one control 3   # run exactly one, used by the job
#
# The commands are printed rather than executed here because a detached job has
# to be owned by the job runner, not by this shell: a child of this script would
# die with the script.
#
# Parallelism is a deliberate, documented choice. The archived control arm ran
# its five reviews one after another; these five run at once. If the pinned
# provider throttles under the load, that shows up as transport_retries and
# longer wall time in run.json and must be reported, not smoothed over.
set -euo pipefail

SRC="${SRC:-/home/lochmann/errwise}"
EXPERIMENT_DIR="${EXPERIMENT_DIR:-/home/lochmann/errwise-experiments}"
STAMP="${STAMP:-prompt-ablation-$(date +%Y%m%d)}"
OUT_ROOT="${OUT_ROOT:-$EXPERIMENT_DIR/$STAMP}"
RUNS="${RUNS:-5}"
ARM="${ARM:-recall}"

if [[ "${1:-}" == "--run-one" ]]; then
  arm="${2:?arm required}"
  index="${3:?index required}"
  exec "$SRC/experiments/ablation_run_one.sh" "$arm" "$index"
fi

if [[ ! -f "$OUT_ROOT/provenance.json" ]]; then
  echo "not prepared yet: $OUT_ROOT/provenance.json is missing" >&2
  echo "run experiments/ablation_prepare.sh first" >&2
  exit 2
fi

cat <<EOF
Recall arm of the prompt ablation: $RUNS runs, launched in parallel.
Campaign: $OUT_ROOT
One spawn job per run, named ablation-$ARM-<n>:

EOF
for i in $(seq 1 "$RUNS"); do
  printf 'spawn start %s -> %s\n' \
    "ablation-$ARM-$i" \
    "STAMP=$STAMP $SRC/experiments/ablation_jobs.sh --run-one $ARM $i"
done
cat <<EOF

Control arm: the archived campaign $EXPERIMENT_DIR/agentic-baseline-20261207
(verified equivalent at prepare time; not re-run).

After the jobs finish:
  python3 $SRC/experiments/analyze_prompt_ablation.py \\
    --arm control='$EXPERIMENT_DIR/agentic-baseline-20261207/agentic-run-*' \\
    --arm recall='$OUT_ROOT/recall-run-*' \\
    --baseline-pi='$EXPERIMENT_DIR/baseline-pi-20261207' \\
    --json $OUT_ROOT/report.json
EOF