# Case study: errwise on errwise

errwise reviewed its own source, with **every finding checked by hand** against the code and, where
possible, reproduced by a failing test. Then every real finding was fixed, and the failing tests were
kept as regression tests.

**Result:** 51 findings. 42 real (82 %), 4 debatable, 5 false positives. The refutation pass rejected
exactly the 5 false positives and nothing else. 9 of the real findings are of medium severity or
higher. One is high: a TLS setting errwise rejected was still applied by Thegan, so certificate
verification was off while the run record said it was on. 11 are real but theoretical or nits.

## Subject and setup

The review covered every `src/**/*.rs` file of errwise at revision `27b8d3e`: 28 files, about 20,800
lines. errwise is a Rust CLI. The agent loop it reviews with comes from Thegan. That loop was not
under review here; [the Thegan case study](case-study-thegan.md) covers it.

```sh
errwise review repo \
  --repo ~/errwise \
  --include 'src/**/*.rs' \
  --scope all \
  --provider openrouter \
  --model amazon/ergo-1.0 \
  --runs 1 \
  --refute-max 500 \
  --output ~/errwise-review/ergo-run1
```

Unlike the Thegan study, `--scope all` adds the reliability patterns (RE13–RE16) to error handling.
`--refute-max 500` raises the counter-check limit from its default of 50. Everything else stayed at
its default: `--units plan`, `--refute all`. There was no rule file, so every finding blocks (errwise
says so at startup) and the exit code was 1.

## The run

| | |
|---|---|
| Duration | 28 min (2026-12-11, 05:05–05:33 UTC) |
| Units | 20, of which 8 were pieces of the three over-budget files (`review.rs`, `review/multi.rs`, `providers/mod.rs`) |
| Review | 305 model calls, 15.3 M tokens, $5.19 |
| Refutation | 51 candidates, 507 calls, 9.3 M tokens, $3.18 |
| **Total** | **$8.37** as reported by errwise, about $0.16 per finding |
| Outcome | `status: ok`, 51 findings: 46 blocking, 5 likely false positive |

The provider was calmer than during the Thegan run. 4 streams failed with `Upstream idle timeout
exceeded`, and each succeeded on its first retry. No unit was lost, and there were 4 repaired
submissions.

The run found 51 findings, one more than the default `--refute-max` of 50. With the default, one
finding would have kept its block without being checked.

## How the findings were checked

Each finding was read against the source, together with its callers and the refutation's reasoning,
and given a verdict. The verdicts are the same as in the Thegan study:

- **real**: the defect exists as described (or worse);
- **real (theoretical)**: the code is as described, but the failing condition is practically
  unreachable (for example a `waitpid` on the process's own child failing);
- **debatable**: the behaviour was intended (a test or the user documentation asserts it), although
  some comment or message says otherwise;
- **false positive**: the defect does not exist.

Severity is our own judgement of the impact on an errwise user: nit, low, medium, high.

Where possible, a test was written that asserts the *correct* behaviour, so it fails while the defect
exists. 34 failing tests cover 34 findings. Two more tests pass and document a weakness rather than a
defect (F10, F24). Some tests needed a fake model server on localhost, a file-size limit
(`ulimit -f`) to stand in for a full disk, an address-space limit (`ulimit -v`) to stop an endless
read, or the real binary driven end to end. Six findings were confirmed by reading only, mostly because the failing condition cannot be set up
in a test (for example a `waitpid` on errwise's own child failing).

All findings were checked in the order of `findings.json`, the first ten first. The numbers below
cover all 51.

## Results

| Verdict | Count |
|---|---|
| Real, medium or higher | 9 |
| Real, low | 22 |
| Real, theoretical or nit | 11 |
| Debatable (intended behaviour) | 4 |
| False positive | 5 |
| **Total** | **51** |

### The refutation pass

| | Real | Debatable | False positive |
|---|---|---|---|
| errwise: `stands` | 42 | 4 | 0 |
| errwise: `refuted` | 0 | 0 | 5 |

As on Thegan, the refutation pass rejected exactly the false positives and no real finding. Its reasons
were right each time. For F15 it found that `exploration` applies the default excludes itself. For F22
it found that the headers are validated strictly before the bridge that drops the error ever runs. For
F47 it found that both `Source` implementations refuse unsafe paths before reading.

Two runs on two projects with one model now agree. That is still not proof that
`likely_false_positive` is always reliable.

### The most important findings

| # | Defect | Severity | Evidence |
|---|---|---|---|
| F26 | `ERRWISE_INSECURE_TLS=yes`: errwise rejects the spelling and records `insecure_tls: false`, but copies the value to Thegan, which reads it as on. A self-signed certificate was accepted without a warning | high | failing test (TLS server) |
| F36 | The "read before you submit" gate opened on the *label* of a `read`, before its result. A read of a missing file let an empty submission through, and the run exited 0 without reading any source | medium | failing test |
| F0, F17 | The baseline and the accepted rule file were overwritten in place. A write that stops part-way destroys the triage or the gate's rules | medium | failing test (`ulimit -f`), by reading |
| F6 | After git exits, the output pipes were read with no deadline. A process git left behind kept a 1 s call waiting 6 s, and a hung driver could block a run forever despite `GIT_TIMEOUT` | medium | failing test |
| F11 | `health --timeout` was never applied. A probe against a server that never answers was still waiting after 20 s with `--timeout 2` | medium | failing test |
| F34 | A counter-check with no verdict made the run exit 2, but `run.json` and `progress.json` said `ok` and no `error.json` was written | medium | failing test |
| F41 | Dedup paired every two findings in the same file, however far apart: findings without a pattern have `pattern_id: None`, and `None == None` | medium | failing test |
| F1 | Two `findings.json` files given to `curate` both produced the key `findings/f-0001`, so one file's observations were silently lost | medium | failing test |

In three cases the facts were worse than, or different from, the finding:

- **F26.** The finding said verification "stays enabled". In fact it was switched off, while the
  record said it was on.
- **F32.** The finding said the provider error was lost at the top level only. It was empty in the
  unit's own `error.json` too, and had been since the review moved onto Thegan's loop.
- **F24.** The finding was only a coverage gap. A test written to close it first failed on the
  counter-check schema, but that schema is not sent with `strict: true`, so there was nothing behind
  the gap.

### The debatable four

F43 and F44 are the counter-check's own rules. The module comment said a failed check leaves the
finding blocking, and that a refutation's quotes are checked. The code did neither, and tests asserted
both behaviours on purpose. F38 is the dedup fallback, which is documented as a fallback and visible
as `"status": "fallback"` in `run.json`. F46 is the overlap check in strict diff mode, which has been
an overlap since the first commit.

For F43 and F44 the comment was wrong either way, so each needed a decision. A failed check now keeps
the finding blocking (recorded as verdict `error`). Quotes stay unchecked, and the comment says so. F38
and F46 were left as they are; for F46 only the error message changed.

### What the noise looks like

There were few false positives, and fewer findings that are theoretical or nits than on Thegan (11
against 19). The noise here is mostly code that only tests use, and gaps in the tests themselves:

- a defect in a function only test code calls: renames dropped by `changed_files` (F7), a missing
  argument string accepted by `extract_any_tool_call` (F20);
- a weak test helper: the gym test that never checked git's exit status (F10), and the strict-schema
  walker that skipped objects without properties (F25);
- a diagnostic that loses detail: "0 tokens" when none were reported (F14), "does not exist" for a
  file that is only not UTF-8 (F48).

Most of the real findings are about what errwise says about a failure rather than whether it fails:
which `error.json` survives, which status a run reports, which runs a finding is credited to. For a
tool whose output feeds a gate, those are not cosmetic.

### What this does not measure

Recall. Nobody listed errwise's defects independently, so what the review missed is unknown. One miss
turned up during the fixes: the dedup section of `run.json` always recorded the default `batch` and
`window`, whatever was configured.

The fixes also turned up a test that passed only because of a defect. `units_split_a_repo_run_into_
one_turn_per_unit` relied on refused reads opening the gate (F36), and was rewritten.

## The fixes

Every real finding was fixed, except the two debatable ones left as they were. The tests that
reproduced the findings are now ordinary regression tests: 324 tests pass, and none are ignored. The
work is on the branch `claude/verify-ergo-findings`. One commit adds the tests (`e9d7dfd`), and five
commits fix them by area: providers and health, file writes and `curate`, git and the gym, the review
pipeline, and the tests and documentation.

The decisions that change behaviour:

- **A failed counter-check keeps the block.** A provider outage can no longer open the gate.
- **The fingerprint is path and line range only**, as `documentation.md` already said.
- **An invalid `ERRWISE_INSECURE_TLS` value is refused** before the first request.
- **A corrupt repository is an error.** git calls a corrupt repository "not a git repository", just as
  it does for a plain directory, so errwise now looks for a `.git` itself.
- **`health` is one call.** It no longer retries, unless `THEGAN_RETRIES` is set, so a TLS failure is
  reported as one instead of as a timeout once `--timeout` cut the retries short.

## Observations about errwise itself

- **Reviewing the reviewer works.** The two findings most specific to errwise (F36, the read gate;
  F43, the counter-check opening a block) are about the guarantees the review itself rests on. The
  model found them in the code that enforces them.
- **Unit count.** The planner still logs `15 unit(s)` while 20 units run, as in the Thegan study:
  over-budget files are split after the log line.
- **Cost is uneven.** The three most expensive units took 7.2 M tokens and $2.18 between them, 42 %
  of the review cost. The cheapest took about 30 k tokens and one cent.
- **The refutation limit matters.** At 51 findings the default `--refute-max 50` is already too low
  for a repository this size.
- **Without rules, everything blocks.** The exit code was 1 for a run whose purpose was exploration.
  Curating rules first, or running `exploration` instead, gives a gate that means something.

## Appendix: all findings

Numbers are indexes in `findings.json` of the run.

| # | Location | errwise refutation | Verdict | Severity | Test |
|---|---|---|---|---|---|
| F0 | `src/baseline.rs:122-122` | stands | real | medium | yes |
| F1 | `src/curate.rs:194-198` | stands | real | medium | yes |
| F2 | `src/curate.rs:208-229` | stands | real | low | yes |
| F3 | `src/exploration.rs:330-344` | stands | real | low | yes |
| F4 | `src/git.rs:62-62` | stands | real (theoretical) | nit | – |
| F5 | `src/git.rs:67-68` | stands | real (theoretical) | low | – |
| F6 | `src/git.rs:85-86` | stands | real | medium | yes |
| F7 | `src/git.rs:200-201` | stands | real | nit | yes |
| F8 | `src/gym.rs:188-209` | stands | real | low | yes |
| F9 | `src/gym.rs:545-546` | stands | real | low | yes |
| F10 | `src/gym.rs:851-873` | stands | real | nit | passing check |
| F11 | `src/health.rs:541-551` | stands | real | medium | yes |
| F12 | `src/health.rs:568-573` | stands | real | low | yes |
| F13 | `src/health.rs:584-596` | stands | real | low | yes |
| F14 | `src/main.rs:488-488` | stands | real | nit | yes |
| F15 | `src/main.rs:805-805` | refuted | false positive | - | – |
| F16 | `src/main.rs:963-965` | stands | real | low | yes |
| F17 | `src/main.rs:967-968` | stands | real | medium | – |
| F18 | `src/model.rs:118-124` | stands | real | low | yes |
| F19 | `src/model.rs:339-342` | refuted | false positive | - | – |
| F20 | `src/providers/mod.rs:682-685` | stands | real | nit | yes |
| F21 | `src/providers/mod.rs:1111-1113` | stands | real | low | yes |
| F22 | `src/providers/mod.rs:1171-1174` | refuted | false positive | - | – |
| F23 | `src/providers/mod.rs:1398-1399` | refuted | false positive | - | – |
| F24 | `src/providers/mod.rs:1893-1900` | stands | real | nit | passing check |
| F25 | `src/providers/mod.rs:1914-1914` | stands | real | nit | yes |
| F26 | `src/providers/openai.rs:36-36` | stands | real | high | yes |
| F27 | `src/providers/openai.rs:87-87` | stands | real (theoretical) | nit | – |
| F28 | `src/review.rs:685-700` | stands | real | low | with the fix |
| F29 | `src/review.rs:798-808` | stands | real | low | yes |
| F30 | `src/review.rs:908-927` | stands | real | low | yes |
| F31 | `src/review.rs:931-943` | stands | real | low | yes |
| F32 | `src/review.rs:934-942` | stands | real | low | yes |
| F33 | `src/review.rs:1201-1201` | stands | real | low | yes |
| F34 | `src/review.rs:1706-1706` | stands | real | medium | yes |
| F35 | `src/review/agent.rs:229-233` | stands | real | low | yes |
| F36 | `src/review/agent.rs:291-292` | stands | real | medium | yes |
| F37 | `src/review/agent.rs:532-536` | stands | real | low | yes |
| F38 | `src/review/multi.rs:497-502` | stands | debatable (documented) | - | – |
| F39 | `src/review/multi.rs:617-617` | stands | real | low | yes |
| F40 | `src/review/multi.rs:806-806` | stands | real | low | yes |
| F41 | `src/review/multi.rs:937-937` | stands | real | medium | yes |
| F42 | `src/review/multi.rs:1344-1344` | stands | real | low | yes |
| F43 | `src/review/refute.rs:418-427` | stands | debatable (tested as intended) | - | existing test |
| F44 | `src/review/refute.rs:552-562` | stands | debatable (tested as intended) | - | existing test |
| F45 | `src/scope.rs:263-265` | stands | real | low | yes |
| F46 | `src/validate.rs:83-89` | stands | debatable (intended) | - | – |
| F47 | `src/validate.rs:114-119` | refuted | false positive | - | – |
| F48 | `src/validate.rs:175-178` | stands | real | nit | yes |
| F49 | `src/workspace.rs:43-43` | stands | real | low | yes |
| F50 | `src/workspace.rs:76-76` | stands | real (theoretical) | nit | – |
