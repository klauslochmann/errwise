#!/usr/bin/env bash
# Records the README demo: types each command, then runs exactly that command
# against a copy of the demo project in its own git repository. Needs
# OPENROUTER_API_KEY, errwise on PATH, asciinema and npx (for svg-term-cli).
# Writes docs/demo/demo.svg.
#
#   docs/demo/record.sh            # record
#   docs/demo/record.sh --play     # the scene itself, run by the recording
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"

if [[ "${1:-}" != "--play" ]]; then
  work="$(mktemp -d)"
  cp -r "$here/payments" "$here/errwise-rules.yaml" "$work/"
  (cd "$work" && git init -q && git add . \
    && git -c user.name=demo -c user.email=demo@example.com commit -qm demo)
  # Thegan's per-call progress lines are left out of the recording; errwise's
  # own output is unchanged.
  (cd "$work" && THEGAN_LOG=quiet asciinema rec --overwrite --cols 104 --rows 34 \
    -c "bash '$here/record.sh' --play" "$work/demo.cast")
  npx --yes svg-term-cli --in "$work/demo.cast" --out "$here/demo.svg" --window \
    --width 104 --height 34
  echo "written: $here/demo.svg"
  exit 0
fi

type_line() {
  printf '\033[1;32m$\033[0m '
  local text="$1"
  for ((i = 0; i < ${#text}; i++)); do printf '%s' "${text:i:1}"; sleep 0.02; done
  printf '\n'
  sleep 0.5
}

# Show a command, then run exactly it.
run() {
  type_line "$1"
  set +e
  eval "$1"
  code=$?
  set -e
}

clear
run "sed -n 6,25p payments/billing.py"
sleep 2.5
echo
run "errwise review repo --repo . --rules errwise-rules.yaml --runs 1 --provider openrouter --model deepseek/deepseek-v4.1-flash"
review_code=$code
sleep 2
echo
type_line "echo \$?"
echo "$review_code"
sleep 1
echo
run "head -3 .errwise/review.md && grep '^\*\*' .errwise/review.md"
sleep 4
