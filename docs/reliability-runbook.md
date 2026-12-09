# Checking whether Errwise is reliable on your own codebase

> **Policy era.** Written while findings carried a `P0`–`P3` priority from the
> built-in policy. The policy, the submission's `facts` and the `score`
> subcommand were later removed: the model reports a rule id, a location,
> evidence and a message, and the project's rule file decides what blocks.
> The mechanism and the measurements below are otherwise unchanged; where they
> name a priority or a policy rule, read it as history.


This file prescribes how to determine whether Errwise is reliable for **your**
language and **your** codebase. It is written to be followed literally by an
agent working inside this repository, and the result of following it is a
measurement, not an opinion.

The claim under test is narrow. Errwise decides deterministically which findings
block a merge — that decision can be checked by re-scoring the same findings
offline, and it reproduces. What is not guaranteed is that two runs of the same
revision *report the same defects*. Your language, your library idioms and the
size of your files all influence that, so it has to be measured on your corpus
rather than argued about in general. The measurement is the overlap of the
blocking sets of five independent reviews of one frozen revision.

Driving the CLI is the whole job here. The goal is not "review and report". The
goal is "produce five independent reviews of one frozen revision, with
everything on disk that is needed to compare them, so that a human can decide
whether the gate is trustworthy for this codebase".

Read this file completely before running anything. Almost every mistake here is
expensive: a review of a real repository with a frontier model costs real money
and takes a long time per pass.

## What the campaign is for

Errwise decides deterministically which findings block a merge: a finding blocks
when its priority is in the policy's `fail-on` set (default `P0,P1`) and it was
not downgraded to `P2-unverified`. That decision is stable. What is *not* stable
is which defects get reported in the first place.

So a single run answers "is there a blocking finding?" and a campaign of five
runs answers the question a customer actually asks: "if I run this gate twice,
do I get the same list?" The measure that matters is the overlap of the blocking
sets across the five runs — how many anchors appear in one run only, how many in
three or more of five, and whether the gate ever fails to fire at all.

Everything below serves that measurement. Anything that makes the five runs
differ in configuration destroys it.

## 1. Preconditions

Two things have to hold before the first run:

- The revision to review is frozen. Record it and do not review a moving target:
  ```sh
  git rev-parse HEAD
  ```
  All five runs must report that same commit. If the branch moves while the
  campaign runs, the campaign is void — start over on the new revision rather
  than mixing.

- There is somewhere to write the artifacts. Do not use errwise's default
  output directory `.errwise/` for a campaign; five runs would overwrite each
  other. Use an explicit per-run directory (Section 3) under a path that is not
  committed to the repository.

Whether the model endpoint is reachable and the credential is accepted in your
environment is assumed to be settled already. If a run fails before the first
request, `errwise health --provider openai --model <model>` makes the same
one probe call in isolation and reports which part of the configuration was
rejected.

## 2. Hold the configuration constant

Two of the five runs differing in one flag is enough to make the whole
comparison meaningless. Pin every one of these explicitly on the command line,
even where it matches the default, so that the recorded value in `run.json` is
evidence rather than a guess:

- `--provider openai`
- `--model <model>` — the model to measure with. Use the same model in all five
  runs and the same model again in any campaign you will compare this one to; a
  different model is a different measurement.
- `--scope error-handling` (the stable default; do not use `all` here)
- `--include 'src/**/*.rs'` for a source-only corpus, or the include the
  previous campaign used. Never leave it at the default if a previous campaign
  used something narrower: a different include is a different corpus and the
  results are not comparable.
- `--runs 1`. This is the point of the campaign. Five separate invocations of
  one run each, not one invocation with `--runs 5`. See Section 4.
- `--max-steps 50`
- `--fail-on P0,P1` (the default, but pin it)
- Do **not** pass `--temperature`. A reasoning model is not sampled, and the
  provider may reject the parameter. If the model should not spend output tokens
  on reasoning at all, `--no-reasoning` exists, but that is a configuration
  change: use it in all five runs or in none.
- Pin the reasoning effort explicitly (`ERRWISE_REASONING_EFFORT` on OpenAI,
  `ERRWISE_REASONING_EFFORT_OPENROUTER` on OpenRouter, see the README). It
  decides whether a tool call is possible at all on the newer OpenAI models, it
  is recorded in `run.json`, and an unset value silently means the provider's
  default — on OpenRouter usually `medium`, which is a different configuration
  from the one you think you pinned, and not one to compare against a run at
  `high`.
- Do not pass `--baseline` or `--baseline-aware`. A baseline changes which
  findings may block, which is precisely the quantity being measured.

## 3. The five runs

Five invocations, one per run, each into its own directory. Run them in parallel
if the machine and the provider allow it; run sequentially the total wall time
is roughly five times the per-run time, so budget for that.

```sh
REPO="$PWD"
CAMPAIGN="/tmp/errwise-campaigns/$(date +%Y%m%d)-campaign1"
REVISION="$(git rev-parse HEAD)"
mkdir -p "$CAMPAIGN"

set +e
for i in 1 2 3 4 5; do
  out="$CAMPAIGN/run-$i"
  mkdir -p "$out"
  errwise review repo \
    --repo "$REPO" \
    --provider openai \
    --model <model> \
    --scope error-handling \
    --include 'src/**/*.rs' \
    --runs 1 \
    --max-steps 50 \
    --fail-on P0,P1 \
    --output "$out" > "$out/run.log" 2>&1
  echo "run $i exit code: $?"
  test "$(git rev-parse HEAD)" = "$REVISION" || echo "revision moved, campaign void"
done
```

Notes on this loop:

- **Exit code 1 is success.** It means "completed, at least one blocking
  finding". Exit code 2 means a technical or validation failure. Never treat 1
  as an error, and never let a non-zero exit code abort the loop — hence the
  `set +e`, so that one bad run does not stop the other four.
- Write stdout and stderr to a per-run `run.log`. The live round-by-round
  progress lines are the only way to see what a run is doing while it runs.
- Put the campaign directory outside the working tree. The artifacts are large
  and must never end up in a commit.

## 4. Why not one invocation with `--runs 5`

It is tempting, and it is wrong for this purpose. A single invocation with
`--runs 5` runs its own internal loop, merges the findings through
deduplication, and writes `findings.union.json` plus `dedup-report.json`. The
individual observations survive under `run-N/`, but the union has already been
collapsed and the merged result is a different object from five independent
reviews. The stability measure needs the five unmerged blocking sets. Keep
`--runs 1` and let the five directories be the repetition.

If an evaluation ever does need the merged view, run the deduplication
afterwards over the saved raw findings rather than during the campaign.

## 5. What must be on disk afterwards

Per run directory, all of these are produced by the command above and all of
them are wanted:

- `run.json` — status, model, sampling, endpoint, scope, and the policy, schema
  and prompt hashes. This is the prove-the-configuration-was-identical file.
  Keep it.
- `findings.raw.json` — validated observations, without priorities. Keep it:
  priorities are computed deterministically afterwards, so this file plus a
  policy version is enough to re-derive the blocked set without paying for
  another review.
- `findings.scored.json` — priorities, matched rules, explanations. This is
  what the evaluation reads directly.
- `findings.jsonl` — the same, one finding per line, convenient for scripting.
- `coverage.json` — which files were reviewed and which were skipped, and why.
  Keep it: a file that was skipped is a candidate explanation for a finding
  that "disappeared" between campaigns.
- `results.sarif` — keep only if the consumer needs code scanning.
- `review.md` — the human-readable review. Useful as an appendix, not as data.
- `run.log` — the progress log written by the loop above.
- `units/unit-NNN/status.json` and `units/unit-NNN/rounds.jsonl` — per-unit
  status and the round-by-round trace, including rejected submissions and
  provider errors. These are how a missing finding is diagnosed later, so do not
  delete them even though they are bulky.

And once per campaign, not per run, a small `provenance.json` at the campaign
root recording what the five runs were supposed to be identical in: the
revision, model, provider, scope, include, run count, step budget and `fail_on`
set, the start time, and the SHA-256 of the scope's prompt file
(`prompts/review-<scope>.md`), `schemas/findings.schema.json` and
`policies/default.yaml` from the checkout that produced the binary.

The three hashes are the ones that decide whether two campaigns are comparable.
Compare them against the `policy_version` and prompt hash inside each `run.json`.
If they differ between campaigns, say so in the report instead of comparing the
numbers.

Also copy the `repo_tree` field out of the five `run.json` files. It is a SHA-256
over exactly the reviewed bytes, in review order, so five identical values mean
the five runs really did review the same content.

Do not use `input_fingerprint` for this check. It hashes the findings together
with the policy and the schema, so two runs over one frozen corpus produce
different values whenever they report different findings — and that difference
is the quantity the campaign measures, not a configuration mistake.

## 6. Completeness check before reporting

The campaign is only evaluable if all five runs completed. Check, and state the
result: every run has a `run.json` with `status=ok`, the same unit count, and the
same `repo_tree`. A run with another status, or without a `run.json` at
all, is a missing data point. Say so explicitly rather than silently evaluating
four runs as if they were five. The `run.log` of the failed run and its
`units/unit-NNN/status.json` say what happened.

## 7. Cost and time

For a source-only corpus of roughly twenty to thirty files and five review
units, one run is on the order of two million prompt tokens and a few hundred
thousand output tokens. Reasoning tokens are billed as output tokens.

Measure this rather than assuming it: after the first run, `run.json` holds the
per-call token counts and the provider-reported cost, and the first run is
enough to budget the remaining four. Prices and cache behaviour change, so a
figure older than the model it was measured on is worse than no figure at all.

Budget the wall time as well. A single run over five units takes tens of
minutes; running the five in parallel costs the same money and much less time,
if the machine has the capacity.

## 8. Evaluation

The campaign directory holds five `findings.scored.json` files. The evaluation
answers, for the blocking set only:

- how many blocking findings each run reported,
- how many distinct blocking anchors the five runs produced together,
- how many of those appeared in one run only, and how many in three or more of
  the five,
- the size of the union that a three-run gate would see, over all permutations,
- whether the gate ever failed to fire,
- and, for anchors seen by two or more runs, whether the priority or the
  blocking status ever differed between runs.

`experiments/analyze_blocking_stability.py` in this repository computes all of
it from the run directories:

```sh
python3 experiments/analyze_blocking_stability.py "$CAMPAIGN"/run-* \
  --label <label> --json "$CAMPAIGN/blocking-stability.json"
```

Report at minimum: the per-run blocking counts, the anchor union, the frequency
distribution, the number of anchors in three or more runs, and the campaign
cost. Those five numbers are what a decision needs.

Two warnings when you write the report:

- **A stable list is not a correct list.** If the same anchor recurs in four of
  five runs, that says the review is reproducible, not that the defect is real.
  Keep the two claims apart.
- **Stability scales with the number of anchors.** Ten anchors will show less
  overlap than twenty. Never present an overlap improvement as a quality
  improvement without mentioning how many anchors were involved.

## 9. What not to do

- Do not review a moving revision, and do not mix revisions inside one campaign.
- Do not change the include between runs, or between campaigns that will be
  compared.
- Do not use `--runs 5` for the campaign.
- Do not pass `--baseline` or `--baseline-aware` during a stability campaign.
- Do not delete `run.log`, `run.json`, `coverage.json` or the `units/`
  directories to save space before the evaluation is finished. A finding that
  appears or disappears is diagnosed from exactly those files.
- Do not re-run an incomplete campaign into the same directories. Either keep the
  missing run as missing and say so, or start a fresh campaign directory.
- Do not commit the campaign artifacts into the repository. They belong in a CI
  artifact, an upload, or a directory outside the working tree. Only the small
  summary JSON — the analysis output, not the raw review data — is worth keeping
  under version control.
- Do not read a non-zero exit code as a failure. `1` is a blocked merge, and in a
  stability campaign a mix of `0` and `1` across runs is itself a finding worth
  reporting.
