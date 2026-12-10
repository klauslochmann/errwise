# The review engine

> **Policy era.** Written while findings carried a `P0`–`P3` priority from the
> built-in policy. The policy, the submission's `facts` and the `score`
> subcommand were later removed: the model reports a rule id, a location,
> evidence and a message, and the project's rule file decides what blocks.
> The mechanism and the measurements below are otherwise unchanged; where they
> name a priority or a policy rule, read it as history.


Errwise is a deterministic harness around a model that reads. This document
describes what a review actually is, why it is built that way, and exactly
where its limits are.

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
from that experiment was: **the loop as a detector, Errwise as the gate** — and
that is what Errwise now is. There is one way to review: the model gets
the task, not the source, and has to fetch what it wants to see. The
deterministic parts — validation, priorities, exit codes — stay exactly where
they were.

Earlier releases offered a single-shot alternative next to this one, and the
campaigns in [agentic-vs-baseline.md](agentic-vs-baseline.md) measure it as the
control arm. The code path is gone; the measurements are not.

**The loop itself is no longer errwise's.** It is
[Thegan](https://github.com/klauslochmann/thegan), compiled in as a library:
`run_turn_stream_observed`, one conversation per review, with Thegan's own round
budget, its own retries and its own compaction. What errwise still owns is what
is errwise's: which tools the model may call, the submission contract, the
validation that decides whether a submission is accepted, and the record of what
happened. Everything below is about that boundary.

## How a review is run

- A review is one turn of Thegan's loop. The tools offered are Thegan's `read`,
  `grep` and `list` — all read-only — plus errwise's `submit_findings`. Everything
  else in Thegan's registry is switched off by the filter, `bash` included, so the
  model can neither write nor run a command.
- The first message is an **inventory**, not the source: the files and, in diff mode, the line range under review of each. No source text.
  The model calls `read` for every line it wants to see, the way a coding agent
  works instead of a reviewer that is handed the code.
- `grep {pattern, path, glob, literal, context, limit}` finds a pattern and
  returns the matching lines with their numbers. It is the locate step: a model
  that has to guess line ranges from the inventory alone browses blind, while one
  that can search goes straight at the code under review. Its `path` defaults to
  the reviewed tree, so a search reaches the callers of a function; see
  [Caller context](#caller-context).
- `list {path, limit}` shows what a directory holds, a directory marked with `/`.
  It is the orient step: before reading a file, the model can see what lies next
  to it instead of guessing from the inventory.
- **`--strict` makes the run's file list the scope.** By default the three tools
  reach anything under the repo root, which is how `grep` finds a caller outside
  the reviewed set. With `--strict` the allowed files are the whole scope: a
  `read` of anything else is refused, `grep` searches only the listed files, and
  `list` shows only them. A review that was handed a file list cannot look past
  it — at the cost of the caller context the loose scope is there to find.
- **A submission with nothing read behind it is refused**, and the refusal is the
  tool's own result: the model reads and calls again in the same turn. The check
  exists because a model can write a plausible quote from memory; without it the
  review would be a reviewer with a lucky memory.
- **The repair round is the tool result.** `submit_findings` validates the
  payload — schema, then the semantic checks against the source, then duplicates
  — and returns the errors, together with the real source lines behind the
  rejected evidence, as its result. There is no second conversation and no
  repair budget: the model fixes the submission in the next round of the same
  turn.
- When a submission validates, the turn ends. The model is told to reply with one
  short line; the loop stops after the round in which the submission was
  accepted, so a model that keeps calling the tool cannot spend the whole budget
  re-submitting what was already recorded.

Does not change:

- The finding schema. `submit_findings` is the same contract, and severity is
  still absent from it.
- Validation and the failure semantics: a submission that never validates fails
  the review, and the failure names the last refusal.
- Scoring. Priorities still come from `Policy::score`; the model cannot assign
  one.
- `--runs` and deduplication. A multi-run review runs this loop per run and
  merges the results as before.

## Limits

The round budget is Thegan's `max_turns`, which errwise sets from `--max-steps`.
The read and search caps are Thegan's tool caps. What is left is errwise's own:

| Limit | Value | Whose |
|---|---|---|
| model rounds (`--max-steps`) | 50 | Thegan (`max_turns`) |
| reads before a submission is accepted | 1 | errwise |
| file size that may be read or searched | 4 MiB | Thegan |
| lines per `read` | ~2000 | Thegan |
| bytes per tool result | 50 KiB | Thegan |
| characters per `grep` line | 500 | Thegan |
| matches per `grep` | 100 | Thegan |
| rounds of a repair (a refused submission) | one per refusal, inside the round budget | errwise |
| client deadline per provider call | Thegan's | Thegan |

Gone with the loop: the stall detector, the prose and truncation nudges, the
separate read budget for caller context, the protocol-retry counter, the
`--max-repairs` flag, and the compaction controls. Gone before it: the unit
split and `--max-unit-chars`/`--max-units` — a review reads every selected file
in one turn. Thegan owns all of that now,
and errwise no longer records a number it does not enforce.

## Caller context

A review names where a defect is *reported*; it is not the only place the model may
look. Error handling cannot be judged from one function: whether a swallowed
error is EH02 or a deliberate fallback, whether a retry is EH09 or RE13, depends
on the caller. So the readable scope is the repository while the reportable scope is the
files the inventory named.

- The inventory's file list is the reportable scope.
- The tools are pointed at the repository root (`ToolRegistry::with_root`), so
  `read` and `grep` reach any file of the reviewed tree, and `grep` prints its
  hits relative to that root — paths the model can cite.
- A finding may not be *located* on a file outside the inventory. Its evidence may
  cite one — that is what "the caller makes this real" looks like — but the
  finding itself has to sit on a line under review, and the validator enforces
  that against the source.
- There is no shell, no network and no write. The only tools are `read`, `grep`
  and the submission.

Termination:

- `submit_findings` with a valid payload ends the review successfully, and the turn
  stops after that round.
- A submission that never validates fails the review; the failure names the last
  refusal.
- A transport failure is Thegan's to retry; if it does not recover, the review
  fails with Thegan's error, which carries the provider's status, its body and
  the cause chain.
- The round budget is Thegan's `max_turns`; a review that exhausts it fails.

## What is recorded

A review writes `run/status.json` with one attempt, and `run/rounds.jsonl` with
the same steps. A step is:

- `step`, `tool`, `arguments` (a one-line label of the call), and the `result`
  the model saw, capped at 2000 bytes,
- `rejected`, set when the call was refused.

The `tool` is `read`, `grep` or the submission tool. The diagnostic pseudo-steps
of the old loop — `text`, `truncated`, `transport`, `compact`, `stall` — are gone
with it; what they recorded is Thegan's, and `THEGAN_DEBUG_DIR` is where to look
for it (see below).

The computed `summary` next to the raw steps counts `rounds`, `reads`,
`searches`, `submissions`, `rejected_rounds`, `tokens` and — when the provider
reported it — `cost` and `models`. The old vocabulary (`lists`, `prose_rounds`,
`truncated_rounds`, `compactions`, `transport_retries`, `stalls`,
`context_rounds`) described a loop errwise no longer owns and is gone.

`run.json` records `agentic` (always `true`, kept so a reader of an old record
can tell the two generations apart), `max_steps`, `agentic_prompt_sha256` and the
sampling policy the run was held to — `temperature`, `provider_slug`,
`reasoning_enabled` and `reasoning_effort`. The effort belongs there for the same
reason as the prompt digest: an OpenAI model that reasons at its default refuses
a function tool call on Chat Completions, so a run at `effort: none` and a run at
`effort: xhigh` are not two samples of the same experiment. The
`input_fingerprint` carries the domain tag `errwise-agentic-input-v3`, so a
finding set produced by this generation of the tool can never be mistaken for one
an older single-shot run produced.

`max_context_read_bytes`, `compact_at_tokens` and `max_repairs` are no longer
recorded: they described limits errwise no longer enforces, and a run record must
not claim a budget nothing checks.

## Watching a run live

`status.json` is written when a review ends, which is no help while it is still
running. Two streams fill that gap.

Every tool call is mirrored to stderr as it happens, by Thegan
(`thegan: → read: payment.py`), and errwise writes the same steps to
`run/rounds.jsonl` as the turn runs.

For the full exchange — the request body, the response, the tool results — point
`THEGAN_DEBUG_DIR` (errwise's `ERRWISE_DEBUG_DIR` is translated to it) at a
directory. Thegan writes one numbered `NNNN-request.json` / `NNNN-response.json`
pair per call, with the URL, the body and the header *names* and never a
credential. That is the only place the raw transport is kept, and it is why the
health report no longer carries it.

## Provider failures

A failed call is Thegan's to describe and Thegan's to retry. What errwise does
with the failure:

- the review fails, with Thegan's message — `"<provider> <status>: <body>"` for a
  refusal, `"request failed: … / caused by: …"` for a transport failure, so a DNS
  problem is not reported as a bad model;
- nothing is retried at errwise's level: a review is not replayed, because a run
  that has already paid for twenty reads must not be thrown away and re-bought
  over a dropped connection — Thegan retries the call, not the review;
- the failure is written to `error.json` with the stage and what the review did
  before it died.

The OpenRouter parameter filter is handled below both of them, in Thegan: a `404`
that says no endpoint advertises every parameter of the request is retried once
with `provider.require_parameters` off, and the refusal is remembered for the
rest of the run.

## Cost

Every round is a billed call. A run that reads three times and then submits is
four calls, so the round budget is the primary cost control. `--max-steps 1` is a
single round: the model has no read behind it, the submission is refused and the
review fails, which is the right outcome for a budget that cannot pay for the read.

## Measuring it

Two things are worth measuring, and they are different questions. The prompt is
one: the loop's behaviour depends on the scope's prompt (`prompts/review-<scope>.md`
for a review, `prompts/exploration-<scope>.md` for an exploration), so a candidate prompt
is compared against the shipped one over the same files, model and number of
runs — that is what `experiments/prompt-ablation` does, and the result so far is
that the prompt, not the loop, moves recall. The other is agreement with an
independent reviewer, which is
[`docs/cross-tool-baseline.md`](cross-tool-baseline.md). The tooling in
[`experiments/`](../../experiments/) applies to both.
