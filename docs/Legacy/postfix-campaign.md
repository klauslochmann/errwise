# After the fixes: what the second campaign shows

> **Policy era.** Written while findings carried a `P0`–`P3` priority from the
> built-in policy. The policy, the submission's `facts` and the `score`
> subcommand were later removed: the model reports a rule id, a location,
> evidence and a message, and the project's rule file decides what blocks.
> The mechanism and the measurements below are otherwise unchanged; where they
> name a priority or a policy rule, read it as history.


The first measurement established the shape of the problem: the gate fires
reliably, the list it fires on does not repeat. The obvious next question is
what happens after someone acts on the findings — fix the defects, re-run, see
whether the picture settles. That is what this campaign answers, and the answer
is not the one a customer hopes for.

## Setup

One codebase, two campaigns, identical configuration: the same model
(`deepseek/deepseek-v4.1-flash`, provider pinned to one upstream), temperature
0, `--include src/**/*.rs`, `--runs 1`, `--max-steps 50`, the same prompt,
schema and policy (hashes recorded in each `provenance.json`), five runs each.
Only the code differs.

The first campaign reviewed revision `0d9c52a`. Its findings were then worked
through in a dedicated fix commit, and the second campaign reviewed the result.

Both campaigns were analysed with `experiments/analyze_blocking_stability.py`,
which measures the set that actually decides a merge — `priority in P0,P1` and
not downgraded to `P2-unverified` — rather than the finding set as a whole.

## The numbers

    blocking findings per run   before  3, 2, 2, 1, 3     after  5, 6, 5, 5, 5
    distinct blocking anchors   before  10                after  13
    frequency 5..1              before  9/1/0/0/0         after  6/3/2/2/0
    seen in >= 3 of 5 runs      before  0                 after  4
    3-run union (CI gate)       before  5 .. 8            after  8 .. 12
    gate blocks                      10/10 permutations        10/10
    flips on shared anchors          priority 0/7, status 0/7

Cost per run roughly doubled, from about $0.11 to about $0.26 (both figures
include the agentic loop over five units).

Two things improve. The run-to-run overlap does: four anchors appear in three or
more runs, where before there was not a single one. And the number of blocking
findings per run is higher and much tighter (5, 6, 5, 5, 5 against 3, 2, 2, 1,
3) — the gate no longer has quiet runs.

One thing does not improve, and it is the thing that matters. **Six of thirteen
anchors still appear exactly once in five runs.** A customer who re-runs CI and
takes the blocking list at face value still sees a different list.

## What the fixes changed, and what they did not

For every anchor in the second campaign, the line quoted by the finding was
compared against the revision the first campaign reviewed:

- **Ten of thirteen anchors are the exact same line of code, unchanged.** Some
  moved (store.rs 241 to 257, store.rs 264/265 to 280/281, telegram.rs 995 to
  1008, grep.rs 75 to 81/85) because the fix commit touched the same files above
  or below them. The defect is still there, byte for byte, in the second
  campaign's list.
- Three anchors the fix commit did not touch at all — spawn.rs:67 among them,
  which blocked in the first campaign — simply did not come back. Not because
  they were fixed, but because the second set of five runs did not pick them.
- Three anchors from the first campaign disappear for the right reason: they
  were the ones the fix commit actually changed (telegram.rs 773, bash.rs 207,
  grep.rs 66).

So on this codebase the fix pass converted roughly a third of the old blocking
set into genuinely resolved findings and left the rest untouched. The rest of
the old set and about nine new anchors are, in the second campaign's judgement,
the same defect pattern — an I/O or parse failure collapsing into an empty
value — at places the fix pass did not go.

## The three lessons

**A stable list and a correct list are different properties.** The second
campaign is more stable (four anchors recurring instead of zero) and no more
correct than the first: the recurring ones are recurring defects the fixes
walked past. Stability is worth having, but measuring it must not be confused
with measuring quality.

**Stability correlates with how many anchors there are.** Ten anchors produced
zero recurrence, thirteen produced four. Some of the "improvement" is arithmetic,
not behaviour: with a larger candidate pool, more overlapping hits are expected.
Any comparison between campaigns has to hold the anchor count in view, or it
will read a pure counting effect as a quality gain.

**Line numbers are the wrong identity.** Four of the thirteen anchors in the
second campaign sit on the same lines as the first campaign's, only shifted by
the edits around them. A rachet or baseline keyed on `path:pattern:start-end`
would have treated every shifted anchor as new and every unshifted one as
unchanged, which is exactly backwards from what it would report. The identity
has to be content-addressed (`path | symbol | kind | normalized snippet`) before
anything can be persisted between runs.

## Reproduce

    BIN=~/errwise/target/debug/errwise \
    REPO=~/thegan \
    OUT_ROOT=~/errwise-experiments/postfix-thegan-20261207 \
    ./run_postfix_one.sh 1        # ... 2 3 4 5

    python3 analyze_blocking_stability.py postfix-thegan-20261207/agentic-run-* \
        --label postfix --json blocking-stability-postfix-compare-post.json

The pre-fix arm is `agentic-baseline-20261207/agentic-run-*` and its analysis is
in `blocking-stability-postfix-compare-pre.json`. Campaign directories live
outside the repository; the two comparison JSONs and this document are checked
in.
