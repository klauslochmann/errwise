# Errwise gym

The gym is a synthetic repository with a known answer key. It exists to answer
the one question the frozen-Thegan campaigns could not: **which findings are
real, and which real defects are missed?** A reviewer that reports only what it
can defend in writing is easy to praise and hard to measure without labels.

## What is in it

`tests/fixtures/gym/` contains six Rust files (they are data, not compiled) and
`cases.json`:

- 46 seeded error-handling defects covering EH01, EH02, EH03, EH06, EH07, EH09
  and EH10 across config loading, HTTP, persistence, workers, an API edge and
  parsing,
- 19 benign twins: documented defaults, best-effort diagnostics and cleanup,
  intentional lossy display, cache misses, a `filter_map` over a series of
  expected outcomes, and similar code that a conservative reviewer should leave
  alone.

Every case names an exact line range, a kind, and (for defects) the pattern a
reasonable reviewer should use. The labels are intentionally not a severity
model: the policy still decides priority, and the answer key only says whether
there is a defect and what class it is.

The answer key is **never** part of the review input. `gym run` prepares a
separate git repository containing only `src/`, and the review uses
`include = src/**`, so the model cannot read `cases.json`.

## Commands

```sh
# Create the standalone fixture repository. No API key, no network.
errwise gym prepare --repo-dir .errwise-gym/repo

# Review it and score against the answer key (costs a normal review).
export OPENROUTER_API_KEY=...
errwise gym run \
  --repo-dir .errwise-gym/repo \
  --output .errwise-gym/review \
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
| `precision` | findings on seeded defects / (findings on seeded defects + findings on benign cases) |
| `recall` | found defect cases / all defect cases |
| `pattern agreement` | found defect cases whose finding also used the expected EH pattern |

A finding on a seeded defect counts as a true positive for precision, even when
the pattern differs; `pattern agreement` is the stricter classification metric.
Findings outside the known cases are reported but not counted for or against
the reviewer, because the synthetic corpus does not prove they are wrong.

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
