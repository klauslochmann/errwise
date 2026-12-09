# Errwise reliability campaigns: two models on one JavaScript corpus

> **Policy era.** Written while findings carried a `P0`–`P3` priority from the
> built-in policy. The policy, the submission's `facts` and the `score`
> subcommand were later removed: the model reports a rule id, a location,
> evidence and a message, and the project's rule file decides what blocks.
> The mechanism and the measurements below are otherwise unchanged; where they
> name a priority or a policy rule, read it as history.


Two campaigns of five independent reviews each, on one frozen revision, following the
reliability runbook. gpt-6-sol and gpt-6-luna are the only difference. All repository, file,
company and host names are removed.

## 1. Summary

| Question | `gpt-6-sol` | `gpt-6-luna` |
|---|---|---|
| Did all five runs complete? | 5/5 ok, 38/38 units | 5/5 ok, 38/38 units |
| Does the gate fire? | 5/5 runs, 10/10 three-run permutations | 4/5 runs, 10/10 permutations (one run exited 0) |
| Blocking findings per run | 26 to 34 | 0 to 5 |
| Distinct blocking anchors | 42 | 11 |
| Blocking anchors in 3+ of 5 runs | 31 (74%) | 0 |
| Within-model run-to-run Jaccard (blocking) | 0.63 | 0.01 |

**Between the two models:** Jaccard of the anchor unions is 0.13 (all) and 0.18 (blocking),
while the file-level overlap is 0.95 — they look at the same files and disagree about the
lines. gpt-6-sol reports far more and its list is mostly reproducible; gpt-6-luna's blocking
set is 10 singletons out of 11 anchors, so it disagrees with itself about which sites block.

This does not rank the models. gpt-6-sol's lead in anchor count is largely one detector
firing often: 145 of its 147 blocking observations are a single pattern, while
gpt-6-luna's 12 are spread over four. Whether either list is *correct* was not measured.
What the artifacts do support is narrower: gpt-6-sol's blocking set is usable as a gate at
one run, gpt-6-luna's is not — one of its five runs found nothing blocking and exited 0.

## 2. Corpus

| Metric | Value |
|---|---|
| Source repositories | 41 |
| JavaScript files (tracked, no `node_modules`) | 184 |
| Total lines / size | 35,466 / about 1.76 MB |
| Median file length | 146 lines (max 1,597) |
| Application files | 93 files, 23,363 lines |
| Test files | 91 files, 12,103 lines |
| Files byte-identical to another file | 21 (163 distinct contents) |

Error-handling constructs (regex count, indicative): `try {` 268, `catch` 319, `finally` 60,
`throw` 310, `.catch(` 38, `async` 665, `await` 884.

The corpus is one frozen git commit; both campaigns used the same commit.

## 3. Configuration (identical except the model)

Scope `error-handling`, include `**/*.js`, 5 separate invocations with `--runs 1`,
`--max-steps 50`, `--fail-on P0,P1`, no temperature, no baseline, reasoning effort `high`
requested as `reasoning_effort` (`ERRWISE_REASONING_EFFORT`). 38 review units per run.
Prompt, schema and policy hashes are in each campaign's `provenance.json`.

## 4. Completeness

Both campaigns: 5/5 `status=ok`, 38/38 units ok, 184 files reviewed, 0 skipped.

- `input_fingerprint` differs between all runs in both campaigns, and that is expected: it
  hashes the reported findings together with the policy and the schema, so two campaigns
  measuring how the reported set varies will always see different values. The check that
  belongs here is `repo_tree`, a SHA-256 over exactly the reviewed bytes in review order:
  identical in all five runs of each campaign, so both campaigns reviewed the same content.
  Corpus commit, file count (184) and unit count (38) agree. The runbook prescribed
  `input_fingerprint` for this check and has been corrected.
- Reasoning tokens are 0 for both models. The production endpoint does not report them,
  so whether either model reasoned cannot be shown from the artifacts.
- gpt-6-sol: run 1 came from a first attempt; runs 2-5 of that attempt failed on an expired
  access token and are kept aside, unused. Runs 2-5 were repeated with a new token. gpt-6-luna:
  all five runs in parallel with one token.

## 5. gpt-6-sol results

| Run | Total | P0 | P1 | P2 | Blocking | Duration |
|---|---|---|---|---|---|---|
| 1 | 142 | 1 | 28 | 113 | 29 | 604 s |
| 2 | 136 | 1 | 29 | 106 | 30 | 628 s |
| 3 | 134 | 0 | 28 | 106 | 28 | 647 s |
| 4 | 135 | 1 | 33 | 101 | 34 | 610 s |
| 5 | 133 | 0 | 26 | 107 | 26 | 643 s |

Cost per run: 2.00 to 2.30 M prompt tokens, 61 to 64 k completion tokens.

Blocking stability: 42 distinct anchors; seen in 1/2/3/4/5 runs: 6/5/7/10/14; 31 anchors
(74%) in 3 or more runs. A three-run gate sees 37 to 41 anchors (median 39.5) and blocks in
10/10 permutations. On the 36 anchors seen by two or more runs, priority differed once and
blocking status never.

Pattern mix (avg per run): swallowed error 37.0, silent wrong default 27.4, error erasure
22.8, missing handler 12.2, overbroad catch 11.0, log-and-continue 9.2, others 16.4. Of 147
blocking observations, 145 are swallowed-error. In application code there were 622
findings over five runs and in test code 58; 34 of 147 blocking observations (23%) are in
tests.

## 6. gpt-6-luna results

| Run | Total | P0 | P1 | P2 | Blocking | Exit | Duration |
|---|---|---|---|---|---|---|---|
| 1 | 23 | 1 | 0 | 22 | 1 | 1 | 406 s |
| 2 | 15 | 0 | 0 | 15 | 0 | **0** | 356 s |
| 3 | 24 | 3 | 2 | 19 | 5 | 1 | 403 s |
| 4 | 28 | 1 | 4 | 23 | 5 | 1 | 386 s |
| 5 | 18 | 0 | 1 | 17 | 1 | 1 | 347 s |

Cost per run: 1.70 to 2.03 M prompt tokens, 21 to 27 k completion tokens.

Blocking stability: 11 distinct anchors; seen in 1/2/3/4/5 runs: 10/1/0/0/0; none in 3 or
more runs. A three-run gate sees 2 to 10 anchors (median 6.5) and still blocks in 10/10
permutations, but one single run found nothing blocking.

Pattern mix (avg per run): panic on recoverable path 6.0, swallowed error 4.2, silent wrong
default 4.0, error erasure 3.2, others 4.2. The 12 blocking observations are spread over
four patterns (8 swallowed error, 2 partial write, 1 log-and-continue, 1 error erasure).

## 7. Comparison

### 7.1 Overlap of anchor unions (Jaccard)

Anchors come from `analyze_stability.py::anchors()` (same file, overlapping line ranges),
unioned over the five runs of each model. Across models, anchors are matched with that
script's `union_keys()` (same file, start line within 5). Exact-line matching is shown for
reference.

| Anchor union | `gpt-6-sol` | `gpt-6-luna` | Shared | Union | Jaccard (tolerance) | Jaccard (exact lines) |
|---|---|---|---|---|---|---|
| All priorities | 233 | 63 | 34 | 262 | **0.130** | 0.061 |
| Blocking (P0/P1) | 42 | 11 | 8 | 45 | **0.178** | 0.074 |

Within one model, mean pairwise Jaccard between its five runs: gpt-6-sol 0.55 (all) / 0.63
(blocking); gpt-6-luna 0.20 / 0.01.

### 7.2 Complementary measures

Jaccard punishes a size difference: 63 against 233 anchors cannot exceed 0.27. These
measures separate "different findings" from "fewer findings".

| Measure | All anchors | Blocking anchors |
|---|---|---|
| Overlap coefficient (shared / smaller union) | 0.54 | 0.73 |
| File-level Jaccard (files with at least one anchor) | 0.45 (35 shared of 76 and 37) | 0.23 (9 shared of 37 and 11) |
| File-level overlap coefficient | 0.95 | 0.82 |
| gpt-6-luna's union covers gpt-6-sol's stable core (anchors in 3+ runs) | 0.20 (of 112) | 0.19 (of 31) |
| Mean Jaccard of one gpt-6-sol run vs one gpt-6-luna run | 0.07 | 0.04 |

Chao1 estimate of how many anchors each model could produce in total (unseen anchors
inferred from the number seen once or twice):

| Model | All: observed / estimated | Blocking: observed / estimated | One run reveals (blocking) |
|---|---|---|---|
| `gpt-6-sol` | 233 / about 307 | 42 / about 46 | about 65% |
| `gpt-6-luna` | 63 / about 177 | 11 / about 61 | about 4% |

Reading:

- Almost all of gpt-6-luna's files are also flagged by gpt-6-sol at file level (overlap 0.95 for all
  anchors), but gpt-6-luna's anchors land on different lines or ranges, so the anchor Jaccard is low.
  The models mostly look in the same places.
- Of gpt-6-luna's blocking anchors, 73% are also found by gpt-6-sol, but gpt-6-luna finds only about a fifth of
  gpt-6-sol's stable core. gpt-6-luna is a sparse sample of what gpt-6-sol reports.
- gpt-6-sol has nearly exhausted its blocking anchors in five runs (42 of about 46). gpt-6-luna
  has not: many more blocking anchors are probably still unseen, so five runs understate
  its true variety and a single run is unreliable.

### 7.3 Further ideas, not yet done

1. **Human labelling.** Sample anchors from each category (gpt-6-sol-only, gpt-6-luna-only, both, one-run
   only) and have a developer mark real defect or false positive. This is the only way to
   turn overlap into quality: precision per model, and whether the stable core is right.
2. **Seeded defects.** Inject known swallowed-error defects into a copy of the corpus and
   measure recall per model.
3. **Agreement of pattern labels** on shared anchors (do both call it the same category,
   Cohen's kappa), since the same site can be classified differently.
4. **Cost per distinct true anchor** once labels exist, instead of cost per run.
5. **Rank-based view.** Whether each model's highest-priority anchors coincide, rather than
   whole sets.

## 8. Caveats

1. **A stable list is not a correct list.** gpt-6-sol reporting more does not make it more
   correct; some findings may be false positives, and gpt-6-luna's restraint could be
   precision. No validation was done.
2. **Stability scales with the number of anchors.** 42 versus 11 blocking anchors are not
   directly comparable as quality.
3. **Duplicate code.** 21 files are byte-identical to another file, which inflates anchor
   counts in both campaigns.
4. **Tests are in scope.** Roughly a quarter of gpt-6-sol's blocking observations are in tests.
5. **Reasoning not verifiable.** Neither endpoint reports reasoning tokens, so whether
   either model reasoned cannot be shown from the artifacts, and the two completion-token
   figures are not comparable with each other or with a model that does report them.
6. **The effort is recorded outside the artifact.** Both campaigns' `run.json` predate the
   `reasoning_effort` field, so the value they ran at is in `provenance.json` only. A
   `run.json` from a build with `ERRWISE_REASONING_EFFORT` carries it next to `temperature`,
   which is where a model comparison needs it.
7. gpt-6-sol's runs used two access tokens; gpt-6-luna's used one.
8. A naive grouping by file and start line gives a larger anchor count (61 blocking for gpt-6-sol)
   than the stability script (42), because neighbouring ranges for the same site are not
   merged. The script's figure is used throughout.

## 9. Artifacts

Outside any repository, not committed, under `/tmp/errwise-campaigns/`:

- gpt-6-sol campaign directory and gpt-6-luna campaign directory: `provenance.json`,
  `source-repos.tsv`, `run-1`..`run-5` (full per-run artifacts), `blocking-stability.json`.
- `jaccard/`: `jaccard_models.py`, `jaccard.json`, `extra_metrics.py`, `extra_metrics.json`.
- The first campaign's expired-token runs are kept in the gpt-6-sol directory, unused.
