# Design: agreement gate ("quorum") for blocking findings

Status (errwise 0.9): rules no longer say blocking or advisory; a finding blocks when its rule or the
damage pass names real damage. The quorum described here is unchanged. Where this document speaks of
advisory rules, read it as history; see [documentation.md](../documentation.md#the-gate).

> **Policy era.** Written while findings carried a `P0`–`P3` priority from the
> built-in policy. The policy, the submission's `facts` and the `score`
> subcommand were later removed: the model reports a rule id, a location,
> evidence and a message, and the project's rule file decides what blocks.
> The mechanism and the measurements below are otherwise unchanged; where they
> name a priority or a policy rule, read it as history.


Status: implemented. This document records the decisions that were taken.

## 1. Starting point

`errwise review` runs several independent reviews with `--runs N`, unions their
findings and deduplicates them (`src/review/multi.rs`). The blocking decision
then rests on priority alone:

```
blocking = priority in fail_on  and  (not baseline_aware or new/changed)
```

`ScoredReport::blocks` (`src/model.rs`) checks exactly that. For every priority
in `--fail-on` (default `P0,P1`) a finding blocks as soon as it appears in the
union of **any** run.

The problem is measured in `docs/agentic-vs-baseline.md` (section "The blocking
set: what `--runs 3` actually stabilises"): the gate fires reliably, but **the
reason does not repeat**. In the campaign nine of ten blocking anchors were
single hits in one of five runs. A `--runs 3` gate therefore regularly blocks a
PR for a finding no other run of the same code produced.

Goal of this change: **a P0/P1 finding blocks only when the runs agree.**
Everything below that stays visible but is reported as a hint (advisory)
instead of a block.

## 2. Normative rule

> A finding blocks exactly when it
> 1. carries a priority from `--fail-on` (default `P0,P1`),
> 2. satisfies the baseline condition (`--baseline-aware` ⇒ only `new`/`changed`),
> 3. and was reported in **more than 50 %** of the completed runs.

Formally, with `seen` = number of runs that reported the finding and
`total` = number of successfully completed runs:

```
quorum(seen, total)  ⇔  seen * 2 > total
```

That is a **strict majority**. `seen == total/2` (for even `total`) is **not** a
quorum. `required` for display is `total / 2 + 1`:

| `total` | 1 | 2 | 3 | 4 | 5 | 6 |
|---|---|---|---|---|---|---|
| `required` (blocks from) | 1 | 2 | 2 | 3 | 3 | 4 |
| blocks, e.g. | 1/1 | 2/2 | 2/3, 3/3 | 3/4, 4/4 | 3/5 … | 4/6 … |
| hint, e.g. | – | 1/2 | 1/3 | 1–2/4 | 1–2/5 | 1–3/6 |

Findings below the quorum stay in the report, keep their **deterministic
priority** and are marked as a **hint**. The product claim "Findings can vary.
Priorities don't." therefore stays true: the gate changes no priority, it only
changes the blocking decision.

`unverified` (P2-unverified from `policy.rs`) is already P2 and thus outside
`--fail-on`; nothing changes there.

## 3. Definitions

* **Run** = a successfully completed inner review (`ReviewOutcome` with
  `run.status == "ok"`). Failed runs contribute no findings and do not count in
  the denominator (see § 7.1).
* **Finding appears in run r** = the merged finding has a cluster member from
  run r; that is exactly the existing `runs_seen` count from `merged_runs`
  (`src/review/multi.rs`).
* **Quorum** = `seen * 2 > total`.
* **Hint / advisory** = a finding with a priority in `--fail-on` that does not
  reach the quorum. It does not block but is reported.

## 4. Data model

The agreement information is **not a raw-finding attribute** (it does not belong
in `ReviewInput`/`Finding`) but a gate attribute of the scoring result. It has
to move into `ScoredFinding` because renderers and `blocks()` need to see it.

### 4.1 `src/model.rs`

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Agreement {
    /// Runs that reported this finding.
    pub runs_seen: usize,
    /// Successfully completed runs (the denominator).
    pub runs_total: usize,
    /// `runs_total / 2 + 1`; for display and tests.
    pub required: usize,
    /// `runs_seen * 2 > runs_total`.
    pub quorum: bool,
    /// The priority is in `fail_on`, the baseline does not exclude the finding,
    /// and the quorum is not met: reported, never blocking.
    pub advisory: bool,
}
```

`ScoredFinding` gains:

```rust
/// Set only in multi-run mode. `None` means a single run or re-scoring and
/// behaves as before (blocks).
#[serde(default, skip_serializing_if = "Option::is_none")]
pub agreement: Option<Agreement>,
```

`#[serde(default)]` keeps already written `findings.scored.json` readable. The
three construction sites in `policy.rs` and the test helper in `gym.rs` set
`agreement: None`.

### 4.2 `blocks()`

The signature stays unchanged; the quorum check is added:

```rust
pub fn blocks(&self, fail_on: &[Priority], baseline_aware: bool) -> bool {
    self.findings.iter().any(|f| {
        fail_on.contains(&f.priority)
            && (!baseline_aware
                || matches!(f.baseline_status, BaselineStatus::New | BaselineStatus::Changed))
            && f.agreement.as_ref().is_none_or(|a| a.quorum)
    })
}
```

`ScoredFinding::blocks` is the single gate; `ScoredReport::blocks` delegates to
it. The existing path without agreement is bit-for-bit as before. Only
multi-run reports that were annotated are affected.

### 4.3 `MultiRunReport` (`src/review/multi.rs`)

New fields for diagnostics and reproducibility:

```rust
pub agreement: AgreementSummary, // { rule, threshold, runs_requested,
                                 //   runs_completed, runs_failed, required,
                                 //   blocking, advisory, reason, warning }
```

`blocking` stays the quorum-aware result. `runs_blocking` (number of runs that
would have blocked on their own) is kept as a diagnostic. `runs_failed` and the
`warning` make the shrunken denominator visible (see § 7.1).

## 5. Integration into the flow (`multi.rs`)

`build_union` returns, besides the union and the dedup report, the run sets of
the merged findings (`runs_seen`) and the run sets the gate sees
(`agreement_runs`, which also links pairs the adjudicator called `unsure`). The
annotation runs **after** the baseline so that `advisory` can see the final
baseline status:

```rust
let mut report = policy.score(&union_input);
let baseline_diff = ...;                                   // apply baseline first
annotate_agreement(&mut report, &agreement_runs, runs_total,
                   &options.review.fail_on, options.review.baseline_aware); // NEW
let blocking = report.blocks(&options.review.fail_on, options.review.baseline_aware);
```

```rust
fn annotate_agreement(
    report: &mut ScoredReport,
    runs_seen: &BTreeMap<String, BTreeSet<usize>>,
    runs_total: usize,
    fail_on: &[Priority],
    baseline_aware: bool,
) {
    let required = runs_total / 2 + 1;
    for finding in &mut report.findings {
        let seen = runs_seen.get(&finding.fingerprint).map_or(0, BTreeSet::len);
        let quorum = seen * 2 > runs_total;
        let baseline_blocks = !baseline_aware
            || matches!(finding.baseline_status,
                        BaselineStatus::New | BaselineStatus::Changed);
        finding.agreement = Some(Agreement {
            runs_seen: seen,
            runs_total,
            required,
            quorum,
            advisory: fail_on.contains(&finding.priority) && baseline_blocks && !quorum,
        });
    }
}
```

The lookup via `Finding::fingerprint()` (`path:pattern:start-end`) is exact,
because `merged_runs` sorts under precisely this key.

**Robustness fix:** `merged_runs` used to overwrite an earlier entry on a
fingerprint collision (possible with `--dedup off` when two runs report the same
finding). The run sets are now unioned instead, otherwise agreement would hang
on chance.

`--runs 1` never goes through `MultiReviewer` but through `Reviewer::run`
(`src/main.rs`) → `agreement = None` → 1/1 semantics, unchanged.

## 6. Reporting

### `findings.scored.json`
Contains the `agreement` object per finding (automatically, through Serde).

### `findings.jsonl`
`runs_seen`/`runs_total` already exist (`write_union_artifacts`). Added:
`runs_required`, `agreement_quorum`, `advisory`. `runs_seen` prefers the
agreement count, so it also links findings the adjudicator called `unsure`.

### `run.json` (MultiRunReport)
`agreement` summary (§ 4.3). `blocking`/`exit_code` stay quorum-aware.

### `review.md`
* Findings keep their priority group; hints are marked inline:
  `Agreement: 1/3 runs (required 2) · no quorum · **advisory, not blocking**`.
* A summary line above the findings: `N finding(s) did not reach the run
  quorum and are reported as hints; they do not block.`

### `results.sarif`
* `properties.agreement = { runsSeen, runsTotal, required, quorum }`,
  `properties.advisory = true/false`.
* `level` for advisory P0/P1 is `"warning"` (instead of `"error"`), so code
  scanning/IDE does not surface it more strictly than the gate.

### Exit code
`1` only for a real quorum-met block; hints alone ⇒ `0`. A separate code for
"hints only" was rejected.

## 7. Edge cases

### 7.1 Failed runs
Denominator = `runs_completed` (consistent with the existing `runs_total` in the
JSONL). Residual risk: with 5 requested runs and only 3 completed, `required`
drops to 2, so a finding in 2/5 runs blocks; with 2 of 3 failed, a 1/1 finding
blocks on its own. Decision:
* denominator stays `runs_completed`,
* `run.json` carries `runs_requested`, `runs_completed`, `runs_failed` and a
  `warning` when `runs_failed > 0`,
* the CLI additionally prints the warning to stderr.

Disabling the gate when `runs_completed < 2` was considered and rejected: 1/1
blocks anyway, so it changes no result; the warning is the actual benefit.

Rejected alternative: denominator = `runs_requested`; failed runs would count as
"not seen". Then 1/3 no longer blocks. Drawback: a technical failure would water
down agreement.

### 7.2 `--dedup off` and `--dedup exact`
* `off`: every observation is its own cluster ⇒ `runs_seen = 1` ⇒ **every**
  P0/P1 would become a hint. The gate is effectively off in this mode, so it is
  disabled explicitly and `run.json` records `agreement.rule = "disabled"`.
* `exact`: merges only identical `path:pattern:range`; drifted lines stay
  separate ⇒ agreement is **under**estimated.

The gate therefore expects a deduplicated union mode (`llm` or `exact`). An
`unsure` verdict counts **for agreement** as "seen together" without merging
(see § 7.7).

### 7.3 Baseline
Orthogonal: a `known`/`accepted`/`false_positive` P0 never blocks; a `new` P0
below the quorum is a hint. Order in the code: score → baseline → annotate →
blocks. Because `advisory` is computed after the baseline, a finding the
baseline already excludes is **not** reported as a quorum hint: the baseline,
not the quorum, is the reason it does not block.

### 7.4 `--fail-on` wider than P0,P1
The rule applies to **every** priority in `--fail-on`. Anyone who adds `P2` to
`--fail-on` makes P2 quorum-bound too. The default (`P0,P1`) matches the
requirement.

### 7.5 `score` subcommand and gym
Both produce a `ScoredReport` without agreement (`None`) → unchanged. That is
intended: there are no runs there.

### 7.6 `--runs 2`
Quorum = 2/2, i.e. unanimity. That is strict, but correct under ">50 %". The
default remains `--runs 3` (2/3 blocks).

### 7.7 `unsure` verdicts

For *merging*, `unsure` deliberately stays a non-edge: a wrong merge hides a
finding, a missed merge only adds one. For *agreement*, by contrast, `unsure`
counts as "seen together", without merging the findings. A second union-find set
is built over `same` **and** `unsure` edges (`agreement_runs`); every merged
finding inherits the runs of its agreement cluster. That decouples the gate from
the conservative dedup quality without changing the union.

## 8. Decisions taken

1. **Denominator with failed runs**: `runs_completed`, consistent with the
   existing `runs_total`. `run.json` warns when `runs_failed > 0`.
2. **`--dedup off`**: gate disabled, `run.json` carries
   `agreement.rule = "disabled"` and a reason; stderr warns.
3. **`unsure` dedup verdicts**: now count towards agreement (§ 7.7).
4. **SARIF level** for advisory P0/P1: `warning`, plus `properties.advisory`
   and `properties.agreement`.
5. **Exit code**: hints only ⇒ `0`, no separate code.
6. **Configurability**: hard `>50 %`, no switch.

## 9. Test plan

Unit / integration (`src/review/multi.rs`, `tests/`):

* 3 runs, finding in 2/3 → `agreement.quorum == true`, `report.blocks()` true.
* 3 runs, finding in 1/3 → `quorum == false`, `blocks()` false, the finding
  stays in the report and is marked advisory.
* 2 runs, 1/2 → no block; 2/2 → block.
* 4 runs, 2/4 → no block (boundary!), 3/4 → block.
* 1 run → `agreement == None`, behaves as before.
* One failed run: the denominator is the completed runs, `runs_failed == 1` and
  `agreement.warning` is set (also in `run.json`).
* Baseline-aware + quorum combined: a baseline-excluded P0 never blocks and is
  not a quorum hint.
* `--fail-on P0` keeps ignoring P1 findings.
* Artifacts: `findings.jsonl` contains `runs_required`/`agreement_quorum`/
  `advisory`; `review.md` marks hints; the SARIF property is set.
* `merged_runs` collision under `--dedup off`: run sets are unioned.

## 10. Documentation

* `README.md`, section "Repeated runs and deduplication": the gate, the hint
  concept, the table from § 2 and the failed-run warning.
* This document.
* The behavior change (can lower the exit code from 1 to 0) is worth a release
  note in a changelog, should one be introduced.
