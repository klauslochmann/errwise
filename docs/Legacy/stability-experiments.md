# Errwise stability experiments

> **Policy era.** Written while findings carried a `P0`–`P3` priority from the
> built-in policy. The policy, the submission's `facts` and the `score`
> subcommand were later removed: the model reports a rule id, a location,
> evidence and a message, and the project's rule file decides what blocks.
> The mechanism and the measurements below are otherwise unchanged; where they
> name a priority or a policy rule, read it as history.


Empirical results behind the claim *"Findings can vary. Priorities don't."*

All runs reviewed `/home/lochmann/thegan` at a frozen `repo_head`, model
`deepseek/deepseek-v4.1-flash`, served by a single pinned upstream (`cohere`,
`provider.only` + `allow_fallbacks: false`), `temperature 0.0`,
`max_unit_chars 200000`, `context_lines 30`. Environment: Linux 6.12.118
x86_64, rustc 1.100.0, Python 3.13.5.

> **Historical note.** These runs were made while errwise still sent a
> completion cap (`max_output_tokens 65536`). Errwise no longer sends one: the
> provider default applies. The results below are unaffected — the cap was never
> reached — but a rerun today would carry no `max_output_tokens` in `run.json`.

> **Sampling caveat (Ergo runs only).** The temperature above was in effect for
> these DeepSeek runs: the `cohere` endpoint advertises `temperature`, and the
> request carried the value. The later `amazon/ergo-1.0` runs were pinned to
> `amazon-bedrock/global`, whose endpoints do **not** advertise `temperature`.
> The parameter therefore cannot have taken effect there, and the request was
> still accepted: with `require_parameters` off it returned `200`, while the
> same request with `require_parameters` on returned `404` — the endpoint
> rejects the parameter when it is asked to honour it. What the endpoint does
> with an unsupported parameter when it is not asked to honour it is not
> observable from the response, so the `0.0` those runs recorded was not a
> measured value; the honest record is that it was not measurable. The runs
> before `43b2882` recorded an assumed default rather than a measured one; the
> fix makes `run.json` record `null` in that case. The Ergo
> numbers below are therefore a comparison of *prompt and policy* behaviour and
> must not be read as evidence about sampling. The two Ergo attempts were in
> fact not identical calls: the model reasoned again (30,945 vs 1,601
> completion tokens) and still arrived at a character-identical wrong payload
> without re-reading the line — a prompt defect, not a sampling one.

The analyzer and the driver script are committed under `experiments/`; the
working copies used for the runs live in `/home/lochmann/errwise-experiments/`.
Raw run directories are not committed here.

## Evaluation method

`analyze_stability.py` separates the three places instability can come from:

1. **Detection** — does the finding appear at all (anchor presence, pairwise
   Jaccard over the anchor space).
2. **Category** — which EH id the finding gets (Fleiss' kappa over EH ids).
3. **Facts** — the eight facts behind the priority (per-field agreement).

Findings are grouped into *anchors*: two findings belong to the same anchor
when they share a path and their line ranges overlap. Across runs, start lines
drift, so an additional tolerance of 5 lines (`LINE_TOLERANCE`) merges anchors
that refer to the same defect.

> **Correction (v2).** In the first pass the 5-line tolerance was also applied
> *within a single run*. On multi-run output that fused a low-priority finding
> into an adjacent high-priority one and reported a priority that no run had
> actually produced. Anchors are now overlap-only inside a run; the tolerance
> applies only between runs (`union_keys`). The analyzer also reads costs,
> upstream metadata and the observed model from the inner `run-N/` directories,
> which is where they live for multi-run reviews.

## Experiment A — single-run regression check

Five independent single reviews (`ERRWISE_RUNS=1`), to prove that the logging /
sampling commit did not change single-run behaviour.

| | v1 | v2 |
|---|---|---|
| anchors total / in all 5 | 50 / 8 | 51 / 8 |
| findings per run | 21, 27, 23, 24, 23 | same |
| mean pairwise Jaccard | 0.384 | 0.379 |
| Fleiss' kappa | 1.000 | 1.000 |
| unstable priorities | 0 | 0 |
| cost | 1,901,357 tok / $0.34059 | same |

No regression. Identical work and identical bill as the single-run baseline
(1,901,853 tok / $0.34092). Serving upstream pinned 30/30, zero truncations.

Baseline (same code, original single reviews): 55/9 anchors, mean Jaccard 0.398,
kappa 1.000, 0 unstable priorities, 1,901,853 tok / $0.34092.
(The v2 re-run over the same baseline directories: 56/9 anchors, Jaccard 0.405,
kappa 1.000, 0 unstable priorities — the +1 anchor is the same overlap-vs-gap
correction, it changes no priority.)

## Experiment B — multi-run union + LLM dedup

Five invocations of `--runs 3 --dedup llm` (15 reviews in total), unioned and
deduped by identity. ~99 minutes wall clock.

| | v1 | v2 (corrected analyzer) |
|---|---|---|
| anchors total | 61 | 63 |
| in all 5 runs | 20 | 21 |
| findings per run | 41, 34, 44, 40, 43 | same |
| mean pairwise Jaccard | 0.586 | 0.591 |
| Fleiss' kappa | 0.880 | 0.918 |
| **unstable priorities** | **2 / 20** | **1 / 21** |
| cost | (not read) | 6,221,257 tok / **$1.24662** |

Result: multi-run union roughly +53% mean Jaccard over experiment A
(0.591 vs 0.379) and raises the number of anchors seen by every invocation
(21 vs 8). The product claim holds for 20 of 21 anchors after the correction.

### The two priority shifts reported in v1

* **`src/cost.rs:112` — measurement artifact, now gone.** The v1 analyzer
  merged the findings at `112-116` (P2, `eh-r99`) and `120-158` (P1, `eh-r03`)
  inside one run — a gap of 4 lines, within tolerance — and took the most
  severe priority of the cluster, inventing a P1 no run had emitted. Over the 15
  inner reviews the decisive fact `observability=neither` is present in 5/5 and
  every union result is P2. With overlap-only clustering the anchor is stable.

* **`src/telegram.rs:773` — real, and *not* caused by the merge.** The anchor is
  labelled EH02 in runs 1 and 5 (→ P1 via `eh-r03`) and EH01 in runs 2–4
  (→ P2). `eh-r03` fires only for `pattern_id: [EH02, EH04, EH10]`; its
  decisive fact `observability=neither` is again present in 5/5. The
  instability comes from EH01↔EH02 drift in the model output combined with a
  pattern-gated policy rule, not from the majority merge.

### What this says about the merge policy

The majority rule (`src/review/multi.rs`, `merge_facts`) already picks the
plurality and only falls back to `unknown` on an exact tie; a 2:1 vote wins
today. Over the 15 inner reviews there are 76 field-level ties in 85 multi-run
clusters, and neither of the reported shifts was caused by one. So the
conservative "tie → unknown" rule is not what drives the observed instability,
and "any-run-wins" would only trade conservatism for a higher P1 share without
addressing the cause.

### LLM dedup statistics (per invocation)

| invocation | candidates | calls | same | different | unsure | merged away | clusters | cache hits |
|---|---|---|---|---|---|---|---|---|
| run-1 | 113 | 3 | 45 | 68 | 0 | 35 | 41 | 0 |
| run-2 | 117 | 3 | 45 | 72 | 0 | 33 | 34 | 0 |
| run-3 | 126 | 4 | 47 | 79 | 0 | 36 | 44 | 0 |
| run-4 | 139 | 4 | 48 | 91 | 0 | 36 | 40 | 0 |
| run-5 | 156 | 4 | 50 | 106 | 0 | 36 | 43 | 0 |

Adjudication is cheap next to the review calls: 18 dedup calls / $0.06676 vs
91 review calls / $1.17986. `unsure` is 0 throughout.

## Open consequences

* **Policy (rule `eh-r03`).** The remaining priority shift comes from a
  pattern-gated rule plus EH01↔EH02 drift. Options: make `eh-r03` independent of
  the pattern id, include EH01, or sharpen the EH01/EH02 boundary in the prompt.
* **Global dedup across unit boundaries** — dedup currently operates per
  invocation.
* **Golden set.** Build a regression set from the ~63 anchor candidates and
  calibrate the P1 threshold.
