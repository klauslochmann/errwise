#!/usr/bin/env bash
# Run the cross-tool baseline: the same units Errwise reviewed, handed to the
# general-purpose `pi` coding agent, N times, on the same frozen revision.
#
# The point is a second, independent reviewer over the *identical* input, so:
#   - cwd is a pinned worktree of the revision the Errwise runs used;
#   - the file list per unit is taken from Errwise's own status.json, not from a
#     fresh glob, so the two tools see exactly the same files;
#   - the model is the same one Errwise used, isolating the harness as the only
#     variable changed on purpose.
set -euo pipefail

RUNS="${RUNS:-5}"
MODEL="${MODEL:-openrouter/deepseek/deepseek-v4.1-flash}"
THINKING="${THINKING:-high}"
REPO="${REPO:-/home/lochmann/thegan-pinned-0d9c52a}"
UNITS_SRC="${UNITS_SRC:-/home/lochmann/errwise-experiments/single-run-a-20261206/runs/run-1/units}"
EXPERIMENT_DIR="${EXPERIMENT_DIR:-/home/lochmann/errwise-experiments}"
OUT="${OUT:-$EXPERIMENT_DIR/baseline-pi-$(date +%Y%m%d)}"
PROMPT_FILE="${PROMPT_FILE:-/home/lochmann/errwise/experiments/baseline_prompt.md}"

export PATH="$HOME/.local/share/pi-node/current/bin:$HOME/.pi/agent/bin:$PATH"
command -v pi >/dev/null || { echo "pi not on PATH" >&2; exit 2; }
[[ -d "$REPO/.git" || -f "$REPO/.git" ]] || { echo "pinned repo missing: $REPO" >&2; exit 2; }

mkdir -p "$OUT"
echo "frozen revision: $(git -C "$REPO" rev-parse HEAD)"
echo "model: $MODEL  thinking: $THINKING  runs: $RUNS"
echo "units: $UNITS_SRC"
echo "out:   $OUT"

# Split the prompt template into the part before the file list and the part
# after it, so each call gets its own file list inserted at {FILES}.
awk '/^\{FILES\}$/{exit} {print}' "$PROMPT_FILE" > "$OUT/prompt.head"
awk 'f{print} /^\{FILES\}$/{f=1}' "$PROMPT_FILE" > "$OUT/prompt.tail"

for i in $(seq 1 "$RUNS"); do
  run_dir="$OUT/pi-run-$i"
  mkdir -p "$run_dir"
  for unit_path in "$UNITS_SRC"/unit-*; do
    unit="$(basename "$unit_path")"
    files_json="$unit_path/status.json"
    [[ -f "$files_json" ]] || { echo "skip $unit: no status.json" >&2; continue; }
    # One repo-relative path per line, straight from Errwise's own record.
    python3 -c 'import json,sys;print("\n".join(json.load(open(sys.argv[1]))["files"]))' "$files_json" > "$run_dir/$unit.files"
    prompt="$run_dir/$unit.prompt"
    cat "$OUT/prompt.head" "$run_dir/$unit.files" "$OUT/prompt.tail" > "$prompt"
    n=$(wc -l < "$run_dir/$unit.files")
    echo "=== pi-run $i / $unit ($n files) ==="
    ( cd "$REPO" && pi \
        --model "$MODEL" \
        --thinking "$THINKING" \
        --mode json \
        --no-session \
        --tools read \
        -p "$(cat "$prompt")" ) > "$run_dir/$unit.jsonl" 2> "$run_dir/$unit.err" || {
      echo "  $unit exited non-zero" >&2
    }
    cp "$files_json" "$run_dir/$unit.status.json"
    echo "  bytes: $(wc -c < "$run_dir/$unit.jsonl")"
  done
done

echo "=== extract answers ==="
python3 /home/lochmann/errwise/experiments/extract_pi_findings.py "$OUT" || true
echo "done: $OUT"
