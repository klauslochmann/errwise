# The agentic exploration round

Errwise is a deterministic harness around a single forced tool call. This
document describes the one optional mode that changes what the model may do
inside a unit, why it is opt-in, and exactly where its limits are.

## Why

The [cross-tool baseline](cross-tool-baseline.md) compared Errwise with an
independent agentic reviewer over the same 61 files at one frozen commit:

| | Errwise | agentic loop |
|---|---:|---:|
| anchors in the five-run union | 51 | 144 |
| shared anchors | 31 | |
| mean pairwise Jaccard (own runs) | 0.383 | 0.424 |
| anchors in one run, verified actionable | | ~55–60 % |

The loop finds materially more and is not less repeatable. It also inflates
severity by about one level and occasionally stops early. The conclusion taken
from that experiment was: **the loop as a detector, Errwise as the gate.**

`--agentic` is that conclusion as a mode: the model gets more reach inside the
unit, and the deterministic parts — validation, priorities, exit codes — stay
exactly where they were.

## What changes, and what does not

Changes:

- Each unit is a short conversation instead of one request. Every round is a
  tool call (`tool_choice: required`), so free-form prose is a typed
  `missing_tool_call` error and never enters the pipeline.
- The model may call `read_file` and `list_files` before submitting.
- The unit text is sent as-is, so both modes review byte-identical source.

Does not change:

- The finding schema. `submit_findings` is the same contract, and severity is
  still absent from it.
- Validation, repair and the failure semantics: an invalid submission is
  repaired up to `--max-repairs` times and then fails the unit.
- Scoring. Priorities still come from `Policy::score`; the model cannot assign
  one.
- `--runs` and deduplication. Multi-run mode works the same on top.

## Limits

These are enforced in `src/review/agentic.rs`, not requested in the prompt:

| Limit | Value |
|---|---|
| model rounds per unit (`--agentic-max-steps`) | 50 |
| lines per `read_file` | 400 |
| bytes per `read_file` | 32 KiB |
| paths per `list_files` | 200 |
| total bytes read per unit | 2 MiB |
| identical repeated call before the unit fails | 3rd call |
| protocol retries | 1, as in single-shot mode |

Reachability:

- `read_file` accepts only a path that belongs to the unit's own file list.
  A path outside it is refused and reported back to the model, which may
  recover.
- Line ranges are clamped to the file; a range that starts past the end is an
  error, a range that runs past the end is truncated.
- There is no shell, no network, no write and no repository-wide listing. The
  unit is the whole scope of an agentic review.

Termination:

- `submit_findings` with a valid payload ends the unit successfully.
- A provider error is retried once (protocol retry), then fails the unit.
- The round budget, the read budget and the repeat check fail the unit with a
  message that names which limit was hit.

## What is recorded

Each round is written to `units/unit-NNN/status.json` under
`attempts[].agentic_steps`:

- `step`, `tool`, `arguments`, the truncated `result` the model saw,
- `model`, `usage` and the transport metadata of that round,
- `rejected`, set when the call was refused (unknown tool, path outside the
  unit, malformed arguments).

`run.json` records `agentic` and `max_steps` in its environment block, and an
agentic run gets a different `input_fingerprint` domain tag
(`errwise-agentic-input-v1`) than a single-shot run with the same findings. Two
runs that let the model read different source must not look identical.

## Cost

Every round is a billed call. A run that reads three times and then submits is
four calls instead of one, so the mode is off by default and the round budget is
the primary cost control. `--agentic-max-steps 1` is a single round and behaves
like a submission-only request.

## Measuring it

The honest way to judge the mode is the same campaign as the baseline: the same
files, the same model, the same number of runs, `--agentic` on one side and off
on the other. The tooling in [`experiments/`](../experiments/) and the analysis
in [`docs/cross-tool-baseline.md`](cross-tool-baseline.md) apply unchanged.
