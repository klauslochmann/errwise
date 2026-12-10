# Cross-tool baseline — Errwise vs. an agentic reviewer

> **Policy era.** Written while findings carried a `P0`–`P3` priority from the
> built-in policy. The policy, the submission's `facts` and the `score`
> subcommand were later removed: the model reports a rule id, a location,
> evidence and a message, and the project's rule file decides what blocks.
> The mechanism and the measurements below are otherwise unchanged; where they
> name a priority or a policy rule, read it as history.


The stability experiments in `stability-experiments.md` measure how much
*Errwise* moves between runs. That answers "is this tool self-consistent", but
not "is a self-consistent tool a good one". A reviewer could be perfectly stable
and miss most defects.

This experiment puts a number on the other side: run an **independent,
equally capable reviewer** — one that uses a normal agentic loop, re-reads the
files and decides for itself when it is done — over the *same* source and ask
how far the two tools are apart.

Read it as a **ceiling, not a target**. The gap between two independent
reviewers bounds what any non-deterministic tool can reach; it does not say
which tool is closer to the truth.

## Setup

| | |
|---|---|
| Baseline tool | `pi` 1.5.2 (agentic loop, TypeScript; `--tools read`, `--no-session`) |
| Errwise | repo `HEAD` frozen at `0d9c52af0561a89e85b0d6482fb7ca4d9a4e5c59` |
| Model (both) | `deepseek/deepseek-v4.1-flash`, thinking `high` |
| Scope | the 61 files of the Errwise run units (thegan), same 6-unit split |
| Runs each | 5 (5 Errwise single reviews + 5 pi reviews = 10 raters) |
| Cost | Errwise 5 runs **$0.34** · pi 5 runs **$0.90** (~$0.18/run) |
| Wall clock | pi: ~10 min/run, ~50 min total |

The pi prompt asks for a bare JSON array of
`{path, line_start, line_end, priority, message}`. Priorities are the P0–P3
labels, not the EH taxonomy: an independent reviewer does not share Errwise's
vocabulary, so requiring EH ids would measure prompt compliance rather than
agreement. pi stays inside the assigned unit (verified: 0 files read outside
scope, files only re-read).

Driver, prompt and analyzer are under `experiments/`:
`run_baseline_pi.sh`, `baseline_prompt.md`, `extract_pi_findings.py`,
`baseline_agreement.py`. Raw run directories are not committed here; the working
copies live in `/home/lochmann/errwise-experiments/baseline-pi-20261207/`.

## Anchors

Findings are grouped into anchors exactly as in the stability analysis
(overlap inside a run, 5-line tolerance between runs).

| rater | findings | anchors |
|---|---|---|
| Errwise 5-run union | 118 | **51** |
| pi 5-run union | 389 | **144** |
| shared | | **31** |

pi covers **61 %** of Errwise's anchors; Errwise covers **22 %** of pi's. In
files: Errwise flags 15 files, pi 30 — pi reported in **15 files Errwise never
touched**.

## Agreement

| pair | mean pairwise Jaccard |
|---|---|
| Errwise × Errwise | 0.383 |
| pi × pi | **0.424** |
| Errwise × pi | 0.199 |

Two independent reviewers over identical code share roughly **one anchor in
five** (0.199). The 5-run union of one tool spans 51 anchors, the other 144;
that union is the honest denominator, and it is large.

**pi is not less self-consistent than Errwise — it is slightly more.** The
prior expectation ("an agentic loop is non-reproducible by construction, so it
must drift more") did not hold here. A loop that re-reads its unit converges on
the codebase's dominant pattern; the single-shot reviewer returns a *subset*,
and which subset varies more.

Caveat: pi reports 2–3× as many anchors, and a reviewer that reports more
overlaps with itself more by construction. Part of the 0.424 is that effect,
not steadiness of opinion.

## Priorities

Priorities are the category (P0–P3). Fleiss' kappa needs a subset seen by every
rater (only 3 anchors here, so it is not usable); **Krippendorff's α** tolerates
missing values and is the fair cross-tool number.

| coefficient | value |
|---|---|
| Krippendorff α (all 10 raters, 97 anchors) | 0.502 |
| α within Errwise | 0.468 |
| α within pi | 0.575 |

Distribution over the 5 runs:

| tool | P0 | P1 | P2 | P3 |
|---|---|---|---|---|
| Errwise | 0 | 20 | 98 | 0 |
| pi | 1 | **197** | 93 | 15 |

pi's α is higher, but read with the distribution: pi labels almost everything
**P1**, and "always the same label" is consistent without being informative.

On the anchors both tools report, agreement is **exact ~53–67 %**, the rest
almost always **exactly one step apart**, essentially never two. That is not
noise — it is a **systematic severity inflation of about one level**: pi judges
a silently swallowed result as P1 where Errwise's policy computes P2. Errwise
can be confidently "wrong" the same way every time (a wrong observation is
stably wrong); pi's P1 default is a *bias*, not a per-run wobble.

## Reliability of the loop

`run-5/unit-004` did **not produce a result**. After 59 tool calls pi stopped
mid-loop (`"Now let me verify the smaller files' line numbers."`, finish reason
`stop`) and emitted no findings array. That is **1 of 30 units = 3.3 %**.

This is the failure mode Errwise's enforced tool contract is built to prevent:
one call per unit, a schema the answer must satisfy, and a bounded repair path
instead of a loop the model can exit empty.

## Spot check — is "more found" also "more true"?

~20 of the 41 pi-only anchors (run 1) were read back at the frozen commit.
Three rough classes:

* **Real, fixable (~half).** Silent swallowing with a visible consequence —
  e.g. all five `parse_*` in `src/tools/web.rs` return an empty hit list on a
  JSON error, so an API failure reads as "no results"; `telegram.rs:2001`
  swallows the offset fetch and replays old updates after a restart;
  `memory/store.rs:116` turns a read error into "empty" and drops preserved
  proposals; `contrib/thegan-backup.timer` has no matching service.
* **Not defects (~20 %).** Deliberate design, framed as a bug: the `let _ =
  flush()` in `cli.rs` has a comment explaining it; the 1024-char caption trim
  is documented; `from_utf8_lossy` in `read.rs` is intentional tolerance.
* **Trivial / pedantic (rest).** Technically true, not worth a fix.

So pi's observations are almost always **factually correct**, but "correct
observation" is not "defect". Rough precision for *actionable* findings:
**~55–60 %**; for *factually accurate* findings: **~85–90 %**. Errwise is
higher by construction, not because the model is better — every Errwise finding
passed path/line/verbatim-quote validation, severity leaks are rejected, and an
invalid submission fails the review. pi validates nothing.

Also note: only 11 of 41 pi-only anchors sit within 15 lines of an Errwise
finding in the same file — for many, Errwise flagged *something else* in that
file rather than missing the same spot. 13 are in files Errwise never flagged at
all: those are the genuine recall gaps.

## What this does and does not say

* **Does:** an agentic loop finds materially more (61 % coverage of Errwise,
  15 extra files) and is *not* less repeatable in detection.
* **Does:** the loop does not produce trustworthy priorities — a one-level
  severity bias plus 3 % outright failures. Priorities are what a CI gate
  blocks on, which is exactly the part the loop cannot guarantee.
* **Does not:** prove pi's extra anchors are real. Spot checks are promising, not
  conclusive; a full precision pass over all 41/113 has not been done.
* **Does not:** compare wall-clock or token cost at equal recall — pi is ~2.6×
  the cost for ~3× the anchors, which is neither a win nor a loss without a
  recall target.

The division of labour this points at is **detection vs. gate**: a loop (or any
strong detector) produces observations; the value Errwise adds is validating
them and computing priorities deterministically, which is the only part a
blocking reviewer can be allowed to depend on. *"LLM observations. Deterministic
priorities."* is the summary of this measurement, not a slogan over it.
