# Errwise reliability campaign: JavaScript service corpus

Five independent reviews of one frozen revision, following the reliability runbook.
All names (repositories, files, companies, hosts) are removed from this report.

## 1. Summary

| Question | Answer |
|---|---|
| Did all five runs complete? | Yes: 5/5 `status=ok`, 38/38 units each, 0 skipped files |
| Does the merge gate fire reliably? | Yes: it blocked in 5/5 runs and in 10/10 three-run permutations |
| Do two runs report the same blocking list? | Largely, but not exactly: 14 of 42 blocking anchors appear in all five runs, 6 in only one |
| Is the blocking *decision* stable once an anchor is found? | Yes: 0 of 36 shared anchors changed blocking status, 1 of 36 changed priority |
| Does a stable list mean the defects are real? | No. This report measures reproducibility, not correctness |

**Bottom line:** the gate is dependable (it always fires and decisions on shared anchors
are deterministic), but the *set* of reported anchors varies by roughly a quarter from
run to run. A three-run union sees 37 to 41 anchors, and the full five-run union is 42.

## 2. Corpus

| Metric | Value |
|---|---|
| Source repositories | 41 |
| JavaScript files (tracked, no `node_modules`) | 184 |
| Total lines | 35,466 |
| Total size | about 1.76 MB |
| Median file length | 146 lines (maximum 1,597) |
| Application files | 93 files, 23,363 lines, 1.25 MB |
| Test files | 91 files, 12,103 lines, 0.50 MB |
| Files with identical content to another file | 21 (163 distinct contents) |

Error-handling constructs in the corpus (regex count, indicative only):

| Construct | Count | Construct | Count |
|---|---|---|---|
| `try {` | 268 | `throw` | 310 |
| `catch` | 319 | `async` | 665 |
| `finally` | 60 | `await` | 884 |
| `.catch(` | 38 | | |

The corpus is a frozen git commit built from the tracked `*.js` files of the 41
repositories. Per-repository source commits are recorded in `source-repos.tsv` in the
campaign directory.

## 3. Configuration (identical in all five runs)

| Setting | Value |
|---|---|
| Scope | `error-handling` |
| Include | `**/*.js` |
| Runs per invocation | 1 (five separate invocations) |
| Max steps per unit | 50 |
| Fail-on | `P0,P1` |
| Temperature, baseline | not set |
| Reasoning effort | `high`, sent as `reasoning_effort` (`ERRWISE_REASONING_EFFORT`) |
| Review units | 38 per run |

The review prompt, schema and policy SHA-256 values are in `provenance.json` and match
the values inside each `run.json`.

## 4. Completeness

| Run | Status | Units ok | Files reviewed | Duration |
|---|---|---|---|---|
| 1 | ok | 38/38 | 184 | 604 s |
| 2 | ok | 38/38 | 184 | 628 s |
| 3 | ok | 38/38 | 184 | 647 s |
| 4 | ok | 38/38 | 184 | 610 s |
| 5 | ok | 38/38 | 184 | 643 s |

Notes on the campaign history:

- Run 1 came from the first attempt. Runs 2 to 5 of that attempt failed in unit 4 with an
  authentication error (access token expired mid-campaign). They are kept as
  `failed-token-expired-run-N` and are not used.
- Runs 2 to 5 were then repeated with a refreshed token. The token differed from run 1;
  model, endpoint, corpus and configuration were the same.
- **The `input_fingerprint` differs in all five `run.json` files, and that is expected.**
  It hashes the reported findings together with the policy and the schema, so a campaign
  measuring how the reported set varies will always see five different values — the
  difference is the measurement, not a configuration mistake. The check that belongs here
  is `repo_tree`, a SHA-256 over exactly the reviewed bytes in review order: it is
  identical in all five runs, so the five runs did review the same content. The corpus
  commit, file count (184) and unit count (38) agree. The runbook prescribed
  `input_fingerprint` for this check and has been corrected.
- `reasoning_tokens` is 0 in every run because the production endpoint does not report
  reasoning tokens. Whether the model reasoned cannot be shown from these artifacts.

## 5. Cost and time

| Metric | Per run | Five runs |
|---|---|---|
| Prompt tokens | 2.00 to 2.30 million | 10.87 million |
| Completion tokens | 60.8k to 64.0k | 314k |
| Wall time | 10 to 11 minutes | about 11 minutes in parallel (4 runs) plus 10 minutes (run 1) |

No provider-reported cost was available.

## 6. Findings per run

| Run | Total | P0 | P1 | P2 | Blocking (P0+P1) |
|---|---|---|---|---|---|
| 1 | 142 | 1 | 28 | 113 | 29 |
| 2 | 136 | 1 | 29 | 106 | 30 |
| 3 | 134 | 0 | 28 | 106 | 28 |
| 4 | 135 | 1 | 33 | 101 | 34 |
| 5 | 133 | 0 | 26 | 107 | 26 |

Blocking count ranges from 26 to 34 (mean 29.4). Totals range from 133 to 142.

### Where findings occur

Across the five runs (average per run):

| Pattern | Meaning | Avg findings per run |
|---|---|---|
| EH02 | swallowed error | 37.0 |
| EH03 | silent wrong default | 27.4 |
| EH12 | error erasure or lost context | 22.8 |
| EH06 | missing expected handler | 12.2 |
| EH05 | overbroad catch | 11.0 |
| EH10 | log and continue | 9.2 |
| EH07 | panic on recoverable path | 4.6 |
| EH08 | partial write | 3.8 |
| EH04 | destructive wrapping | 3.2 |
| EH11 | missing cleanup | 2.6 |
| EH09 | retry misuse | 2.2 |

Of the 147 blocking observations over five runs, 145 are EH02 (swallowed error), one is
EH03 and one is EH08. Blocking findings are essentially one pattern.

By location (all findings, five runs combined): 622 in application code (3 P0, 110 P1,
509 P2) and 58 in test code (34 P1, 24 P2). About 23% of blocking observations (34 of
147) are in test files, which a team may or may not want to gate on.

## 7. Blocking stability

Measured with the repository's stability analysis script (`--all-files`).

| Measure | Value |
|---|---|
| Blocking findings per run | 29, 30, 28, 34, 26 |
| Distinct blocking anchors (union of five runs) | 42 |
| Anchors seen in 1 / 2 / 3 / 4 / 5 runs | 6 / 5 / 7 / 10 / 14 |
| Anchors seen in 3 or more of 5 runs | 31 (74%) |
| Anchors seen in all five runs | 14 (33%) |
| Anchors seen in one run only | 6 (14%) |
| Union a three-run gate sees (10 permutations) | min 37, median 39.5, mean 39.1, max 41 |
| Gate failed to fire | never (10/10 permutations block) |
| Shared anchors (2+ runs) | 36 |
| Priority differs on a shared anchor | 1 of 36 (3%) |
| Blocking status differs on a shared anchor | 0 of 36 (0%) |

Reading the numbers:

- The core of the list is stable: nearly three quarters of anchors recur in at least three
  runs.
- The edge of the list is not: about one in seven anchors is a one-run observation, and a
  single run reports 26 to 34 of the 42 known anchors (62% to 81%).
- At file level, 37 files contain at least one blocking finding in some run. Of these,
  14 are flagged in all five runs, 11 in four, 6 in three, 2 in two and 4 in only one.
- The blocking decision itself is deterministic: once two runs report the same anchor, they
  agree on whether it blocks.

## 8. Caveats

1. **A stable list is not a correct list.** Recurring in 5 of 5 runs shows
   reproducibility, not that the defect is real. No human validation of the findings was
   done.
2. **Stability scales with the number of anchors.** 42 anchors is a more meaningful sample
   than a handful, but the numbers should not be compared with a campaign on a different
   corpus size without saying so.
3. **Duplicated code.** 21 files are byte-identical to another file, so the same defect can
   appear as several anchors. This inflates the anchor count slightly and may inflate
   apparent stability as well.
4. **Test files are in scope.** Roughly a quarter of blocking observations are in tests.
5. **Anchor definitions differ between tools.** The analysis script groups findings into 42
   anchors. A naive grouping by file and start line gives a larger number (61), because
   neighbouring line ranges describing the same site are not merged. The script's figure is
   used throughout.
6. **Reasoning not verifiable.** See section 4.
7. **The effort is recorded outside the artifact.** `run.json` predates the
   `reasoning_effort` field, so the value this campaign ran at is in `provenance.json`
   only. A run.json from a build with `ERRWISE_REASONING_EFFORT` carries it next to
   `temperature`, which is where a comparison needs it.

## 9. Artifacts

Campaign directory (outside any repository, not committed):

- `provenance.json`: revision, configuration and prompt, schema and policy hashes
- `source-repos.tsv`: source commit per repository (names are not part of this report)
- `run-1` to `run-5`: `run.json`, `findings.raw.json`, `findings.scored.json`,
  `findings.jsonl`, `coverage.json`, `results.sarif`, `review.md`, `run.log`, `units/`
- `blocking-stability.json`: machine-readable output of the stability analysis
- `failed-token-expired-run-2` to `-5`: failed first attempts, kept for the record
