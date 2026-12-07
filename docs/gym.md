# Errwise gym

The gym is a synthetic repository with a known answer key. It exists to answer
the one question the frozen-Thegan campaigns could not: **which findings are
real, and which real defects are missed?** A reviewer that reports only what it
can defend in writing is easy to praise and hard to measure without labels.

## What is in it

`tests/fixtures/gym/` contains nine Rust files (they are data, not compiled) and
`cases.json`:

- 83 seeded defects: 78 error-handling defects covering EH01–EH12 and five
  reliability defects covering RE13–RE16,
- 58 benign twins: documented defaults, best-effort diagnostics and cleanup,
  intentional lossy display, cache misses, a `filter_map` over a series of
  expected outcomes, a deadline, an idempotency key, explicit bounds, a retry
  budget, atomic and mutex-protected access, and similar code a conservative
  reviewer should leave alone.

`src/errors.rs` is the second generation of the corpus. The first seven files
are one-line defect shapes; it exists because a review of the older corpus
showed four things the gym could not measure: EH04, EH05, EH08 and EH11 had no
cases at all, most defects were one line, every benign twin was documented in a
comment that gave the answer away, and findings outside the answer key did not
affect precision. The new file adds multi-line and cross-function cases
(`Backoff::delay` reached through `next_attempt`, a two-file write, a helper
that drops a body field), twins that look worse than the defects next to them,
and at least two cases per previously missing pattern. `src/pipeline.rs` adds
the cross-file cases: it calls `load_profile_typed` and `record_remote_failure`
from `errors.rs`, so the verdict depends on reading both files and understanding
the callee's error contract. `errors.rs` is deliberately kept separate from the
first generation so the old cases keep their exact line ranges and the
historical artifacts stay re-scorable against the old corpus.

Every case names an exact line range, a kind, and (for defects) the pattern a
reasonable reviewer should use. The labels are intentionally not a severity
model: the policy still decides priority, and the answer key only says whether
there is a defect and what class it is.

The two vocabularies are graded separately. Each case carries a
`not_applicable` list, and a scope ignores the cases listed there: the five
reliability defects and their six twins are `not_applicable` for
`error-handling`, the 78 EH defects and 52 EH twins are `not_applicable` for
`reliability`. `all` grades everything. A finding on a case that the selected
scope does not cover is reported as unscored, exactly like a finding outside the
known cases. That keeps the counts honest: `error-handling` scores
78/52, `reliability` scores 5/6, `all` scores 83/58.

Coverage is not uniform, and the rare classes are deliberately small. EH01 has
12 cases, EH02 10, EH03 18, EH07 10 and EH10 6; the classes that had no case at
all in the first generation now have EH04 2, EH05 2, EH06 3, EH08 4, EH09 4,
EH11 3 and EH12 4. EH03 is still the largest single group, so a pooled recall
number is still dominated by it. Report per-pattern results when comparing
models; the totals are a smoke signal, not a ranking.

A raw findings file is validated against the selected scope's schema, so a
mixed raw report cannot be re-graded with a narrower scope. Grade the already
scored `findings.scored.json` instead, or use `--scope all`.

The answer key is **never** part of the review input. `gym run` prepares a
separate git repository with the fixtures, `cases.json` and `policy.yaml`, but
the review uses `include = src/**`; the answer key is outside the reviewed
scope and the model cannot read it through the review tools.

## Commands

```sh
# Create the standalone fixture repository. No API key, no network.
errwise gym prepare --repo-dir .errwise-gym/repo

# Review it and score against the answer key (costs a normal review).
export OPENROUTER_API_KEY=...
errwise gym run \
  --repo-dir .errwise-gym/repo \
  --output .errwise-gym/review \
  --scope reliability \
  --provider openrouter \
  --model deepseek/deepseek-v4.1-flash \
  --provider-slug cohere \
  --temperature 0 \
  --runs 1

# Score any previous raw or scored findings offline, no API key.
errwise gym score \
  --input .errwise-gym/review/findings.scored.json \
  --output .errwise-gym

# Multi-run gym: exact dedup only, no second model call for dedup.
errwise gym run ... --runs 3
```

`gym run` writes the normal review artifacts in `--output` plus `gym.json` and
`gym.md`. `gym run` always exits 0 when the review completes: it is a
measurement, not a CI gate. `gym score` exits 0 as well; `--fail-on` belongs to
`review` and `score`, not to the benchmark.

## Metrics

A finding matches a case when the path is identical and the line intervals
overlap. Exact line numbers are not required, so a finding at the `unwrap` of a
multi-line chain gets credit for the whole chain.

| Metric | Meaning |
|---|---|
| `true_positive_cases` | seeded defects with at least one overlapping finding |
| `false_negative_cases` | seeded defects that were missed |
| `false_positive_cases` | benign cases that were flagged |
| `true_negative_cases` | benign cases that were correctly left alone |
| `precision` | findings on seeded defects / graded findings |
| `recall` | found defect cases / all defect cases |
| `pattern agreement` | found defect cases whose finding also used the expected EH/RE pattern |

Findings fall into three groups. A finding on a seeded defect counts for
precision even when the pattern differs; `pattern agreement` is the stricter
classification metric. A finding on a case the selected scope was not asked
about is out of scope — reported, but neither rewarded nor punished, because an
`error-handling` run has no business being graded on a reliability case. A
finding that overlaps no known case at all is unknown and **counts against
precision**, so a review cannot look better just because the answer key is
incomplete. Recall is unaffected: only labelled defects are in its denominator.

This changed on 2026-12-08. Before that, precision divided only by findings on
seeded defects plus benign cases, so every unscored finding was free — including
one on code no case labels at all. The old numbers in this file are historical
records. Re-score the artifacts with the current binary before comparing them
with a new run.

## How to use this responsibly

- Treat one run as one sample. The earlier stability work showed large
  run-to-run variance; use `--runs 3` and repeat campaigns before drawing a
  conclusion about a prompt change.
- Precision and recall are measured against the bundled synthetic answer key,
  not against all real-world defects. They are not a claim about production
  code.
- The benign twins are deliberately easy to defend from their comments. A
  finding on one is a useful false-positive signal, but a model can still argue
  that the surrounding code is wrong; inspect the evidence before changing a
  prompt.
- Historical campaign results in `docs/agentic-vs-baseline.md` and
  `docs/cross-tool-baseline.md` are left unchanged. The gym is a new,
  complementary instrument, not a re-interpretation of those runs.

## First real measurement (2026-12-07)

One run, not a campaign: OpenRouter `deepseek/deepseek-v4.1-flash`, pinned to
`cohere`, temperature 0, `--runs 1`, `--scope error-handling`, 50 max steps.

```text
47 seeded defects, 19 benign cases
36 findings (35 on seeded defects, 0 on benign, 1 outside known cases)
37 found, 9 missed · 0 wrongly flagged, 19 clean
precision 1.000 · recall 0.804 · F1 0.892 · pattern agreement 34/46
cost $0.0095 · 52,477 tokens · 59 s · 0 repairs · 0 protocol retries
```

Artifact: `/tmp/errwise-gym-smoke/review/` (not committed). All 36 findings
passed `errwise validate` against the fixture repository.

After that run the corpus gained one case. The reviewer had found
`src/store.rs:97-98`: `OptionalRow::optional` erases a database error by
converting `Err` into `Ok(None)`. That was a real defect the answer key simply
had not labelled, so it became a case instead of staying "unscored". Re-scoring
the identical artifacts against the 47-defect key gives:

```text
36 findings (36 on seeded defects, 0 on benign, 0 outside known cases)
38 found, 9 missed · 0 wrongly flagged, 19 clean
precision 1.000 · recall 0.809 · F1 0.894 · pattern agreement 35/47
```

Caveats, in order of importance:

- This is a synthetic corpus with obvious, well-commented patterns. A
  precision of 1.000 here is not a precision claim for real code.
- One run is one sample. Repeat before comparing prompts.

### Re-scoring existing artifacts under the scopes (2026-12-07)

The scope split is measurable offline, without a new model call, by re-scoring
the already scored `findings.scored.json` of the reliability run:

```text
scope reliability     5 seeded defects, 6 benign
  5 found, 0 missed · 0 wrongly flagged, 6 clean · recall 1.000 · agreement 5/5
  the 31 EH findings in the same file are outside the graded cases
scope error-handling  47 seeded defects, 19 benign
  32 found, 15 missed · 0 wrongly flagged, 19 clean · recall 0.681 · agreement 30/47
  the 5 RE findings in the same file are outside the graded cases
scope all             52 seeded defects, 25 benign
  37 found, 15 missed · 0 wrongly flagged, 25 clean · recall 0.712 · agreement 35/52
```

These are the same 36 observations counted three ways, so the numbers are
consistent with each other and with the earlier run. They are not a prompt
comparison: both scopes were exercised by the same combined artifacts.

## Reliability cases (2026-12-07)

The five reliability defects and six twins in `src/reliability.rs` are paired:
a repeated charge versus an idempotency-key call, an unbounded HTTP request
versus a client deadline, an unbounded `read_to_end` versus `Read::take`, an
infinite retry loop versus a three-attempt budget, an unsynchronised `static
mut` counter versus an atomic counter, and a mutex-protected cache read. The
exact line ranges and labels are in `cases.json`.

These cases are deliberately small and synthetic. They test whether a reviewer
can recognise a visible mechanism and distinguish it from a safe twin; they do
not estimate production precision or prove that a real codebase has the
same defect. The reliability extension and its sources are documented in the
[README](../README.md#reliability-categories-re13re16).

The first two-model run on this corpus — `openai/gpt-6-sol` and
`openai/gpt-6-luna`, one run each, at a pinned reasoning effort — is written up
in [gym-sol-luna.md](gym-sol-luna.md), including what the two models missed, what
they cost, and the two conditions (a routing 404, a wrong "same content" check)
that had to be understood before the numbers meant anything.
