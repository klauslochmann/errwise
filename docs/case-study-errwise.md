# Case study: errwise on errwise

errwise reviewed its own source, with **every finding checked by hand** against the code and, where
possible, reproduced by a failing test. Then every real finding was fixed, and the failing tests were
kept as regression tests.

**Result:** 51 findings. 42 real (82 %), 4 debatable, 5 false positives. The refutation pass rejected
exactly the 5 false positives and nothing else. The worst defect: a TLS setting errwise rejected was
still applied by Thegan, so certificate verification was off while the run record said it was on. A
damage pass run afterwards would block 13 findings with today's gate, but it misjudged that one.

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
| Real | 38 |
| Real, theoretical | 4 |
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

### Damage and trigger (classified afterwards)

The run predates the damage pass, so the case study originally graded each finding by a severity of
our own. On 2026-12-16 the damage pass was run on the same `findings.json` against the same revision
(`errwise damage`, `anthropic/claude-haiku-5.5`, 130 calls, $0.11). It names what each finding does
and what sets it off, and today's gate decides from that: a finding blocks when it does real damage
and its trigger is `normal_use`. There was no rule file, so no other trigger class may block.

| Hand verdict | Blocks | Real damage, held by its trigger | No damage |
|---|---|---|---|
| Real | 11 | 5 | 22 |
| Real, theoretical | 0 | 1 | 3 |
| Debatable | 2 | 1 | 1 |

The five refuted findings are not classified. Of the 46 others, **13 block**: F1, F6 and F36 from the
table below, plus F3, F7, F9, F20, F25, F29, F39, F42, F44 and F46. Three of them, F7, F20 and F25,
are in code that only tests use; the damage pass does not know that. Two are debatable findings whose
behaviour was intended (F44, F46).

**Held by the trigger (7).** The two findings that overwrite a file in place, F0 (the baseline) and
F17 (the accepted rule file), lose data only when a write fails part-way, an `environment_fault`.
`blocking_triggers: [environment_fault]` for those files would make them block.

**No damage (26).** Mostly the failure is reported, or the result is late or costly but right: F11
(`health --timeout` ignored, but the HTTP client still ends the call), F34 (exit 2 while `run.json`
says `ok`), F41 (dedup compares far too many pairs, each still judged on its own).

**One clear miss.** F26, the only finding we judged high, came back as `none · misconfiguration`.
The pass reasoned that errwise keeps verification on and records that correctly, and did not follow
the value to Thegan, which turned verification off. A failing test showed the opposite. The trigger
class alone would have held it back anyway, since it needs a
value errwise does not accept.

This is one run with one model, after the fact; in a separate measurement the block decision of the
damage pass changed between two identical runs for about 1 finding in 18. Apart from F26, the
classifications were not checked by hand.

### The most important findings

The findings we judged most important when checking them by hand, with the classification of the
damage pass:

| # | Defect | Damage · trigger | Evidence |
|---|---|---|---|
| F26 | `ERRWISE_INSECURE_TLS=yes`: errwise rejects the spelling and records `insecure_tls: false`, but copies the value to Thegan, which reads it as on. A self-signed certificate was accepted without a warning | none · misconfiguration | failing test (TLS server) |
| F36 | The "read before you submit" gate opened on the *label* of a `read`, before its result. A read of a missing file let an empty submission through, and the run exited 0 without reading any source | silent_failure · normal_use · **blocks** | failing test |
| F0, F17 | The baseline and the accepted rule file were overwritten in place. A write that stops part-way destroys the triage or the gate's rules | data_loss · environment_fault | failing test (`ulimit -f`), by reading |
| F6 | After git exits, the output pipes were read with no deadline. A process git left behind kept a 1 s call waiting 6 s, and a hung driver could block a run forever despite `GIT_TIMEOUT` | hang · normal_use · **blocks** | failing test |
| F11 | `health --timeout` was never applied. A probe against a server that never answers was still waiting after 20 s with `--timeout 2` | none · normal_use | failing test |
| F34 | A counter-check with no verdict made the run exit 2, but `run.json` and `progress.json` said `ok` and no `error.json` was written | none · dependency_outage | failing test |
| F41 | Dedup paired every two findings in the same file, however far apart: findings without a pattern have `pattern_id: None`, and `None == None` | none · normal_use | failing test |
| F1 | Two `findings.json` files given to `curate` both produced the key `findings/f-0001`, so one file's observations were silently lost | data_corruption · normal_use · **blocks** | failing test |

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

There were few false positives, and fewer theoretical findings than on Thegan (4 against 16). The noise here is mostly code that only tests use, and gaps in the tests themselves:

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
- **Without rules, everything blocked.** The exit code was 1 for a run whose purpose was exploration.
  With today's damage gate, 13 of the 46 unrefuted findings would block.
  Curating rules first, or running `exploration` instead, gives a gate that means something.

## Appendix: all findings

Numbers are indexes in `findings.json` of the run.

| # | Location | errwise refutation | Verdict | Damage · trigger | Test |
|---|---|---|---|---|---|
| F0 | `src/baseline.rs:122-122` | stands | real | data_loss · environment_fault | yes |
| F1 | `src/curate.rs:194-198` | stands | real | data_corruption · normal_use · **blocks** | yes |
| F2 | `src/curate.rs:208-229` | stands | real | none · normal_use | yes |
| F3 | `src/exploration.rs:330-344` | stands | real | data_corruption · normal_use · **blocks** | yes |
| F4 | `src/git.rs:62-62` | stands | real (theoretical) | none · environment_fault | – |
| F5 | `src/git.rs:67-68` | stands | real (theoretical) | hang · dependency_outage | – |
| F6 | `src/git.rs:85-86` | stands | real | hang · normal_use · **blocks** | yes |
| F7 | `src/git.rs:200-201` | stands | real | silent_failure · normal_use · **blocks** | yes |
| F8 | `src/gym.rs:188-209` | stands | real | silent_failure · environment_fault | yes |
| F9 | `src/gym.rs:545-546` | stands | real | data_loss · normal_use · **blocks** | yes |
| F10 | `src/gym.rs:851-873` | stands | real | none · environment_fault | passing check |
| F11 | `src/health.rs:541-551` | stands | real | none · normal_use | yes |
| F12 | `src/health.rs:568-573` | stands | real | none · normal_use | yes |
| F13 | `src/health.rs:584-596` | stands | real | none · normal_use | yes |
| F14 | `src/main.rs:488-488` | stands | real | none · normal_use | yes |
| F15 | `src/main.rs:805-805` | refuted | false positive | – | – |
| F16 | `src/main.rs:963-965` | stands | real | none · normal_use | yes |
| F17 | `src/main.rs:967-968` | stands | real | data_loss · environment_fault | – |
| F18 | `src/model.rs:118-124` | stands | real | none · normal_use | yes |
| F19 | `src/model.rs:339-342` | refuted | false positive | – | – |
| F20 | `src/providers/mod.rs:682-685` | stands | real | silent_failure · normal_use · **blocks** | yes |
| F21 | `src/providers/mod.rs:1111-1113` | stands | real | none · normal_use | yes |
| F22 | `src/providers/mod.rs:1171-1174` | refuted | false positive | – | – |
| F23 | `src/providers/mod.rs:1398-1399` | refuted | false positive | – | – |
| F24 | `src/providers/mod.rs:1893-1900` | stands | real | none · contrived | passing check |
| F25 | `src/providers/mod.rs:1914-1914` | stands | real | silent_failure · normal_use · **blocks** | yes |
| F26 | `src/providers/openai.rs:36-36` | stands | real | none · misconfiguration | yes |
| F27 | `src/providers/openai.rs:87-87` | stands | real (theoretical) | none · contrived | – |
| F28 | `src/review.rs:685-700` | stands | real | none · normal_use | with the fix |
| F29 | `src/review.rs:798-808` | stands | real | silent_failure · normal_use · **blocks** | yes |
| F30 | `src/review.rs:908-927` | stands | real | none · normal_use | yes |
| F31 | `src/review.rs:931-943` | stands | real | none · environment_fault | yes |
| F32 | `src/review.rs:934-942` | stands | real | none · dependency_outage | yes |
| F33 | `src/review.rs:1201-1201` | stands | real | none · normal_use | yes |
| F34 | `src/review.rs:1706-1706` | stands | real | none · dependency_outage | yes |
| F35 | `src/review/agent.rs:229-233` | stands | real | none · normal_use | yes |
| F36 | `src/review/agent.rs:291-292` | stands | real | silent_failure · normal_use · **blocks** | yes |
| F37 | `src/review/agent.rs:532-536` | stands | real | none · normal_use | yes |
| F38 | `src/review/multi.rs:497-502` | stands | debatable (documented) | silent_failure · dependency_outage | – |
| F39 | `src/review/multi.rs:617-617` | stands | real | data_corruption · normal_use · **blocks** | yes |
| F40 | `src/review/multi.rs:806-806` | stands | real | none · dependency_outage | yes |
| F41 | `src/review/multi.rs:937-937` | stands | real | none · normal_use | yes |
| F42 | `src/review/multi.rs:1344-1344` | stands | real | silent_failure · normal_use · **blocks** | yes |
| F43 | `src/review/refute.rs:418-427` | stands | debatable (tested as intended) | none · dependency_outage | existing test |
| F44 | `src/review/refute.rs:552-562` | stands | debatable (tested as intended) | silent_failure · normal_use · **blocks** | existing test |
| F45 | `src/scope.rs:263-265` | stands | real | crash · misconfiguration | yes |
| F46 | `src/validate.rs:83-89` | stands | debatable (intended) | silent_failure · normal_use · **blocks** | – |
| F47 | `src/validate.rs:114-119` | refuted | false positive | – | – |
| F48 | `src/validate.rs:175-178` | stands | real | none · normal_use | yes |
| F49 | `src/workspace.rs:43-43` | stands | real | silent_failure · environment_fault | yes |
| F50 | `src/workspace.rs:76-76` | stands | real (theoretical) | none · environment_fault | – |
