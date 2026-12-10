# Errwise gym

> **Policy era.** Written while findings carried a `P0`–`P3` priority from the
> built-in policy. The policy, the submission's `facts` and the `score`
> subcommand were later removed: the model reports a rule id, a location,
> evidence and a message, and the project's rule file decides what blocks.
> The mechanism and the measurements below are otherwise unchanged; where they
> name a priority or a policy rule, read it as history.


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
[README](../../README.md#reliability-categories-re13re16).

The first two-model run on this corpus — `openai/gpt-6-sol` and
`openai/gpt-6-luna`, one run each, at a pinned reasoning effort — is written up
in [gym-sol-luna.md](gym-sol-luna.md), including what the two models missed, what
they cost, and the two conditions (a routing 404, a wrong "same content" check)
that had to be understood before the numbers meant anything.

## Second measurement: the hardened corpus (2026-12-08)

The first two-model run was measured on 47 EH defects, 19 EH twins and a
precision formula that left unlabelled findings free. Both changed. This is the
first run on the corpus and metric described above: 78 EH defects, 52 EH twins,
scope `error-handling`, one run per model, reasoning effort `high`, `--runs 1`,
`--max-steps 50`, no pinned provider and no pinned temperature. Both runs read
the same tree (`repo_tree` `sha256:c16f0475…`).

```text
                        gpt-6-sol      gpt-6-luna
findings                67             52
on seeded defects       63             52
on benign twins         0              0
outside the scope       4              0
defect cases found      63 of 78       54 of 78
precision               1.000          1.000
recall                  0.808          0.692
F1                      0.894          0.818
pattern agreement       49 of 78       44 of 78
cost                    $0.317607      $0.010041
prompt tokens           151,276        81,390
completion tokens       20,840         14,653
reasoning tokens        1,152          5,847
rounds                  13             11
duration                129.7 s        82.4 s
repairs                 1              0
```

This run inverts the ordering of the first one: `gpt-6-sol` is ahead by nine
defect cases where it was behind by one. That is the clearest evidence so far
that one run per model does not rank two models, and it is why the guidance
above says to repeat campaigns. Nothing about the earlier "luna is slightly
ahead" reading survives this run, and nothing here should be read as a standing
result either.

Three things matter more than the totals.

- **The run that needed the repair step is the expensive one.** `gpt-6-sol`'s
  first `submit_findings` had 41 validation errors, all of one kind:
  `line_end is before line_start`, a reversed range on multi-line findings. The
  second attempt was clean. Those entries cost $0.142167 of the $0.317607 total
  and 9,765 completion tokens, so the repair is 45% of the bill. `gpt-6-luna`
  needed none. The "sol is the reproducible gate" observation from the campaign
  work therefore holds only with schema validation in place: without it this run
  would have been unusable, not merely worse.
- **The two models did not read the same files.** `gpt-6-sol` read all nine
  files, including `src/reliability.rs`, and reported four findings there.
  `gpt-6-luna` never opened `src/reliability.rs` — ten reads cover the eight EH
  files and nothing else. So its "no reliability finding" is not restraint, it
  is an unread file, and its 1.000 precision is partly a consequence of reading
  less. Re-scored with `--scope all`, `gpt-6-sol` finds 66 of 83 defects and
  flags the benign twin `rel-cache-lock` at `src/reliability.rs:129-130`,
  dropping precision to 0.985; `gpt-6-luna` stays at 1.000 with 54 of 83. Both
  the out-of-scope findings and the false positive sit in the file only one of
  them opened, so the comparison of the EH scope is sound while the `all` view
  is not a like-for-like comparison of review thoroughness.
- **Both models read every EH file in full.** `gpt-6-sol` read `src/errors.rs`
  in three chunks (rounds 3–5) and `gpt-6-luna` in three (rounds 8–10), so the
  multi-line and cross-function cases were reachable, and both had
  `src/pipeline.rs` in context before submitting. The recall above is a recall
  under full information for the EH files, not under a truncated read.

Per-pattern recall for the EH classes, found / total:

```text
        EH01  EH02  EH03  EH04 EH05 EH06  EH07  EH08 EH09 EH10 EH11 EH12
sol     11/12 9/10  14/18 2/2  1/2  1/3   9/10  3/4  3/4  5/6  2/3  3/4
luna    10/12 5/10  12/18 1/2  1/2  2/3   9/10  3/4  2/4  4/6  2/3  3/4
```

The spread is uneven in both directions: the largest single gap is EH02 for
`gpt-6-sol` (9/10 against 5/10) and EH03 for `gpt-6-luna` (12/18 against 14/18),
and the thin classes swing by a whole case at a time. A pooled recall is still
dominated by EH03, so read this table rather than the total.

Thirteen defects are missed by both models, and they cluster: the decode, save
and cleanup paths in `src/errors.rs`, the epoch and bind-any parsing in
`src/parse_utils.rs`, the panic and rate-limit paths in `src/api.rs`, and the
ignored-error paths in `config_loader.rs`, `store.rs` and `http_gateway.rs`.
Every one of those files was read in full by both models, so these are misses
after reading the code, not misses from not reaching it. `gpt-6-sol` misses two
that `gpt-6-luna` finds (`http-download-status`, `parse-checksum-zero`) and
eleven the other way round.

Two conditions of the measurement, recorded because they affect how the numbers
are read. Both runs logged the one-time parameter-filter warning from the
OpenRouter workaround once and completed with 0 transport and 0 protocol
retries; nothing was pinned, so nothing could be dropped by the retry. And
`run.json` carries no top-level `reasoning_tokens` at all: the per-call value
lives in `usage[].completion_tokens_details.reasoning_tokens` (13 entries for
`gpt-6-sol`, 11 for `gpt-6-luna`). The reasoning figures above are the sum of
that nested field; a reader who looks for the flat field finds nothing and would
report 0. The campaign report's statement that its own endpoint does not report
reasoning tokens concerns those artifacts and is left as written there.

Artifacts: `~/errwise-experiments/gym-sol-20261208/` and `gym-luna-20261208/`,
and `run-gym-hardened.sh`. Not committed.
