# The review engine

Errwise is a deterministic harness around a model that reads. This document
describes what a review unit actually is, why it is built that way, and exactly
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
that is what Errwise now is. There is one way to review a unit: the model gets
the task, not the source, and has to fetch what it wants to see. The
deterministic parts — validation, priorities, exit codes — stay exactly where
they were.

Earlier releases offered a single-shot alternative next to this one, and the
campaigns in [agentic-vs-baseline.md](agentic-vs-baseline.md) measure it as the
control arm. The code path is gone; the measurements are not.

## How a unit is reviewed

- Each unit is a short conversation instead of one request. A round must call a
  tool: `tool_choice` is `required`. The submission is not forced — it stays one
  tool of four — but the model cannot finish by talking either. Should a
  provider still answer without a tool call, prose is never parsed: the loop
  answers it once with "submit now" and fails only if the model keeps talking.
- The first message is an **inventory**, not the source: the unit number, the
  files and, in diff mode, the line range under review of each. No source text.
  The model calls `read_file` for every line it wants to see, the way a coding
  agent works instead of a reviewer that is handed the code.
- `list_files` lists the unit's own files.
- `search {pattern, path_glob, limit, scope}` finds a literal substring and
  returns the matching lines with their numbers. It is the locate step: a model
  that has to guess line ranges from the inventory alone browses blind, while one
  that can search goes straight at the code under review. Unlike a regex, `|`,
  `.*` and `()` are ordinary characters, so a model looking for several names
  issues one search each. `scope: "repo"` widens it to the whole run, which is
  how the callers of a function are found; see [Caller context](#caller-context).
- A finding may only cite a file the model actually read. A submission before the
  first read, or one citing a file that was named but never opened, is an ordinary
  invalid submission: it goes back through the repair path, so the model can still
  read and resubmit. The check exists because a model can write a plausible quote
  from memory; without it the review would be a reviewer with a lucky memory. A
  file read as caller context satisfies the read requirement for evidence, but not
  for a finding's own location — that has to be a line under review.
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
- `--runs` and deduplication. A multi-run review runs this loop per run and
  merges the results as before.

## Limits

These are enforced in `src/review/round.rs`, not requested in the prompt:

| Limit | Value |
|---|---|
| model rounds per unit (`--max-steps`) | 50 |
| lines per `read_file` | 400 |
| bytes per `read_file` / `search` result | 32 KiB |
| paths per `list_files` | 200 |
| lines per `search` | 200 |
| total bytes read per unit | 2 MiB |
| bytes read outside the unit as caller context, per unit | 1 MiB |
| identical repeated call before the unit fails | 3rd call |
| rounds without a new source line before the submit nudge | 3 |
| rounds without a new source line before the unit fails | 6 |
| reads required before a submission is accepted | 1 |
| conversation size that triggers compaction | ~200k tokens (chars / 4) |
| inspection results kept verbatim across a compaction | 6 most recent |
| soft nudges (prose round, truncation) before failing | 2 |
| protocol retries | 1 |
| transport retries (connection/body, request unchanged) | 3 |
| client deadline per provider call | 600 s |

Repetition is measured in two ways, because one is not enough. The identical
call check catches a model that repeats the exact same tool and arguments. The
stall check catches the model that varies them: only a `read_file` that returns
a line the model has not already seen counts as progress, so a run through
`unwrap`, `let _`, `unwrap_or`, `.ok()`, `?`, … is recognised as the same spot
standing still. Three dry rounds spend the one nudge, six fail the unit. The
line memory is per path and clamped to what the result actually contained, so a
re-read of a known range counts zero even when the arguments differ. Caller
context has a line memory of its own; see [Caller context](#caller-context).

No completion cap is sent: the provider default applies. A reasoning model can
spend an entire cap on reasoning tokens and never reach the tool call, so
errwise sends neither `max_tokens` nor `max_completion_tokens` and lets the
provider decide. A round cut off by that default is still a typed `Truncated`
error, so the loop degrades instead of dying.

## Caller context

A unit is where a defect is *reported*; it is not the only place the model may
look. Error handling cannot be judged from one function: whether a swallowed
error is EH02 or a deliberate fallback, whether a retry is EH09 or RE13, depends
on the caller. So the readable scope is the run while the reportable scope stays
the unit.

- `Unit.files` is the unit's own file list — the reportable scope. It is what
  the inventory names and what `list_files` sees.
- `Unit.context` is every readable path of the run, after `--include`/`--exclude`.
  In repo mode that is the selected set. In diff mode it is the selected set plus
  the rest of the tracked files the filters and the size guard kept — because
  the caller of a changed function is, by definition, a file the diff does not
  name. It is a reach set, not a work set: nothing in it is inventoried, scored
  or reportable, and the file and size guards still apply to what a unit may
  open.
- `read_file` accepts a unit path and a context path. A context read is answered
  with a `--- (context) <path> lines a-b ---` header and a trailing note that
  says the lines are outside the reviewed unit. Anything else is refused with a
  message that names the unit's files and points at `search` with
  `scope: "repo"`.
- `search` takes an optional `scope`: `"unit"` (the default) or `"repo"`.
  `"repo"` searches the selected set, which is how a model finds callers.
  `list_files` stays unit-local.
- Context bytes are charged to their own 1 MiB ceiling. They do not count
  against the unit's 2 MiB. A caller read that returns new lines is progress in
  its own line memory — re-opening the same range still stands still — but only
  a repository-scoped search is a pure locate step: it points at a range without
  reading it, so it never resets the stall counter and searching forever fails
  the unit as "no progress".
- A finding may not be located on a context path. Its evidence may cite one —
  that is what "the caller makes this real" looks like — but the finding itself
  has to sit on a line under review.

Reachability:

- `read_file` accepts a path that belongs to the unit's own file list or, as
  caller context, to the run's selected set. `search` reaches the same two sets
  through its `scope` (`"unit"` or `"repo"`) and `path_glob`. A path outside
  both is refused and reported back to the model, which may recover.
- `search` is a literal substring match, not a regex: a regex invites a model to
  search for the defect it expects rather than the construct in the code. A
  pattern that carries regex syntax and matches nothing is answered with that
  fact, so the model corrects itself instead of treating the miss as a wrong
  symbol name.
- Line ranges are clamped to the file; a range that starts past the end is an
  error, a range that runs past the end is truncated.
- There is no shell, no network, no write and no repository-wide listing beyond
  the selected set.

Termination:

- `submit_findings` with a valid payload ends the unit successfully.
- A prose round is nudged once, then fails; a truncated round is nudged once,
  then fails.
- A provider error is retried once (protocol retry), then fails the unit.
- One OpenRouter routing refusal is handled below the review loop: a `404` that
  says no endpoint advertises every parameter of the request is retried once
  with `provider.require_parameters` off, because that filter can empty the pool
  for a parameter the model never sees. A `404` for any other reason is not
  retried.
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

`tool` also carries diagnostic pseudo-steps that are not model calls: `text` (a
prose round), `truncated` (a round cut off by the output budget), `transport` (a
round replayed after the connection failed), `compact` (a conversation
compaction) and `stall` (a round that returned no source line the model had not
seen — first the nudge, then the abort). They make the failure modes visible in
the run record instead of hiding them behind a generic provider error.

## Watching a run live

`status.json` is written when a unit ends, which is no help while it is still
running: a unit that reads for sixteen minutes and then loses its transport
looks like nothing happened until it fails. Two streams fill that gap.

Every round is mirrored to stderr as one line, as it happens:

```
errwise: round 7/50 search "commit(" in src/**/*.rs 4726B finish=tool_calls
  tokens=812340 (+40210 cum) cost=$0.1043 ctx=188912 read=195471B/2097152B 8412ms
  model=deepseek-v4.1-flash
```

`tool` and the argument summary say what was asked, `finish` is the provider's
finish reason, the token and cost figures are cumulative for the unit, `ctx` is
the estimated conversation size that drives compaction, `read` is the read budget
consumed so far, and the trailing `ms` is what the round took. A rejected round
adds `rejected=<reason>`.

The same round is appended to `units/unit-NNN/rounds.jsonl` as one JSON object,
for the analysis afterwards: the full arguments, `result_bytes`,
`finish_reason`, `serving_provider`, `prompt_tokens`, `completion_tokens`,
`reasoning_tokens`, `total_tokens`, `cost`, the cumulative `tokens_cumulative`
and `cost_cumulative`, `context_tokens`, `read_bytes`, `read_paths`, `reads`,
`duration_ms`, `purpose` and `transport_retries`. The human line is for watching,
this one is for measuring; nothing is truncated in either.

## Provider failures

A round can fail in ways that are not the model's fault. The loop distinguishes
them:

- a **transport** failure (connection dropped, body never arrived or did not
  decode) is retried up to `MAX_TRANSPORT_RETRIES` times without changing the
  request, because the request was not wrong. A unit that has already paid for
  twenty reads must not be thrown away over one dropped connection. The retries
  count against the round budget and appear in the summary as
  `transport_retries`,
- a **timeout** is a distinct typed failure and is *not* retried: a reasoning
  model can legitimately think for minutes, and replaying the identical request
  would burn the same deadline again. The client deadline is 600 s,
- a **truncated** round (the output budget ran out) compacts the conversation
  and asks the model to be concise,
- a **protocol** miss (missing tool call, invalid arguments) nudges the model
  once,
- everything else fails the unit, and the failure is reported with its kind and
  HTTP status next to the summary of what the unit did before it died.

Read rounds do not get an attempt of their own: they are carried by the next
submission (or provider error) as the steps that preceded it. When a unit dies
before any submission — round budget, read budget, repeat check — an attempt with
`outcome: "agentic_abort"` carries those rounds instead, so a failed unit always
has a record of what it did. Attempts never repeat a step that an earlier
attempt already carries.

`run.json` records `agentic` (always `true`, and kept so a reader of an old
record can tell the two generations apart), `max_steps`, `compact_at_tokens` and
`agentic_prompt_sha256` in its environment block. It also records the sampling
policy the run was held to — `temperature`, `provider_slug`, `reasoning_enabled`
and `reasoning_effort` (from `ERRWISE_REASONING_EFFORT` on the OpenAI provider or
`ERRWISE_REASONING_EFFORT_OPENROUTER` on OpenRouter, written in each provider's
own spelling and `none` when `--no-reasoning` was given on OpenAI). The effort belongs there for the same
reason as the prompt digest: an OpenAI model that reasons at its default refuses
a function tool call on Chat Completions, so a run at `effort: none` and a run at
`effort: xhigh` are not two samples of the same experiment, and a comparison that
cannot see the difference would report it as instability in the model. The digest names the system
prompt this run actually sent, because the prompt is part of the experiment. The
`input_fingerprint` carries the domain tag `errwise-agentic-input-v3`, so a
finding set produced by this generation of the tool can never be mistaken for one
an older single-shot run produced.

Each unit's `status.json` carries a computed `summary` next to the raw steps:
`rounds`, `reads`, `searches`, `lists`, `prose_rounds`, `truncated_rounds`,
`compactions`, `transport_retries`, `stalls`, `rejected_rounds`, `tokens` and —
when the provider reported it — `cost` and `models`. It is what a run should be judged by,
so a stability experiment does not have to post-process the step list. The
summary folds the steps by step number first: an attempt carries every step up to
the point it was written, so the same round appears in several attempts, and the
token and cost figures live on the rounds rather than on the attempt. Summing the
attempts directly would count early rounds again and report a paid-for run as
zero tokens.

## Cost

Every round is a billed call. A run that reads three times and then submits is
four calls, so the round budget is the primary cost control. `--max-steps 1` is a
single round: the model has no read behind it, the submission is refused and the
unit fails, which is the right outcome for a budget that cannot pay for the read.

## Measuring it

Two things are worth measuring, and they are different questions. The prompt is
one: the loop's behaviour depends on `prompts/review.md`, so a candidate prompt
is compared against the shipped one over the same files, model and number of
runs — that is what `experiments/prompt-ablation` does, and the result so far is
that the prompt, not the loop, moves recall. The other is agreement with an
independent reviewer, which is
[`docs/cross-tool-baseline.md`](cross-tool-baseline.md). The tooling in
[`experiments/`](../experiments/) applies to both.
