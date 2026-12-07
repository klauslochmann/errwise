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

`--agentic` is that conclusion as a mode: the model gets the task, not the
source, and has to fetch what it wants to see — and the deterministic parts —
validation, priorities, exit codes — stay exactly where they were.

## What changes, and what does not

Changes:

- Each unit is a short conversation instead of one request. A round may call a
  tool or, when the model is done, answer in prose. Prose is never parsed — the
  only accepted answer is `submit_findings` — but a prose round is not a dead
  end either: the loop answers it once with "submit now" and fails only if the
  model keeps talking. `tool_choice` is `auto`, not `required`.
- The first message is an **inventory**, not the source: the unit number, the
  files and, in diff mode, the line range under review of each. No source text.
  The model calls `read_file` for every line it wants to see, the way a coding
  agent works instead of a reviewer that is handed the code.
- `list_files` lists the unit's own files.
- `search {pattern, path_glob, limit}` finds a literal substring across the unit
  and returns the matching lines with their numbers. It is the locate step: a
  model that has to guess line ranges from the inventory alone browses blind,
  while one that can search goes straight at the code under review.
- A finding may only cite a file the model actually read in this unit. A
  submission before the first read, or one citing a file that was named but never
  opened, is an ordinary invalid submission: it goes back through the repair
  path, so the model can still read and resubmit. The check exists because a
  model can write a plausible quote from memory; without it the mode would be
  single-shot with a lucky memory.
- A round cut off by the output budget is a typed `Truncated` error, not a
  missing tool call. The loop reacts differently: it compacts the conversation
  and tells the model to be concise, because replaying the identical request
  after the model spent its whole budget on reasoning just truncates again.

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
| bytes per `read_file` / `search` result | 32 KiB |
| paths per `list_files` | 200 |
| lines per `search` | 200 |
| total bytes read per unit | 2 MiB |
| identical repeated call before the unit fails | 3rd call |
| reads required before a submission is accepted | 1 |
| conversation size that triggers compaction | ~200k tokens (chars / 4) |
| inspection results kept verbatim across a compaction | 6 most recent |
| soft nudges (prose round, truncation) before failing | 2 |
| protocol retries | 1, as in single-shot mode |

Output budget for a round is separate from the finding budget: a reasoning model
can spend the whole completion cap on reasoning tokens and never reach the tool
call, so exploration rounds use `DEFAULT_EXPLORE_OUTPUT_TOKENS` (32 768) rather
than `--max-output-tokens`, which bounds a submission.

Reachability:

- `read_file` and `search` accept only a path that belongs to the unit's own
  file list. A path outside it is refused and reported back to the model, which
  may recover.
- `search` is a literal substring match, not a regex: a regex invites a model to
  search for the defect it expects rather than the construct in the code.
- Line ranges are clamped to the file; a range that starts past the end is an
  error, a range that runs past the end is truncated.
- There is no shell, no network, no write and no repository-wide listing. The
  unit is the whole scope of an agentic review.

Termination:

- `submit_findings` with a valid payload ends the unit successfully.
- A prose round is nudged once, then fails; a truncated round is nudged once,
  then fails.
- A provider error is retried once (protocol retry), then fails the unit.
- The round budget, the read budget and the repeat check fail the unit with a
  message that names which limit was hit.
- Past the context budget the oldest inspection results are replaced by a stub
  that still names the tool and its arguments. The model keeps the record of
  what it looked at; only the bytes are dropped, and a finding may still cite a
  file it read because `read_paths` remembers every file, not only the ones in
  the window.

## What is recorded

Each round is written to `units/unit-NNN/status.json` under
`attempts[].agentic_steps`:

- `step`, `tool`, `arguments`, the truncated `result` the model saw,
- `model`, `usage` and the transport metadata of that round,
- `rejected`, set when the call was refused (unknown tool, path outside the
  unit, malformed arguments, a submission that cites a file the model never
  read, a prose round).

`tool` also carries three diagnostic pseudo-steps that are not model calls:
`text` (a prose round), `truncated` (a round cut off by the output budget) and
`compact` (a conversation compaction). They make the failure modes visible in the
run record instead of hiding them behind a generic provider error.

Read rounds do not get an attempt of their own: they are carried by the next
submission (or provider error) as the steps that preceded it. When a unit dies
before any submission — round budget, read budget, repeat check — an attempt with
`outcome: "agentic_abort"` carries those rounds instead, so a failed unit always
has a record of what it did. Attempts never repeat a step that an earlier
attempt already carries.

`run.json` records `agentic`, `max_steps`, `explore_output_tokens`,
`compact_at_tokens` and `agentic_prompt_sha256` in its environment block. The
agentic loop sends its own system prompt, so `system_prompt_sha256` alone would
describe a prompt this run never sent. An agentic run also gets a different
`input_fingerprint` domain tag (`errwise-agentic-input-v3`) than a single-shot
run with the same findings. Two runs that differ in how the model reaches the
source must not look identical.

Each unit's `status.json` carries a computed `summary` next to the raw steps:
`rounds`, `reads`, `searches`, `lists`, `prose_rounds`, `truncated_rounds`,
`compactions`, `rejected_rounds`, `tokens` and — when the provider reported it —
`cost` and `models`. It is what a run should be judged by, so a stability
experiment does not have to post-process the step list.

## Cost

Every round is a billed call. A run that reads three times and then submits is
four calls instead of one, so the mode is off by default and the round budget is
the primary cost control. `--agentic-max-steps 1` is a single round: the model
has no read behind it, the submission is refused and the unit fails, which is the
right outcome for a budget that cannot pay for the read.

## Measuring it

The honest way to judge the mode is the same campaign as the baseline: the same
files, the same model, the same number of runs, `--agentic` on one side and off
on the other. The tooling in [`experiments/`](../experiments/) and the analysis
in [`docs/cross-tool-baseline.md`](cross-tool-baseline.md) apply unchanged.
