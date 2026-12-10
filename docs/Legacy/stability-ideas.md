# Making reviews stable: candidate ideas

> **Policy era.** Written while findings carried a `P0`–`P3` priority from the
> built-in policy. The policy, the submission's `facts` and the `score`
> subcommand were later removed: the model reports a rule id, a location,
> evidence and a message, and the project's rule file decides what blocks.
> The mechanism and the measurements below are otherwise unchanged; where they
> name a priority or a policy rule, read it as history.


Findings can vary. Priorities don't — that was the claim. The blocking set
measurement says otherwise in one specific way: with `--runs 3` the gate fires
reliably, but *which* defect it fires on is close to a coin flip. In the
archived agentic campaign, nine of ten blocking anchors appear in exactly one of
five runs and none appears in three or more; each anchor shows up in 6 of the 10
`C(5,3)` permutations. The decision is stable, the evidence is not.

This file collects ideas for closing that gap, with what each one actually buys
and what it costs. Nothing here is implemented. No numbers below are new
measurements unless they are marked as measured; the rest is reasoning and
design.

## What "stable" has to mean

Three different things are called stability, and they need different fixes:

1. **Does the gate fire at all?** Already stable today: 10 of 10 permutations in
   both corpora, and the block rate barely moves between runs. Not the problem.
2. **Does the same defect block twice?** This is the problem. Nine singletons of
   ten anchors.
3. **Does the same defect get the same verdict when it is seen twice?** On the
   anchors that are seen by two or more runs, priority and blocking status
   almost never flip (0 of 15 in one corpus, 0 of 2 and 1 of 1 in others). The
   judgement is stable. Only the *occurrence* is not.

That distinction is the whole lever: the instability is in which candidates get
looked at and reported, not in how a candidate is judged. Anything that narrows
the candidate space, or that checks a judgement outside the sampling process,
attacks the real problem. Anything that averages more samples of the same
process does not.

## Idea 1 — Closed candidate set (census review)

Enumerate the candidate sites deterministically before any model call, and
require exactly one verdict per site instead of "the defects you happened to
find". Detection becomes classification.

- A pre-scan collects every site where an error can be handled badly: discarded
  results, `.ok()`, default-on-error, empty catch, error-to-empty returns, and
  so on. Each site gets an identity that survives line movement:
  `sha1(path | symbol | kind | normalized snippet)`.
- The model receives the fixed list and must return a verdict for every
  `site_id` — pattern, facts, evidence quote, or an explicit "not a defect".
  Missing or unknown ids fail validation and are repaired.
- The existing deterministic policy scores the verdicts. The gate stays exactly
  where it is; only the input becomes complete.

Prototype result (measured, frozen revision, `src/**/*.rs`, test modules
excluded): 584 sites in 25 files, 213 file/function pairs. Distribution:
log-and-continue 128, unwrap-or 103, let-underscore 85, dot-ok 53, write-result
40, if-let-ok 30, read-result 27, unwrap-or-default 25, err-ignored-arm 21,
spawn-result 20, let-ok-else 19, panic-expect 10, map-err-discard 8,
from-utf8-lossy 8, send-unobserved 5, panic-unwrap 2. 365 of the 584 sites have
an identical body signature with at least one other site (55 groups), largest
groups 24x `dot-ok`, 15x `let-underscore`, 14x log-and-continue.

Coverage of the known blocking findings: 11 of 14 map onto a census site within
3 lines, including all ten `.rs` anchors; the three misses are one finding
outside the include pattern. With the right include the coverage is complete on
this corpus.

Why it stabilises: the candidate space stops being sampled. A site that is in
the list is judged in every run; the "was it noticed this time" step disappears.
Sites with identical bodies are still separate places a human must fix, but they
can share one judgement, which is exactly the case the current prompt gets
wrong.

What it costs: one model call per site, or per batch of sites. Roughly 584
verdicts at ~150 output tokens each is ~90k output tokens per full pass before
reading time, so the cheap end of a few dollars per run. Cheaper than five full
agentic runs, and the cost is per *site*, not per *finding found*, so it does
not grow with how talkative the model is.

Open questions: `log-and-continue` (128 sites) is the largest class and the least
discriminating — it probably belongs in the prompt rules, not in the candidate
space. `panic-unwrap` finds only 2 production sites once test modules are
excluded; 186 of its 188 raw hits were test unwraps. Both suggest the pattern
table needs a first pass over what a site costs versus what it discriminates.

## Idea 2 — Proof-carrying findings (witness review)

Do not re-ask the model whether a candidate is real. Ask it to prove it, and let
a deterministic process check the proof.

- For each P0/P1 candidate, a fresh context receives only that candidate plus
  the relevant code and must produce a regression test and a minimal fix, or
  `not verifiable`.
- CI applies the test in an isolated worktree: the test fails on HEAD, passes
  with the fix, and the result is repeatable across several executions. The
  outcome is cached by code and test hash.
- Only verified candidates block. Everything else is a comment.

Why it stabilises: the gate no longer depends on a second sample from the same
process. A singleton with a witness is a defect that reproduces; a singleton
without one does not block. No census, no majority vote, no five full reviews.

What it costs: a test run per candidate, plus one focused model call per
candidate. In a language where error paths are injectable — mocks, fault
injection, a thrown error from the I/O or transport layer — this is cheap and
mechanical. Where a defect is a design smell rather than a behaviour, the
witness simply does not exist, and the candidate correctly stops blocking.

Honest limit: this stabilises the *evaluation* of a candidate, not the
*discovery* of it. What a run never finds, it cannot prove. That is the right
trade for a gate — a gate should fire on reproducible defects — but it is not a
fix for recall.

Cheap test before building anything: take 20–30 blocking candidates from
existing runs and run only the witness phase. Measure the share of candidates
that are verifiable, the overlap of the resulting blocking sets, and the cost
per verified blocker. If under about half are verifiable, the defect definition
is too loose for the rule set to gate on.

## Idea 3 — Ratchet instead of coin flip

Record the union of blocking findings per base revision in the baseline. A
re-run on the same revision may only add findings, never drop them.

- The first run on a revision decides what blocks; later runs on the same
  revision can raise but not lower the set.
- Re-running CI on an unchanged PR can therefore never turn a red gate green.

Why it stabilises: it removes the re-roll. It does nothing for the first run,
which is the honest weakness, but the flip-flop afterwards — the thing a
reviewer actually experiences as unreliability — is gone.

What it costs: baseline bookkeeping, one file per base revision, and a rule for
what "same revision" means once the branch moves. The fingerprint already exists
and is content-addressable, so the mechanics are mostly there.

## Idea 4 — Targeted fact interrogation

The P0/P1 to `P2-unverified` downgrade turns on a few decisive facts. When one
of them is `unknown`, ask one narrow question about that site instead of
repeating the whole review.

- On a downgraded candidate, request the missing fact only: is this failure
  logged, does the caller handle it, is the value validated upstream.
- Merge the answer into the existing finding and re-score deterministically.

Why it stabilises: it attacks the exact boundary the gate sits on. A run whose
verdict differs from another because one fact came back `unknown` gets a second,
cheaper chance at the same fact rather than a fresh full review.

What it costs: one small call per downgraded candidate. Measured, the downgrade
is rare — three findings across five agentic runs — so this is nearly free, but
it is also small: it fixes the boundary, not the nine singletons.

## What does not work, and why

- **More runs.** Five runs of the same process give a smaller set, not a more
  reproducible one. The instability is in which sites are reported, and
  averaging samples of a sampled process does not remove the sampling.
- **Majority voting over free-form findings.** Same reason, plus it discards
  real single-shot findings, which are exactly the majority of the blocking set
  today.
- **Tightening the gate to P0.** Measured: one blocking anchor across five runs,
  and the gate fires in only 6 of 10 permutations. A narrower gate trades a hop
  of the bucket, not stability.

## Ordering

Idea 3 is the cheapest and can be done without a model call. Idea 1 has a
measured prototype and the highest ceiling, but needs the prompt, the schema and
a cost measurement. Idea 2 is the most convincing to a customer and the most
work. Idea 4 is nearly free and fixes a boundary rather than the problem.

If the goal is a number for a decision: idea 1 measured with the existing
blocking-stability script over several repetitions, and idea 2 measured as share
of verifiable candidates on existing blockers.
