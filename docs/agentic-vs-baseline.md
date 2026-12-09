# Agentic mode vs. the baseline — design and results

> **Policy era.** Written while findings carried a `P0`–`P3` priority from the
> built-in policy. The policy, the submission's `facts` and the `score`
> subcommand were later removed: the model reports a rule id, a location,
> evidence and a message, and the project's rule file decides what blocks.
> The mechanism and the measurements below are otherwise unchanged; where they
> name a priority or a policy rule, read it as history.


> **Historical.** This document compares two modes that existed side by side.
> The single-shot mode is gone: the agentic loop is now the only way Errwise
> reviews a unit, so the control arm below can only be reproduced from the
> revision that still had it. The numbers stand as measurements; the *mode*
> they were measuring against does not.

The first half of this document is the **pre-registration**: hypothesis,
metrics and decision rule, written before the agentic runs existed, so they
could not be chosen after the numbers were in. The *Results* section at the end
is what came out. It is kept in one file on purpose — the predictions and the
outcome are read together or not at all.

Two earlier experiments bracket this one:

* `docs/stability-experiments.md` — how much one reviewer moves between runs
  (Errwise single-shot, 5 runs, one codebase).
* `docs/cross-tool-baseline.md` — how far an *independent* reviewer sits from
  Errwise (the `pi` harness, 5 runs, same units). Its conclusion is the reason
  this experiment exists: the loop finds materially more, but it does not
  produce trustworthy priorities, and it failed 1 of 30 units outright.

What is missing is the middle cell: **Errwise's own agentic mode, measured the
same way as the two things it sits between.** Not a claim that it wins.

## Question

Does letting Errwise read its own unit before submitting change what it finds,
and does it keep the two properties the single-shot path guarantees — validated
findings and deterministic priorities?

## Pre-registered hypotheses

**H1 (detection).** Agentic mode shifts the anchor set relative to single-shot.
Direction is *not* predicted; the cross-tool baseline says an agentic loop finds
more, but that loop had a different prompt and no validation, so it is not
evidence about this mode.

**H2 (reliability — the one that matters).** Agentic mode keeps a 0 % empty-unit
rate and a 100 % validation rate, against `pi`'s 3.3 % empty units and ~85–90 %
factual accuracy. This is the property the mode is *for*.

**H3 (priorities).** Priority agreement across agentic runs is at least as high
as across single-shot runs, because both score through the same deterministic
policy. Predicted direction: equal or better, since fewer spurious anchors means
fewer unstable categories.

**H4 (cost).** Agentic costs more per run than single-shot, by roughly the ratio
of tokens consumed. No threshold; reported as a number.

## Decision rule, fixed in advance

* A difference in mean pairwise Jaccard **below 0.10** is **not decided** at
  N = 5. Bootstrap confidence intervals are reported alongside; if they overlap,
  the honest sentence is "no measurable difference".
* H2 is **falsified** by a single empty unit or a single unvalidated finding in
  the agentic arm. It is a reliability claim and is not subject to a tolerance.
* Any metric not listed in *Metrics* below is exploratory and is labelled as
  such in the results, never as confirmation.

## Setup

| | |
|---|---|
| Revision | `0d9c52af0561a89e85b0d6482fb7ca4d9a4e5c59`, pinned worktree |
| Corpus | the whole repository as the earlier experiments saw it — 61 files, 834 259 bytes |
| Unit split | `--max-unit-chars 200000` → the same 6 units in all three arms |
| Model | `deepseek/deepseek-v4.1-flash`, served by `cohere`, `temperature 0.0` |
| Completion cap | none in arms B and C; arm A carries `max_output_tokens 65536` (see below) |
| Runs per arm | 5 |

Arm A was run on 2026-12-06, before the completion cap was removed
(`4647b78`, 2026-12-07). Its `run.json` records `max_output_tokens: 65536`;
arms B and C record none. This is a second difference between A and B beyond
the mode itself, and it is reported rather than papered over. It is almost
certainly inert here: arm A's largest single completion is 25 095 tokens
(24 289 of them reasoning), well under the 65 536 the cap allowed, and no
arm A unit reports truncation. The unit split, `repo_tree`, policy hash and
system-prompt hash are identical across all three arms, and the six units hold
the same files in all three — verified, not assumed.

The corpus and split are deliberately the ones `pi` and the single-shot baseline
already used, so those two arms are **reused unchanged** rather than re-run. The
`pi` arm alone would cost ~$0.90 to reproduce; reusing it is the whole reason the
corpus is not narrowed to `src/`.

| arm | rater | directory |
|---|---|---|
| A | Errwise single-shot, 5 runs | `runs/run-1..5` |
| B | Errwise agentic, 5 runs | `agentic-baseline-20261207/agentic-run-1..5` |
| C | `pi` 1.5.2 agentic loop, 5 runs | `baseline-pi-20261207/pi-run-1..5` |

15 raters, 30 units per Errwise arm.

## Known confound, stated up front

Arms A and B differ in more than "reads its own source": the agentic mode uses a
different system prompt (`prompts/explore.md`), a tool contract
(`tool_choice: required`) and a round budget. The comparison therefore measures
the **mode as shipped**, not the isolated effect of reading files. Every claim
drawn from it is a claim about output quality, not about loop mechanics.

Arm C differs from both in prompt, harness, validation and priority definitions,
which is exactly what `cross-tool-baseline.md` already documents.

## Metrics

Computed identically for all three arms, by `experiments/analyze_stability.py`
and `experiments/baseline_agreement.py`:

* findings per run (min, max, spread) and union size
* anchors: stable vs. intermittent, per arm
* mean pairwise Jaccard **within** each arm, with bootstrap CI
* mean pairwise Jaccard **between** arms, with bootstrap CI
* Krippendorff's α on priority, **plus the label distribution** — a high α
  produced by a constant label is reported as such, not as agreement
* anchor overlap in both directions (recall of A against B's union and vice
  versa), and the file-level gap
* cost per run and cost per anchor; tokens per run; wall clock per run

Agentic arm only, from `units/*/status.json` and `rounds.jsonl`:

* stalls, transport retries, truncated rounds, rejected rounds, compactions
* rounds per unit and `distinct_lines_read`
* empty units (a unit with no submission) — the H2 falsifier

## Adjudication

Agreement between two reviewers is not quality. To turn anchors into a quality
number, a **stratified sample of ~50 anchors** is drawn from:

1. shared by all three arms,
2. single-shot only,
3. agentic only,
4. `pi` only.

Each is read back at the frozen revision and judged **real defect / not a defect
/ trivial**, and separately **actionable / not actionable**. The result is a
precision estimate per arm, with the sample size and the strata reported. The
sampling rule and strata are fixed here; the labels are added later and the
judgement is recorded per anchor so it can be challenged.

`cross-tool-baseline.md` states plainly that this pass was never done for its
own ~41 `pi`-only anchors. It is done here, and it is what makes the difference
between "the loop finds more" and "the loop finds more *that is real*".

## What the result can and cannot support

**Can:** that Errwise's agentic mode does or does not change detection at N = 5;
that it keeps or loses the validation and priority guarantees; what it costs.

**Cannot:** that the mode beats an independent loop at recall. If arm B does not
close the gap to arm C, the honest pitch is the one `cross-tool-baseline.md`
already reached — *the loop detects, Errwise validates and gates* — and the
agentic mode is that division of labour inside one tool, not a victory over it.

**Cannot:** any claim about the loop in isolation, per the confound above.

## Reproducing

```sh
# arm B (arm A and C already exist as raw directories)
experiments/run_experiment.sh            # arm A, single-shot, whole repo
experiments/run_baseline_pi.sh           # arm C, pi
experiments/run_agentic_baseline.sh      # arm B, agentic + single-shot on the
                                         # same corpus (default whole repo; set
                                         # INCLUDE=src/**/*.rs for the narrowed
                                         # variant that tests the mechanism)

# analysis
python3 experiments/analyze_stability.py  <run dirs...>
python3 experiments/baseline_agreement.py --errwise <dirs...> --pi <dirs...>
python3 experiments/sample_adjudication.py ...   # draws the stratified sample

# prompt ablation: control = the archived agentic campaign, reused after a
# hash check; only the recall arm is newly built and run
experiments/ablation_prepare.sh                  # verify control, build recall arm
experiments/ablation_jobs.sh                     # print the five spawn commands
python3 experiments/analyze_prompt_ablation.py \
  --arm control='…/agentic-baseline-20261207/agentic-run-*' \
  --arm recall='…/prompt-ablation-20261207/recall-run-*' \
  --baseline-pi='…/baseline-pi-20261207' --json report.json
```

## Results

All 15 runs completed: 5 per arm, 30/30 Errwise units `ok`, exit code 1 in
every run (blocking findings — expected, not an error). Numbers below come from
`experiments/analyze_stability.py` and `experiments/baseline_agreement.py`
(bootstrap percentile CIs, 5 000 resamples, seed 7) over one shared canonical
anchor space of 150 anchors.

### Detection and stability

| metric | A single-shot | B agentic | C `pi` |
|---|---|---|---|
| findings per run | 21–27 (mean 23.6) | 13–18 (mean 15.8) | 68–92 (mean 77.8) |
| anchors per run | 20–27 | 13–18 | 62–86 |
| union anchors | 50 | 35 | 144 |
| files touched | 15 | 19 | 30 |
| in all 5 runs | 8 (16 %) | 5 (14 %) | 21 (15 %) |
| in exactly 1 run | 20 (40 %) | 14 (40 %) | 55 (38 %) |
| within-arm Jaccard | 0.383 [0.346, 0.423] | 0.371 [0.324, 0.436] | 0.424 [0.396, 0.450] |
| Krippendorff α (priority) | 0.468 [0.199, 0.681] | 0.698 [0.243, 1.000] | 0.575 [0.454, 0.680] |
| anchors behind α | 30 | 21 | 89 |
| cost per run | $0.0681 | $0.2212 | $0.1794 |
| tokens per run | 380 271 | 2 953 022 | 2 202 998 |
| wall clock per run | ~290 s | ~1 090 s | ~830 s |

Between-arm Jaccard and recall (share of the other arm's union that this arm
also reports):

| pair | Jaccard | shared anchors | recall → |
|---|---|---|---|
| A × B | 0.218 [0.197, 0.239] | 21 | B→A 0.420, A→B 0.600 |
| A × C | 0.199 [0.185, 0.212] | 46 | A→C 0.319, C→A 0.920 |
| B × C | 0.131 [0.118, 0.146] | 31 | B→C 0.215, C→B 0.886 |

Anchor strata: 19 anchors in all three arms, 2 single-shot only, 2 agentic only,
86 `pi` only. The canonical union is 150, not 50 + 35 + 144 = 229, because
cross-arm drift merges some keys and the union is taken in one shared space.

### Hypothesis by hypothesis

**H1 (detection) — the anchor set shifts, and it shrinks.** B shares 21 of its
35 anchors with A (60 % of B, 42 % of A) and 31 with C (89 % of B). So yes, the
mode changes what is found, and the direction — which H1 deliberately did not
predict — is *fewer* anchors, not more: 35 against single-shot's 50. Only 2 of
B's 35 anchors are exclusive to it across all three arms. Errwise's own agentic
mode does **not** reproduce the "the loop finds more" effect that
`cross-tool-baseline.md` measured for `pi`; it moves the other way, and its
output is far more contained in `pi`'s than single-shot's is. Note that the
Jaccard table and the containment disagree on purpose: B×C is the lowest
Jaccard (0.131) only because C's union is four times B's — 89 % of B is inside
C, but 79 % of C is not in B.

What it does buy in coverage is file spread: 19 files against 15. Five files are
found by the agentic arm and not by single-shot — `src/agent/mod.rs`,
`src/tools/edit.rs`, `src/tools/grep.rs`, `src/tools/read.rs`,
`src/tools/write.rs` — and one only by single-shot, `src/tools/mcp.rs`. (All
five are also found by `pi`; no file is exclusive to the agentic arm across all
three.) Those are the tool modules the unit inventory groups late; reading them
is what the mode adds.

**H2 (reliability) — holds, not falsified.** 30/30 units `ok`, 0 empty units, 0
validation errors, 0 unvalidated findings, and the 6 units hold the same files
in all five runs. This is the property the mode is for and it survived intact
against `pi`'s 3.3 % empty units.

It did not survive for free, and the run summary does not say so. Two of the
five runs (2 and 5) needed a **second attempt** at unit-001: the first attempt
ended in `outcome: provider_error` after a completion of 131 072 tokens that was
entirely reasoning, with `finish_reason: length` and no tool call. The retry
succeeded. Those 47 discarded rounds (27 + 20) are real cost, and `run.json`
reports `repair_attempts: 0`, `protocol_retries: 0`, `warnings: []` — a reader
of the run summary alone cannot learn that 2 of 5 runs retried a unit. The
retry is only visible in `units/unit-001/status.json`'s attempt list.

Agentic diagnostics over the 5 runs: 540 rounds (493 in the surviving round
logs), 492 `read_file` calls, 6 rejected rounds (malformed or out-of-unit
calls), 4 stalls in 4 of the 5 runs (always unit-005, always resolved by the
nudge — none reached the fail threshold), 0 compactions, 0 transport retries, 0
timeouts.

Truncation is the mode's residual failure mode and it is more common than the
surviving-round count suggests: **4 length events** in 5 runs. Two were fatal
(attempts 1 of runs 2 and 5, above); two happened inside a surviving attempt
(runs 2 and 5 again, rounds 28 and 21 — 131 072 tokens, all reasoning, no tool
call), where the loop recorded the round and continued to a successful submit.
A reasoning model with no completion cap can spend an entire round thinking and
return nothing; the reworked loop now survives that instead of dying, but it
still costs the round and its tokens, and on the two fatal occasions it costs a
whole re-attempt.

One diagnostics gap found while counting: `units/<unit>/rounds.jsonl` holds 493
rounds against `status.json`'s 540 steps. The two runs whose unit-001 was
retried (2 and 5, 27 and 20 extra rounds) show it — the round log is rewritten
per attempt, so the *discarded* attempt's rounds are gone from the file you
would naturally open to see why the attempt was discarded. `status.json` keeps
them. Worth fixing; not fixed here, because changing the round-log writer is
code, not documentation, and it would invalidate this campaign's provenance
hashes if done in the same revision.

**H3 (priorities) — direction as predicted, but not decided.** B's α is 0.698
against A's 0.468, a move of +0.230 in the predicted direction. But B's CI spans
[0.243, 1.000] over only 21 anchors, and it overlaps A's entirely, so the
pre-registered rule ("not decided" when the interval says so) applies: this is a
direction, not a result. The label distribution is the reason for caution, and
the caveat in *Metrics* applies to B most of all: B's ratings are 58× P2, 6× P1,
1× P0 — 89 % one label. A is 86 % P2. A high α over a near-constant label is
partly arithmetic, and B's near-constant label is itself the mode's uniformity,
not agreement between raters about hard cases.

**H4 (cost) — reported, no threshold.** B costs 3.2× A per run ($0.221 vs
$0.068) and consumes 7.8× the tokens (2.95 M vs 0.38 M); the gap between the two
ratios is prompt caching, which the agentic mode exploits far better because it
re-sends the same context many times. Wall clock is 3.8× A. Against `pi` the
mode is 23 % more expensive and 1.3× slower for a third of the anchors.

### The mechanism, measured

The recall loss is corpus-driven and visible in the round log. Unit-001 holds 32
files / 2 781 lines and is the only unit where the agent reads selectively: it
read 16 files and 79 % of the unit's lines (86 % of its bytes), then submitted.
The 16 files it skipped are all non-code — `.github/` templates, `LICENSE-*`,
`SECURITY.md`, `CONTRIBUTING.md`, `CODE_OF_CONDUCT.md`, `.gitignore`,
`site/*.xml`. Units 2–6 are pure source and it read **100 %** of their lines in
every one of the five runs. The agent is not failing to read; it is correctly
declining to read prose — in a corpus of 61 files where 34 are not code (22 % of
the bytes, but 16 of the 32 files in that one unit). That is why the
union shrinks: single-shot reads the whole unit including prose, and finds
something in the prose.

This is the confound the design flagged, arriving as a finding: what this
experiment measured is *an agentic mode on a corpus that is 2/3 non-code*. On a
`src/**/*.rs`-only corpus the mechanism would have nothing to skip. That
variant is the next measurement (not run yet), and it is the one that would say
whether the mode's own prompt is at fault or the corpus is.

### Why the cross-tool baseline reports four times as many anchors

`pi` reports 144 distinct anchors to the agentic mode's 35 and single-shot's 50.
The raw note counts are 389, 79 and 118. Inner-run de-duplication collapses
nothing in any arm (0 % in all three), so the gap is not a merge artefact. It is
three separate mechanisms, and only one of them is about coverage.

**1. One anchor per site, not per class.** The five `parse_*` functions in
`src/tools/web.rs` — `parse_tavily` (301), `parse_google` (346), `parse_searx`
(399), `parse_ddg` (428), `parse_wikipedia` (485) — are character-identical:

```rust
let Ok(v) = serde_json::from_str::<Value>(text) else {
    return Vec::new();
};
```

`pi` reported five anchors here, all five stable in 5/5 runs, all five P1.
Errwise reported none. This is not a read failure: the agent read `web.rs` in
full (unit-006, rounds 8–11 = lines 1–1068) and, in step 12, submitted exactly
one `web.rs` finding — `ddg_instant`/`wikipedia` not checking `resp.status()`
(422), which `pi` also reported. The agent saw the five identical bodies and
declined them. One body, five sites, five `pi` anchors and zero Errwise anchors:
roughly 6 % of the 86 `pi`-only anchors are this one shape.

**2. Errwise's prompt is built for precision, `pi`'s for recall.** The system
prompt is explicit: "Be conservative. A false finding is worse than a missed
finding", "Never assume the worst case", "failure_effect describes what the code
does, not what could theoretically happen", "If no finding is supported, return
`{"findings": []}`". The `pi` prompt asks for "every error-handling defect you
find" and defines P1 as "a failure that is silently swallowed, or that cannot be
seen in production" — a definition most of the `pi`-only anchors satisfy by
construction. The stability split shows the cost of the two priors: of `pi`'s
144 anchors only 21 appear in all five runs and 55 in exactly one; Errwise's 35
contain 5 all-five-run anchors, single-shot's 50 contain 8. A generator tuned
for recall produces a long tail; a generator tuned for precision produces a
short head.

**3. Granularity is not the explanation.** Line-offset drift between two tools
on the same defect would show up as `pi`-only anchors sitting near Errwise
anchors. They mostly do not:

- within 10 lines of an Errwise anchor in the same file: 5 of 86
- within 30 lines: 26, with mean `pi` stability 2.27/5
- within 50 lines: 35
- further than 30 lines: 60, of which 17 are in files Errwise never reported
  anything about at all — `src/cli.rs`, `src/main.rs`, `src/commands.rs`,
  `src/status.rs`, `src/tools/send_file.rs`, `src/agent/compact.rs`,
  `install.sh`, `site/make_demo.py`, `contrib/thegan-backup.timer`, and one
  skill reference file.

The near ones are less stable than the far ones (mean `pi` stability 2.27/5
within 30 lines against 1.72/5 beyond), which is the reverse of what a
line-drift artefact would produce: drift would make nearby anchors the *more*
reliable match. The difference is overwhelmingly genuine non-coverage.

### How much of the extra is real

Read back one by one at the frozen revision, without labels. Classified by the
kind of defect named: 43 of the 86 are "swallowed/discarded error or `let _`",
5 unchecked HTTP status, 6 truncation or lossy decoding, 5 panic/unwrap, 27
other. By `pi`'s own priority: 27 P1, 44 P2, 15 P3.

Stability is the only filter available before adjudication, and it is a sharp
one. 20 of the 86 appear in 3/5 `pi` runs or more. The stable tier is where the
substance sits, and at the revision each of these is a real defect under
Errwise's own taxonomy (EH01/EH02/EH03), not a style note — for example:

- `src/memory/store.rs:157` — `.unwrap_or(0)` on `duration_since(UNIX_EPOCH)`,
  so a pre-epoch clock writes 1970 timestamps (4/5)
- `src/telegram.rs:1858` — `write_shutdown_marker` ignores both `create_dir_all`
  and `write`, so a deploy reads as a clean shutdown and the next boot reports a
  crash (4/5)
- `src/tools/read.rs:13` — `from_utf8_lossy` returns corrupted content for a
  non-UTF-8 file with no encoding error (4/5)
- `src/cost.rs:151`, `src/tools/send_file.rs:64` (caption silently truncated at
  1024), `src/tools/bash.rs:148`, `src/tools/mcp.rs:1204`,
  `src/tools/spawn.rs:858` (3/5 each)

Under the policy these land P1/P2 (eh-r03 when `observability` is `neither`,
otherwise eh-r99). The remaining 66, of which 46 are single-run, were not
assessed defect by defect; they are a mix, and nothing here characterises them.

The cost side points the other way from quality: `pi` produced 144 anchors for
$0.897 across five runs and the agentic mode 35 for $1.106 — about $0.006 per
anchor against $0.032, a factor of 5.

**What this is not.** This is a non-blinded read-back by the author of the
document, so it explains the count; it does not resolve the adjudication. No
anchor in this section carries a `verdict` or `actionable` label, and the
priority numbers are not on one scale: `pi` assigns its own prompt definition,
Errwise assigns the policy's — the divergence α already marks. "The loop finds
fewer" and "the loop finds fewer *that are real*" are still two sentences.

### What this does and does not support

**Does:** the agentic mode keeps the reliability guarantee (H2) and moves
priority agreement in the right direction (H3, undecided). It covers more files.
It costs 3.2×.

**Does not:** any claim that agentic mode finds more. On this corpus it finds
about two-thirds as many anchors as single-shot, and only 2 of its 35 anchors
are its own. The honest pitch is the one this document already pre-committed to
— *the loop detects, Errwise validates and gates* — and nothing in these
numbers upgrades it to "the loop wins". If anything they sharpen it: the value
on show is the 0 % empty-unit and 0 % unvalidated rate on 30/30 units, not
recall.

**Still missing:** a human adjudication. 48 anchors are drawn (all 19 shared, all
2 single-shot only, all 2 agentic only, and a seeded random 25 of the 86 `pi`
only), each carrying every claim the three arms attached to it. They have now
been labelled, but by a **model pass, not a human one** — the labels and their
limits are in "First adjudication pass" below, and every number above stays an
agreement or stability measure until a person reads the same 48 anchors.

The `pi`-only stratum is where the cross-tool baseline's recall argument lives,
and it is the one stratum that is subsampled: 25 of 86, because the stratum is
five times the size of the others and the sample is capped for the human pass.
That is a deliberate, reported choice, not an oversight — precision for `pi` is
estimated on a third of its exclusive anchors, with the sampling rule and seed
recorded in the sample file.

### The controlled follow-up: prompt, not loop

The account above leaves one question open that the campaign cannot answer:
how much of the gap is the harness, and how much is the instruction contract?
`explore.md` says "be conservative", "your next call is submit_findings" and "do
not scan the file for every pattern"; `baseline_prompt.md` asks for "every
error-handling defect". The unit-005 reasoning trace shows the model reading
100 % of the files and explicitly rejecting 17 candidates, which is consistent
with the contract doing most of the selection — but that is one trace, not an
experiment.

The follow-up is prepared as a **one-variable ablation**, not another tool
comparison:

- The control arm is the **archived** agentic campaign, reused instead of
  re-run. That is a verified equivalence, not an assumption: `4f64b01` changes
  only `README.md`, `docs/` and `experiments/`, so `prompts/`, `schemas/`,
  `policies/` and `src/` are byte-identical to `4e8d030`, the commit the five
  archived runs were produced from. `ablation_prepare.sh` re-derives the
  system-prompt, explore-prompt, schema and policy hashes from HEAD and aborts
  if any of them, the repo tree or any run condition differs.
- Only the recall arm is newly built, from a detached worktree at the same
  Errwise HEAD with a single source difference: `prompts/explore.md` is
  replaced by `experiments/prompts/explore-recall.md`. The five recall runs are
  launched as five **parallel** detached jobs; the archived control ran its
  five sequentially, so a provider throttling under the new load would appear
  as `transport_retries` and longer wall time and must be reported.
- The recall prompt changes only three instructions: the EH list is applied
  systematically to code already read; every supported instance is reported;
  borderline cases use lower confidence instead of being silently dropped. The
  evidence rules, read-before-cite, line scope, fact rules, schema and the
  prohibition on severity are unchanged.
- Both arms review the same frozen Thegan revision `0d9c52a`, whole tracked
  repo, default include, the same 6 units at 200000 chars, the same OpenRouter
  model and `cohere` slug, temperature 0, 50 agentic steps and 5 runs per arm.
  Only the explore prompt hash may differ; the analysis exits non-zero if any
  other reported condition differs or the unit membership changes.
- The arms are compared with the campaign's own anchor rule and canonical line
  tolerance. The decisive numbers are findings/run, union anchors, stability,
  cross-arm Jaccard, coverage of the 86 `pi`-only anchors, and cost/tokens/reads.

Pre-registered reading:

- If recall coverage of `pi`-only anchors rises substantially while precision
  on a later blind sample does not collapse, the conservative prompt is a main
  driver and the loop was not recall-bound.
- If recall stays close to control despite the relaxed contract, selection is
  not explained by those three instructions alone; look at loop mechanics,
  tool affordances and remaining prompt incentives.
- If recall finds more but mostly unstable singletons, that reproduces the
  `pi` pattern and separates count from reliability.
- A result on this corpus is still one model and one repository. It cannot
  establish a universal precision/recall trade-off.

`experiments/ablation_prepare.sh` verifies the control equivalence, builds the
recall binary and writes `provenance.json`; `ablation_jobs.sh` prints the five
spawn commands, one per recall run; `analyze_prompt_ablation.py` refuses to
compare mismatched conditions. Five whole-repo recall runs cost about $1.10 at
the measured agentic baseline. As before, more anchors is not synonymous with
more real defects until a sample is read back without arm labels.

### Results: the prompt, not the loop

Both arms ran to completion: the control is the archived five-run agentic
campaign, the recall arm is five fresh runs from the same revision, the same
binary except for one source file's prompt, and the same six units.
`analyze_prompt_ablation.py` exits non-zero on a mismatch; it reports no
mismatch — `repo_tree`, `repo_head`, unit membership, `max_unit_chars`,
`max_units`, model, provider slug, temperature, `policy_sha256`, `schema_sha256`
and `system_prompt_sha256` are identical across the ten runs, and exactly one
condition differs, `agentic_prompt_sha256`.

| metric | control (archived) | recall (new) |
|---|---|---|
| findings per run | 13–18 (mean 15.8) | 76–102 (mean 89.2) |
| union anchors | 35 | 147 |
| in all 5 runs | 5 | 35 |
| in exactly 1 run | 14 | 45 |
| within-arm Jaccard | 0.371 | 0.510 |
| files touched | 19 | 24 |
| reads per run | 86–91 | 100–104 |
| rounds per run | 96–101 | 114–127 |
| truncated rounds (5 runs) | 2 | 0 |
| stalled / rejected rounds (5 runs) | 4 / 6 | 15 / 15 |
| unverified findings | 3 of 79 (3.8 %) | 5 of 446 (1.1 %) |
| priority mix P0/P1/P2 | 1 / 13 / 65 | 3 / 152 / 291 |
| cost per run | $0.2212 | $0.1963 |
| tokens per run | 2 953 022 | 3 778 778 |
| wall clock per run | 1 090 s | 1 048 s |
| exit code | 1 (blocking finding) | 1, no technical error, 6/6 units `ok` |

Between the arms: 34 shared anchors, 1 control-only (`src/agent/mod.rs:443`),
113 recall-only. The control arm is covered by the recall arm to 97.1 %, the
recall arm by the control arm to 23.1 %, Jaccard 0.157. The recall arm contains
the control arm almost entirely and adds a long, thin tail. Per union anchor the
recall arm costs $0.0067 against the control's $0.0316 — 4.7× cheaper, because
the anchor count grows faster than the token count.

**Detection.** These three instructions are not a side constraint; they are the
bottleneck. At the same revision, model, temperature and schema, replacing them
multiplies anchors by 5.7 (35 → 147), raises run-to-run stability *and* the
count at the same time (within-arm Jaccard 0.371 → 0.510, anchors in all five
runs 5 → 35), and gets cheaper per run. The earlier account read the unit-005
trace as evidence that selection happened at submission time rather than at
coverage; five controlled runs now say the same thing quantitatively.

**The `web.rs` group.** The frozen corpus contains five structurally identical
error bodies — `parse_tavily` (301), `parse_google` (345), `parse_searx` (398),
`parse_ddg` (427), `parse_wikipedia` (484) — all carrying the same
`let Ok(v) = serde_json::from_str::<Value>(text) else { return Vec::new(); };`.
The control arm never reported one of them in five runs (its two `web.rs`
findings sit on the status checks at 422 and 479, which is the neighbouring
defect, not these). The recall arm reported all five in runs 2 and 4, and only
the first in runs 1, 3 and 5. So the instruction "report every supported
instance, including repeated instances of the same pattern" does what it says —
but only in 2 of 5 runs. Raising recall is not the same as making it
deterministic, and that is the honest reading of this block.

**Coverage of the `pi`-only anchors.** In the pre-registered three-arm space
there are 86 such anchors. Admitting the recall keys into the same canonical
space maps them onto 85 distinct anchors — the added keys are within the line
tolerance of some `pi` anchors and merge two previously separate groups, which
is a property of the strata rule and is reported rather than hidden. Recall
covers 51 of those 85 in at least one run (run by run: 20, 25, 24, 32, 27);
control and single-shot cover 0. The conservative prompt was holding back about
60 % of the distance to the independent loop's exclusive anchors.

The distance analysis above sharpens this. Of the 86 `pi`-only anchors, the
three-arm comparison found an Errwise anchor within 10 lines of only 5, and
within 30 lines of 26. With the recall arm added, 43 of the 86 have a recall
finding on the exact start line in some run, 50 within 2 lines, 52 within 5,
58 within 10 and 63 within 20 (measured on the raw keys; the 51-of-85 figure
above is the same effect in the merged canonical space). The "genuine
non-coverage" the section above concludes is therefore mostly a property of the
conservative contract, not of the unit split or the line tolerance — the same
code, same units, same tool, and the distance collapses.

**And the tail.** Two counterweights. 34 anchors stay exclusive to `pi` across
all four arms, so the gap is closed, not removed. And of the 35 anchors that are
exclusive to the recall arm, 6 appear in three or more of the five runs and
**none** in all five: the newly detected tail has the singleton shape for which
`cross-tool-baseline.md` criticised the `pi` arm. Count and stability both rose
where the two arms overlap; in the added tail, only count rose.

**Reading against the pre-registration.** The first pre-registered reading —
"if recall coverage of `pi`-only anchors rises substantially while precision on
a later blind sample does not collapse, the conservative prompt is a main driver
and the loop was not recall-bound" — is half satisfied: coverage rises from 0 %
to 60 %, and precision is still unmeasured here, because the adjudication sample
drawn for the three-arm campaign contains no recall claims. The third reading
applies as well: recall finds more, and part of the addition is unstable
singletons. The decision is therefore "prompt contract is a major driver of the
shipped agentic arm", not "the loop was recall-bound" — that second sentence
needs a precision pass over the recall-only anchors, which has not been done.

**Throttling check.** The five recall runs ran in parallel where the control ran
sequentially, so a provider under the extra load would show up here. It does
not: no run reports a transport retry, and wall clock per run is 1 048 s
parallel against 1 090 s sequential. The cost and token numbers above are
therefore comparable across the two arms.

**Limits.** One model, one repository, one prompt variant, and three
instructions changed together — the ablation isolates the prompt from the loop,
not the three instructions from each other. It establishes nothing about
precision: a run that reports five times as many anchors can be five times
further from the truth, and these numbers cannot see the difference. The recall
campaign cost $0.98 for five runs.

### First adjudication pass: a model, not a human

The 48 sampled anchors are no longer empty. They were labelled by a **second
model pass**, and the order of that sentence is the point: the labels are a
review of the claims, not a human adjudication, and the model doing it is the
same family that produced the claims. What it buys is a first bound; what it
does not buy is the thing the pre-registration asked for.

How it was done, so it can be repeated or dismissed:

- Each anchor is rendered blind — the stratum and the arm names are removed, and
  the claims appear as bare text with no attribution — together with 10 lines
  before and 12 after the flagged line from the frozen revision, so the judge
  sees the code and not a summary of it.
- Two independent passes over the same blinded sheet, both at temperature 0,
  with a strict definition: a defect needs a path where an error or unexpected
  condition is silently ignored, mishandled, lost or not propagated; style,
  naming, missing docs and test-only `unwrap` are explicitly not defects.
- An anchor counts as a defect only when both passes say so. Where they disagree
  the label is kept as **split**, not rounded away.
- Pass agreement is 41 of 48, Cohen's κ 0.651. The two passes cost $0.113
  together.

| stratum | sampled | defect | split | not a defect | actionable |
|---|---|---|---|---|---|
| shared by all three arms | 19 of 19 | 17 | 1 | 1 | 17 |
| single-shot only | 2 of 2 | 1 | 1 | 0 | 1 |
| agentic only | 2 of 2 | 1 | 1 | 0 | 1 |
| `pi` only | 25 of 86 | 11 | 4 | 10 | 11 |

Read as a range, treating every split as a defect at the top and as no defect at
the bottom: the shared stratum is 89–95 % real, the `pi`-only stratum is
**44–60 % real**. This is the first number in the campaign that speaks to
precision rather than agreement, and it moves the honest conclusion in two
directions at once.

**It confirms the reliability claim.** The 19 anchors that every arm reports are
not merely agreed, they are, on this reading, real — 17 of 19 with both passes
positive and 17 actionable. The 0 % unvalidated rate and the containment of the
agentic arm inside the others now have a quality counterpart, which agreement
alone could never provide.

**It weakens the `pi` recall argument.** Ten of 25 sampled `pi`-only anchors
were judged not defects by both passes. If that rate held over the whole
stratum, roughly 34–48 of the 86 anchors that make `pi` look like the wider
net are noise on this reading — which is exactly the sentence
`cross-tool-baseline.md` refused to write without adjudication. It should not be
written now either: 25 of 86 is a subsample, the judge shares a family with the
tools, and "the judge called it a non-defect" is not a human verdict.

**It does not rescue the recall arm's tail.** Splitting the sampled `pi`-only
anchors by whether the recall arm found a matching finding within 5 lines gives
13 covered and 12 still exclusive, and the defect rate is the same in both
(6 and 5 of them, 46–62 % against 42–58 %). On this small sample, the extra `pi`
anchors that the recall prompt newly reaches are no better than the ones it
still misses. The prompt closes distance; it does not preferentially close the
distance that matters.

**And it cannot judge the recall arm's own claims.** The sample was drawn for
the three-arm campaign, so it contains no recall-only anchor. The 113 anchors
the recall arm adds, and the 35 that are exclusive to it, remain entirely
unadjudicated — by model or by human. The recall section above therefore still
says what it said: more anchors, more stability in the overlap, an unstable
tail, and nothing at all about precision.

What would settle it is the pass this document has now twice deferred: a person
reading the same 48 anchors, plus a fresh stratified draw that includes the
recall arm. The machinery is in place — `sample_adjudication.py` draws a
reproducible sample, and the labels live next to the claims in
`adjudication-sample-20261207.json` — so the missing ingredient is reading time,
not tooling.

### The blocking set: what `--runs 3` actually stabilises

Every analysis above is over the whole finding set. A CI gate does not use the
whole finding set. `errwise review` exits non-zero when a finding carries a
priority in `--fail-on` (default `P0,P1`) and is not downgraded to
`P2-unverified`, so the only set that decides a merge is

```
blocking = priority in fail-on and not unverified
```

`experiments/analyze_blocking_stability.py` measures that set on the archived
campaign, with no model call and no cost. Anchors are grouped as everywhere else
(same path, ≤5 lines, components over the five runs), findings are first
collapsed inside each run the way the tool collapses them, and the gate is
simulated for every `C(5,3)` permutation, which is exactly what `--runs 3` does
over five observed runs.

| | .rs files only | all files |
|---|---|---|
| blocking findings per run | 3, 2, 2, 1, 3 | 4, 3, 3, 1, 3 |
| distinct blocking anchors | 10 | 11 |
| frequency 1/2/3/4/5 | 9 / 1 / 0 / 0 / 0 | 9 / 1 / 1 / 0 / 0 |
| in ≥3 of 5 runs | 0 | 1 (`install.ps1:29`) |
| 3-run union | min 5, median 6, max 8 | min 6, median 7, max 9 |
| positive gate | 10 of 10 permutations | 10 of 10 permutations |
| anchors seen by ≥2 runs whose blocking status flips | 0 of 1 | 0 of 2 |
| P0-only gate, positive gate | 6 of 10 permutations | — |

Three observations that the anchor analysis could not make.

**The gate fires reliably; the reason does not repeat.** `--runs 3` blocks in
every one of the ten permutations, in both corpora. But nine of the ten blocking
anchors appear in exactly one of the five runs, so which sites produce the block
is largely a draw: 12 sites across the permutations, each present in 6 of 10
(`install.ps1:29` is the single exception, 3/5 runs and 10/10 permutations).
Stability of the *decision* is not stability of the *evidence*.

**The single-shot arm is in the same place, so this is not the loop.** Its
blocking anchors are 10 singletons and 4 doubles out of 14, nothing in ≥3/5 —
but it is the archived, confounded arm and is quoted here only because the
number is indistinguishable at this sample size. Whatever makes the blocking set
unstable, the agentic mode is not what fixes it, and the priority layer is a
plausible place to look: the same anchor can come out blocking in one run and
non-blocking in the next, and a P0/P1 rule whose decisive fact is `unknown` in
one run leaves the set entirely as `P2-unverified` (3 findings across the five
agentic runs).

**`--fail-on P0` is not the answer either.** Restricting the gate to P0 leaves
one blocking anchor in five runs (a single run), and the gate then fires in only
6 of 10 permutations: a narrower gate does not trade recall of defects for
stability, it trades a hop of the bucket.

What this does not say: that the blocking findings are wrong. Nine singletons
out of ten anchors is a statement about repetition, not about truth. A site can
be reported once and be real; the campaign's first model adjudication pass
already found the shared stratum to be 89–95 % real while the `pi`-only stratum
was 44–60 %. What the table says is narrower and sufficient for the gate
question: **a `--runs 3` gate gives a stable yes/no and an unstable list, so a
required check that blocks on `P0,P1` will sometimes block a PR for a finding no
other run of the same code produced.**

Reproduce (no cost, ~1 s). The script is in this repository, the run
directories are not — the campaign lives outside it, as the other experiments in
`experiments/` already assume (`EXPERIMENT_DIR`, default
`/home/lochmann/errwise-experiments`):

```sh
python3 experiments/analyze_blocking_stability.py \
  /home/lochmann/errwise-experiments/agentic-baseline-20261207/agentic-run-* \
  --json /home/lochmann/errwise-experiments/blocking-stability-20261207.json
```

The report file records the full anchor list with run membership and the number
of permutations each anchor appears in. Open question this does not close: the
numbers are five runs of one corpus at one revision, and a frequency of 1/5
cannot be distinguished from 1/3 at this sample size. A cheap follow-up is to
expose the per-anchor frequency in the merged report (`--runs N`), because then
the customer can gate on "seen in ≥k runs" instead of on a list that changes
between runs.
