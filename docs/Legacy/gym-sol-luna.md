# Errwise gym: gpt-6-sol and gpt-6-luna on the bundled corpus

> **Policy era.** Written while findings carried a `P0`–`P3` priority from the
> built-in policy. The policy, the submission's `facts` and the `score`
> subcommand were later removed: the model reports a rule id, a location,
> evidence and a message, and the project's rule file decides what blocks.
> The mechanism and the measurements below are otherwise unchanged; where they
> name a priority or a policy rule, read it as history.


> **Historical.** These runs were taken on the loop errwise used to own. The loop
> is Thegan's now (see [review-engine.md](review-engine.md)); the tool names, the
> round counters and the summary fields below are the ones that existed then. The
> numbers stand as measurements.

One gym run per model, on the same frozen corpus, with the model as the only
difference. This is the first measurement the gym was built for: not "which
findings are stable across runs" (that is the campaign work) but "which findings
are real, and which real defects are missed" — against labels.

It is also the first run that exercised OpenRouter with a pinned reasoning
effort, and the first that failed for a reason that had nothing to do with the
model. Both of those are recorded below, because a result is only as good as the
conditions it was produced under.

## 1. Summary

**Measured on the pre-hardening corpus and metric (2026-12-07).** This document
records the run that prompted the gym hardening: the corpus then had 47 EH
defects and 19 EH twins, and precision divided only by findings that overlapped
a known case. Both changed the next day — `src/errors.rs` added 60 cases with
multi-line, cross-function, cross-file and previously uncovered patterns, and
findings on code no case labels count against precision. The artifact directories are
unchanged. Re-scoring them with the current binary on the old corpus gives
precision 0.974 (sol) and 0.975 (luna), because their four and five unscored
findings sit on the reliability cases the error-handling scope does not grade,
not on unlabelled code. A genuine re-run against the new corpus scores 78
defects and 52 twins. Do not compare a new run against the numbers below
without also changing the corpus and the formula.

That re-run has since happened, and it is written up in
[gym.md](gym.md#second-measurement-the-hardened-corpus-2026-12-08). On the
hardened corpus the ordering reverses: `gpt-6-sol` leads by nine defect cases
where it trails by one below. Read the two documents together — the earlier
"luna is slightly ahead" reading does not survive the second run, and the second
run is one sample as well.


| | `openai/gpt-6-sol` | `openai/gpt-6-luna` |
|---|---|---|
| Findings | 42 | 44 |
| Findings on seeded defects | 38 | 39 |
| Findings on benign cases | 0 | 0 |
| Findings outside known cases | 4 | 5 |
| Defect cases found | 40 of 47 | 41 of 47 |
| Benign cases left alone | 19 of 19 | 19 of 19 |
| Precision | 1.000 | 1.000 |
| Recall | 0.851 | 0.872 |
| F1 | 0.920 | 0.932 |
| Pattern agreement | 36 of 47 | 36 of 47 |
| Cost | $0.0896 | $0.0081 |
| Duration | 61.2 s | 71.7 s |
| Prompt tokens | 43,586 | 43,586 |
| Completion tokens | 7,908 | 13,032 |
| Reasoning tokens | 1,124 | 5,396 |
| Rounds | 8 | 8 |
| Exit code | 1 (blocking findings present) | 1 |

The two models agree on the destination: both leave every benign twin alone and
both find about 85% of the seeded defects. They differ in how they get there —
13,032 completion tokens against 7,908 for the same 8 rounds, at 11 times the
cost for 1.7 points of recall.

**This does not rank the models.** One run is one sample, the corpus is
synthetic, and `gpt-6-luna` found one defect more than `gpt-6-sol` while missing
one that `gpt-6-sol` found. Read the sections below as a description of what two
runs produced, not as a comparison that would survive repetition.

## 2. Configuration

Identical for both runs except the model:

```sh
export ERRWISE_REASONING_EFFORT_OPENROUTER=high
errwise gym run \
  --repo-dir .errwise-gym/repo \
  --output  ~/errwise-experiments/gym-<name>-20261207 \
  --scope error-handling \
  --provider openrouter \
  --provider-slug openai \
  --model openai/gpt-6-sol \
  --runs 1 --max-steps 50
```

- Scope `error-handling`: policy `error-handling` v0.1.0, prompt
  `error-handling-v1`.
- **No `--temperature`**, and that is deliberate, not an omission. Every
  `gpt-6-sol` endpoint omits `temperature` and `parallel_tool_calls` from its
  advertised parameters, so a request carrying either is refused by the router —
  see section 7.
- `--provider-slug openai` pins the upstream. At the time of these runs that pin
  was also the only way through the parameter filter, because pinning a single
  upstream switches the filter off. The runs therefore predate the fix that made
  the pin unnecessary (section 7), and the pin stays in the recorded
  configuration either way.
- Effort `high` on both sides.

Reviewer build: `errwise 0.2.0`, the commit that introduced reasoning effort on
the OpenRouter path, with the parameter-filter fix not yet in it.

## 3. Completeness

Both runs: `status=ok`, one unit, no repairs, no protocol retries.

- 7 source files reviewed (`src/api.rs`, `src/config_loader.rs`,
  `src/http_gateway.rs`, `src/parse_utils.rs`, `src/reliability.rs`,
  `src/store.rs`, `src/worker.rs`).
- 2 files skipped as "not included": `cases.json` and `policy.yaml` — the answer
  key and the policy, both deliberately outside the reviewed set.
- Fixture repository HEAD `283a1c37a65c04b04c5f1c44557684cd20c33bca`.
- `repo_tree` `sha256:e97d411f9a8ae2ea3bffaf491bb5857d018ba96ea53059a758e1a1e72549b5c8`,
  **identical for both runs**, so they reviewed the same bytes in the same
  order. This is the field that belongs in a "same content" check; see the
  runbook correction in section 8.
- Prompt tokens identical at 43,586, which is the second witness that the input
  was the same size for both.

## 4. What each model missed

8 distinct defects were missed in total, 5 by both.

Missed by both:

- `http-retry-status` (`src/http_gateway.rs:59-64`, expected EH09)
- `http-download-status` (`src/http_gateway.rs:78-78`, expected EH06)
- `http-cleanup-ignored` (`src/http_gateway.rs:101-101`, expected EH01)
- `api-encode-panic` (`src/api.rs:78-78`, expected EH07)
- `parse-clock-epoch` (`src/parse_utils.rs:39-39`, expected EH03)

Missed by `gpt-6-sol` only:

- `cfg-audit-ignored` (`src/config_loader.rs:29-29`, expected EH01)
- `db-optional-erases` (`src/store.rs:97-98`, expected EH12)

Missed by `gpt-6-luna` only:

- `db-find-none` (`src/store.rs:88-89`, expected EH03)

Three of the eight sit in one file, in three different functions
(`fetch_with_retry`, `download`, `upload_archive`), so this is not eight
independent failures: both models read `http_gateway.rs` and report six findings
in it, just none at `59-64`, `78` or `101`. Five of the eight are expected
EH01/EH03/EH07 — ignored results, silent wrong defaults, panics on a recoverable
path — which is where the difference between "the error is swallowed" and "the
error is visible but handled wrong" decides the classification.

## 5. Where the two disagree

The disagreement is small and cuts both ways.

- `gpt-6-sol` caught `db-find-none`, `gpt-6-luna` missed it; `gpt-6-luna` caught
  `db-optional-erases`, `gpt-6-sol` missed it. Both are in `src/store.rs` and
  both are ways a database failure stops being visible to the caller, but they
  are different patterns: `db-find-none` (EH03, silent wrong default) turns a
  failure into a not-found, `db-optional-erases` (EH12, error erasure) turns it
  into a successful `None` inside a helper. Each model found one of the two, and
  neither found both.
- The pattern agreement is the same 36 of 47 for both, and both classify the
  same three sites as EH03 when the answer key says EH02: `cfg-allowlist-read`
  (`src/config_loader.rs:42`), `http-empty-on-error` (`src/http_gateway.rs:73`)
  and `db-list-read-empty` (`src/store.rs:75`) are all "the failure becomes an
  empty result" graded as a silent wrong default rather than a swallowed error.
  That is one systematic disagreement about the boundary between EH02 and EH03,
  not three independent mistakes, and it costs both models the same amount. Both
  also over-report on those files — `http-empty-on-error`'s whole file carries
  six findings per model against eleven labelled cases — so the agreement figure
  understates how much the two behave alike.
- `gpt-6-luna` additionally graded `work-process-lost` (`src/worker.rs:31`,
  expected EH01) as EH02, and both graded `api-signature-ignored`
  (`src/api.rs:50`, expected EH02) as EH01.
- Priorities differ. `gpt-6-sol` reports 1 P0, 3 P1, 38 P2; `gpt-6-luna` 2 P0,
  3 P1, 39 P2. Both converge on the same P0 site — the discarded return value of
  a signature verification at `src/api.rs:50` — but `gpt-6-luna` also makes the
  silently dropped malformed records at `src/parse_utils.rs:17-20` a P0, where
  `gpt-6-sol` has the same defect at P1.
- The findings on that P0 site are the clearest illustration of what a range
  means. `gpt-6-sol` cites `50-51`, `gpt-6-luna` cites `50-54` — the same defect,
  the same severity, a different span. A comparison built on line numbers alone
  would call those two different anchors; a comparison built on the case they
  overlap calls them the same finding. The gym matches on overlap for exactly
  this reason.

## 6. Cost and token use

`gpt-6-sol` costs $2/M input and $10/M output; `gpt-6-luna` $0.10/M and $0.50/M.
That is a 20x price difference, and the measured cost ratio is 11x — the smaller
model's price advantage is partly spent on output.

The output token counts are where the two differ most: 7,908 against 13,032 for
the same work. `gpt-6-luna` is more verbose on both fronts:

- It reasons more. 5,396 reasoning tokens against 1,124 — and it reasons
  *throughout* the run, not only at the end: 197 reasoning tokens on round 2,
  9 on round 4, 12 on round 5, then 5,178 in the final submission round.
  `gpt-6-sol` reports none until round 8, where it reports 1,124.
- It spends output on the exploratory rounds too. Both models do seven
  `read_file` rounds and one submission round; in `gpt-6-sol` those first seven
  cost 30-32 completion tokens each, while in `gpt-6-luna` round 2 costs 230,
  round 4 costs 43 and round 5 costs 46. Round 2 alone is the 197 reasoning
  tokens above plus the tool call.
- It writes more prose. Its finding messages average 121 characters against 93,
  over 44 findings rather than 42.

Cache use differs in the other direction: of 43,586 prompt tokens, `gpt-6-sol`
had 42,578 served from cache and wrote 0 new cache entries, while `gpt-6-luna`
read 33,421 from cache and wrote 9,157. That is a property of how the two
endpoints are billed and routed, not of the models' behaviour, and it is part of
why the cost ratio (11x) is smaller than the price ratio (20x).

The wall-clock difference goes the other way from what the token count suggests:
61.2 s for `gpt-6-sol`, 71.7 s for `gpt-6-luna`, so the cheaper model is also
the slower one, by 17%.

## 7. The runs almost did not happen

The first attempt at both runs died before any model saw a request:

```
404 No endpoints found that can handle the requested parameters
```

That is OpenRouter refusing the pool, not a bad model name. An errwise request
carries `provider.require_parameters: true`, which tells the router to keep only
endpoints that advertise every parameter in the request. No `gpt-6-sol` endpoint
advertises `temperature` or `parallel_tool_calls`, and errwise always sends the
latter, so every endpoint was filtered out. The message names nothing that could
be removed, and the run failed with a 404 that looked like a typo.

The workaround in these runs was `--provider-slug openai`, because pinning an
upstream already switched the filter off. It worked, but only by knowing that
side effect.

A live probe of the model's five endpoints returned all of them advertising
`[include_reasoning, max_tokens, reasoning, reasoning_effort, response_format,
seed, structured_outputs, tool_choice, tools, verbosity]` — the Azure endpoint
with `max_completion_tokens` in place of `max_tokens`. The reasoning parameters
are there; `temperature` and `parallel_tool_calls` are not, in any of the five.
Dropping either of the two parameters alone still returned 404; dropping both, or
turning the filter off, returned 200. That is the same 200-vs-404 asymmetry
already recorded in `docs/stability-experiments.md` for a Bedrock endpoint.

The client now treats that refusal as what it is: a routing refusal, retried
once without the filter, but only when the response says so — a 404 for a
misspelled model is not retried. The `--provider-slug openai` workaround is
therefore no longer needed to reach these models. These two runs predate that
fix and used the workaround.

Note what this means for the comparison: the two models were reached through a
pinned upstream chosen by name, so the run measured one deployment of each model,
not the model's breadth. The pin is recorded in `run.json` as `provider_slug:
openai` and `serving_provider: OpenAI` in every round.

## 8. Two corrections this work produced

**The reasoning token claim in the campaign report is wrong for these models.**
`docs/campaign-javascript-service-corpus.md` states that reasoning tokens are 0
for both models and that the production endpoint does not report them, so whether
either model reasoned cannot be shown from the artifacts. These runs show the
opposite: reasoning tokens are reported, 1,124 for `gpt-6-sol` and 5,396 for
`gpt-6-luna`, read from
`usage.completion_tokens_details.reasoning_tokens`, which errwise records per
round in `rounds.jsonl`. The campaign's statement is left as it stands, since
changing it would mean re-deriving it from that campaign's artifacts rather than
from these; the two campaigns should not be quietly merged into one claim.

**The `input_fingerprint` correction (already made).** The runbook prescribed
`input_fingerprint` as the "same content reviewed" check; that field hashes the
reported findings together with the policy and schema, so it differs whenever the
reported set differs — which is the thing a stability campaign is measuring. The
check that belongs there is `repo_tree`, a SHA-256 over exactly the reviewed
bytes in review order. The runbook now says so. This run is the simpler case: the
two models' `repo_tree` values are identical, and their `input_fingerprint`
values are not, which is what the corrected runbook predicts.

## 9. Caveats

In order of importance.

- **One run per model.** The gym's own guidance is to use `--runs 3` and repeat
  campaigns before drawing a conclusion. A single run cannot separate a model
  difference from run-to-run variance, and the earlier campaign work showed
  large within-model variance. Everything in section 5 could be noise.
- **A synthetic corpus with visible labels.** The defects carry comments that
  make them findable, and precision 1.000 here is not a precision claim for real
  code. Twenty-five deliberately benign twins is a small false-positive sample;
  a difference of one would not be meaningful even with repeated runs.
- **"0 wrongly flagged" is narrower than it reads.** The scope grades only the
  47 defects and 19 twins of the error-handling vocabulary. Five findings land
  on the reliability half of the fixture, which this scope does not grade at
  all, so they are reported as "outside known cases" and neither help nor hurt
  the score. That is not a spare slot: `gpt-6-luna`'s extra finding at
  `src/reliability.rs:129-129` overlaps the benign twin `rel-cache-lock`, and
  under scope `all` it would count against it. The surface is visible here only
  because the unscored findings are printed with their line ranges. A campaign
  that reads only the headline metrics would miss it.
- **`gpt-6-luna` reaches this score with more output, not fewer errors.** It
  found one defect more and missed one `gpt-6-sol` found, at 65% more completion
  tokens. Whether that trade is worth 11 times the cost is not a question this
  run answers.
- **Both models fail the same way where they fail.** Five of eight misses are
  shared, and the shared part is concentrated: one file, and one EH02/EH03
  boundary. A pattern-level fix would move both models at once, and this run
  cannot tell which of the two benefits more.

## 10. Artifacts

Outside the repository, not committed:

- `~/errwise-experiments/gym-sol-20261207/` and `gym-luna-20261207/` — per run:
  `run.json`, `gym.json` (scored), `gym.md` (report), `coverage.json`,
  `findings.scored.json`, `findings.raw.json`, `results.sarif`,
  `units/unit-001/rounds.jsonl` (per-round tokens, cost, provider and reads).
- `~/errwise-experiments/gym-20261207.log` — both runs, in order, with start and
  exit timestamps.
- `~/errwise-experiments/run-gym.sh` — the exact command pair.

Numbers in this document were read from those artifacts, not from the
conversation that produced them.
