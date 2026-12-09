# Working modes: exploration, review, curation

Status: the policy layer and the submission's `facts` block are **gone** (removed from the
submission, the prompts, the gate and the reports). The submission is the rule id, the location, the
evidence, the message and a suggestion; the rule file is the only thing that can block. Priorities,
`--fail-on`, `--policy`, `policies/*.yaml` and the `score`/`policy` subcommands no longer exist, and
the report artefact is `findings.json`. Parts of this document below still describe the policy layer
as if it were present; read them as the history of how the rules replaced it.

- `errwise exploration` exists (`src/exploration.rs`) and writes the artefact described below.
- `errwise review --rules <file>` exists and gates by the rules (`src/rules.rs`). The file is
  validated, its rules are appended to the review prompt, `run.json` records its path, digest,
  version and how many rules can block, and every finding gets a gate decision: the rule's
  disposition, and whether the rule's idiom occurs literally on the lines the finding points at.

  A finding blocks only when both hold. A finding the rules did not route — no `rule_id`, an id the
  file does not contain, or a blocking rule whose idiom is not on those lines — is reported and does
  not block. Every rule derived from a policy arrives in that state, because a policy never named an
  idiom.

  `--fail-on` is gone from `review`: with two levels there is nothing to choose. A run given no rule
  file keeps the historical P0/P1 band and says so on stderr, so an existing pipeline does not go
  silent on the day the flag disappears.
- `errwise curate` exists (`src/curate.rs`), primitive by design. It follows thegan's memory
  principle: one model call, capped material, and the model rewrites the rule file *whole* rather
  than proposing a diff. It reads one or more `exploration.json` plus the current rule file and
  writes a **candidate**; `--write` accepts it. The cheap check runs first: no observations, no call.

  What the model proposes, the harness checks, and every check is reported rather than applied
  silently. A rule must cite the observations it was learned from and they must exist; a rule whose
  observations were all refuted is dropped; a rule that asks to block without naming an idiom is
  demoted to `advisory`; ids must be unique and statements non-empty. Evidence is assembled from the
  cited observations, not written by the model.

  Deliberately out of scope for this first version: the gym, the analysers, and the promotion
  threshold. Nothing here measures a rule — a human reads the candidate.

## Terms

Three commands, three artefacts, three verbs. Nothing else.

| Command | Job | Output | May gate CI? | Model calls |
| --- | --- | --- | --- | --- |
| `errwise exploration` | look at code, write down what was seen | `exploration.json` | **No** | `--runs` (default 3) + dedup + refutation |
| `errwise curate` | turn exploration into rules | rule file (`rules/<scope>-<language>.yaml`), as a diff to accept | No | frontier model, batch |
| `errwise review` | apply the rules | gate file (`review.json`, `review.md`, SARIF) | Yes | 1 |

The point of the split: **the decision to block a build moves out of the run and into a versioned
artefact**. Today the model reports findings, deterministic code scores them, the runs disagree, the
refutation pass retracts some of them, and the user is left holding a report whose priorities do not
mean what they appear to mean. After the split a run either *learns* (exploration) or *applies a
rule* (review). It never does both, and nobody gates on a learning artefact.

Words this document does not use as separate things:

- **"the policy layer"**, `policies/*.yaml` — those priority rules become the *softening conditions
  inside the rule file*. There is no fourth artefact. The current `policies/` files are folded in and
  stop existing as a separate input.
- **"memory"** — the rule file *is* the memory that curation maintains. One artefact, not two.
- **"phase"** — exploration, curation and review are three separate commands, not phases of one run.

## Why exploration output must not be gate-able

Anything that carries a verdict will eventually be used as a gate. That is exactly the failure this
design removes: an exploration run produces high-priority findings that quorum and refutation then
reject, and the user sees severity that does not survive contact with the rest of the pipeline.

So the exploration artefact is decision-free **by construction**, not by a flag:

- no blocking verdict and no severity level: no such field appears here;
- no `exit_code` and no `--fail-on`;
- **no scoring at all**: the run does not apply the policy. Each finding is
  recorded as it was submitted — no priority, no matched rule, no reason — and
  the diagnosis record is named `findings.reported.json`, not
  `findings.scored.json`;
- exit code 0 unless the run itself failed technically.

What it carries instead is *what was seen* and *how uncertain it was*: how many runs reported the
observation, and what the refutation pass said. That is the raw material for distillation. It is
deliberately useless as a gate.

## `errwise exploration`

Renames today's `review repo` / `review diff` with the multi-run defaults unchanged (`--runs 3`,
`--dedup llm`, refutation on). Scopes stay `error-handling`, `reliability`, `all`.

```
errwise exploration repo  --repo . --include 'src/**' --output .errwise/exploration/run-2026-12-08
errwise exploration diff  --base origin/main ...
```

### Output: `exploration.json`

One file, written where `--output` points. Nothing else is required for distillation.

```json
{
  "kind": "errwise-exploration",
  "schema_version": 1,
  "started_at": "2026-12-08T18:45:33Z",
  "finished_at": "2026-12-08T18:48:52Z",
  "scope": "error-handling",
  "prompt_id": "error-handling-v2",
  "prompt_sha256": "sha256:16ee6e95…",
  "model": "deepseek/deepseek-v4.1-flash",
  "mode": "repo",
  "repo": { "head": "18494dd5…", "tree": "sha256:ab9c8cd7…" },
  "runs": [
    { "index": 1, "status": "ok", "units": 2, "duration_ms": 198709, "observations": 3 }
  ],
  "unit_coverage": [
    { "unit": 0, "files": ["src/config.rs"], "reviewed": true }
  ],
  "observations": [
    {
      "id": "obs-0001",
      "fingerprint": "src/config.rs:561:sha256:9f3c…",
      "reported": {
        "path": "src/config.rs",
        "line_start": 561,
        "line_end": 563,
        "quote": "std::fs::read_to_string(model_choice_file())",
        "note": "The I/O error is discarded with .ok(), so an unreadable saved choice looks like no saved choice."
      },
      "derived": {
        "observability":    { "value": "neither", "source": "analyzer:log-search" },
        "test_covers_path": { "value": "unknown", "source": null },
        "recoverability":   { "value": "unknown", "source": null }
      },
      "support": { "runs": [1, 2, 3], "of": 3 },
      "refutation": { "attempted": true, "verdict": "stands", "reason": "…" }
    }
  ]
}
```

### What the model reports, and what the tool derives

The submission today requires nine fields, and one of them is the problem:

```
pattern_id, path, line_start, line_end,
facts { failure_point, failure_effect, data_class, blast_radius,
        exposure, test_covers_path, observability, recoverability },   # 8 free enums, 44 values
evidence, message, suggestion, confidence
```

Eight facts and a `confidence` number are asked of a model that cannot observe any of them.
`blast_radius`, `exposure` and `test_covers_path` are properties of the repository, not of the edit;
the model knows neither the call graph nor the test suite, so it guesses, and the guess is handed to
`Policy::score`, which turns it into a priority. The priority is deterministic; its input is not.
`confidence` is the same artefact as the old evidence rule: generation standing in for verification.

The submission shrinks to what a model can actually be held to:

```
report_finding(path, line_start, line_end, quote, note)
```

- `path`, `line_start`, `line_end`: checked against the file.
- `quote`: checked literally against that line — the one check errwise already implements.
- `note`: one or two sentences of prose. Nothing machine-reads it.

Where does the pattern come from, then? The model still picks it, but from a closed set the project
authored: the `id` of a rule in the rule file. Each rule comes with a written statement the finding
can be held against, and the set of ids is fixed for a given rule file, so the label is stable
between two runs in a way a free taxonomy was not. It is not free of the same weakness in kind: the
model can still pick the wrong rule, and nothing checks that. For measurement and reporting the rule
may also carry the old taxonomy (`gym_labels: [EH02]`), read by the gym and by the report, never by
the gate.

The reason to constrain the choice at all is that the free taxonomy was demonstrably unstable: the
same leak site in the same file came back as `EH12` in one run and `EH10` in another. Two labels for
one defect means two different rules can decide the same finding on two different days.

Everything else moves into `derived`, filled by deterministic analysis and carrying its source:

| Fact | Established by | Needs |
| --- | --- | --- |
| `observability` | does the failure path reach a logger or propagate an error | literal search |
| `test_covers_path` | test discovery mapped onto the reviewed path | test discovery |
| `recoverability` | presence of a retry, backoff or fallback on that path | literal search |

v1 stops there. `exposure`, `data_class` and `blast_radius` are not established because nothing
left in the design decides on them — they only ever drove `P0`/`P1`. `failure_point` and
`failure_effect` are not facts about the repository but about the rule that matched, so the rule
already carries them.

What no analyser establishes stays `unknown`, and `unknown` has one meaning: it softens nothing, so
the rule's own default stands. **A hallucinated fact can therefore no longer make a finding
blocking** — not by asking the model to be more careful, but by removing the field.

Two consequences worth stating:

- This is affordable *because* exploration does not gate. A model that is not required to produce a
  verdict is allowed to say "I don't know", and that is what stops it inventing an answer. The two
  decisions in this document hold each other up.
- The rule set is grown from what was measured rather than from what was assumed to matter: curation
  proposes new softening conditions over the facts an analyser can actually establish.

`confidence` is deleted rather than reduced: nothing in the pipeline may depend on a number the
model produced about its own output.

### What `curate` reads out of it

`support` and `refutation.verdict` are the two labels. They are produced for free, at exactly
the place where the model was unsure — which is why they are worth more than the findings:

- `support.runs` covers all runs and `refutation.verdict == "stands"` → positive label: this shape is real,
  and the model finds it reliably. It does not need a rule (it already works) but it is good
  evidence for a rule's `evidence` block.
- `support.runs` covers fewer than all runs, or `refutation.verdict == "refuted"` → the interesting case. The model was
  unsure. This is the material for a rule: either the rule must make a stable verdict possible, or
  the shape is not a defect and belongs in `benign_twins`.
- `refutation.verdict == "inconclusive"` → do not promote. Record it and wait for more runs.

## The rule file (the contract)

`errwise review` refuses to run without it. The blocking decision lives here, in a file that is
versioned, reviewed and diffable — not in a per-run claim by the model.

Precedence in one line: the rule's `default` decides, an established fact can only soften it, and
`unknown` changes nothing.

```yaml
kind: errwise-rules
version: 3
scope: error-handling
applies_to: ["**/*.rs"]

rules:
  - id: R1
    statement: >
      A configuration accessor must not silently substitute a default. A read or parse failure
      collapsed into a default hides a wrong value behind a normal-looking one.
    gym_labels: [EH02, EH03]           # measurement and reporting only; never read by the gate
    default: blocking                  # blocking | advisory — the gate decision
    idiom_hints:                       # literal text, not a pattern
      - '.parse().ok()'
      - '.unwrap_or('
      - 'let _ = '
    evidence:
      - repo: thegan
        commit: 18494dd
        path: src/config.rs
        lines: 716-721
        learned_in: exploration-2026-12-08
    benign_twins:
      - path: src/config.rs
        lines: 245-260
        why: reports the malformed value via the problems list
```

A rule carries what the gate needs and what curation needs to re-derive it. Measurements do not live
here: the gym result for a rule goes into `curate-report.json`, because it is bookkeeping about a
proposal, not an input to a run.

`gym_labels` exists only so the rule can be measured against the gym answer key and grouped in a
report. It is attached to the rule, so the same defect always lands under the same name — which is
exactly what the model-chosen `pattern_id` failed to guarantee.

`idiom_hints` is the fix for the one miss we observed. In the single-pass run, `web.rs:48-53`
(`timeout_secs`) matched rule R1, but `web.rs:517-522` (`THEGAN_WEB_MAX_CHARS`) — the same shape in
the same file — was missed. After a rule fires, the applier searches its `idiom_hints` literally
within the unit and hands every other occurrence to the model as a candidate. The search is
deterministic; whether the candidate is a finding stays the model's call, because the rules are
prose. That recovers most of the recall the three runs were buying, without two extra passes.

### Two levels, and facts may only soften

There is no `P0`–`P3`. A finding is **blocking** or **non-blocking**, and nothing else.

- Every rule declares `default: blocking | advisory`. That is where the gate decision is authored.
- The conditions carried over from `policies/*.yaml` evaluate top to bottom, first match wins,
  exactly as they do today.
- Those conditions may **only soften**: a `blocking` default can be turned into non-blocking by an
  established fact, an `advisory` default can never be turned into blocking. The gate keeps the
  invariant it has today — it can de-escalate, never escalate.
- `unknown` therefore never blocks and never promotes; it simply leaves the rule's default standing,
  which is the authored decision.

Consequence: most of the old fact vocabulary loses its job. What can soften a rule is listed under
"What the model reports, and what the tool derives"; the rest is not established at all.

## `errwise review`

```
errwise review repo --rules rules/rust-error-handling.yaml --repo . --include 'src/**'
```

- one pass, no `--runs`, no dedup, no refutation;
- `--rules` is mandatory; missing or unreadable is a hard error, not a warning;
- output: `review.md`, `findings.jsonl`, `results.sarif`, `run.json` — these *are* gate-able, and
  only these. The check fails when a blocking finding exists; with two levels there is nothing to
  choose, so `--fail-on` is gone.
- every finding carries the `rule.id` that produced it, so a build failure points at a rule, not at
  a model opinion.
- a `blocking` finding blocks only if an `idiom_hint` of its rule occurs literally in the unit. If it
  does not, the finding is still reported, as non-blocking. So a mis-picked rule id cannot block:
  the anchor has to be there, and it is the same kind of check as the quote.

## `errwise curate`

```
errwise curate --rules rules/rust-error-handling.yaml \
               --from .errwise/exploration/run-2026-12-08/exploration.json \
               --from .errwise/exploration/run-2026-12-05/exploration.json \
               --gym --out rules/rust-error-handling.next.yaml
```

Takes exploration files and the current rule file; writes a candidate rule file plus a report.
It never writes the live rule file unless `--write` is passed, and it never touches a rule without a
written rationale.

Algorithm (in order):

1. **Cluster** observations across all `--from` files by (idiom shape, quoted text, normalised
   location). A cluster keeps every supporting site and its `support`/`refutation` labels.
2. **Classify** each cluster:
   - covered by an existing rule and not refuted → `keep`; extend the rule's `evidence` with the
     new sites.
   - covered by an existing rule but refuted → `narrow`; add the refuted site to `benign_twins`
     with the refutation reason, or tighten `statement`.
   - not covered, high support, not refuted → `propose` a new rule with the sites as evidence.
   - not covered, low support or refuted → `hold`; recorded, not promoted.
3. **Measure** the candidate against the gym (`--gym`): precision and recall over the 141 labelled
   cases. A rule that does not hold or improve the metrics is not promoted, regardless of how good
   the exploration evidence looked. This is the authorisation step, and it is deliberately outside
   the model: quorum and refutation can propose a rule, they cannot accept one.
   Hard rules: **no candidate rule may rest on a refuted observation** — a cluster whose evidence is
   entirely refuted is discarded, and a cluster with a refuted site and surviving sites may become a
   rule only with the refuted site carried as a `benign_twin`. And **a `default: blocking` proposal
   must carry at least one `idiom_hint`**: curation may not propose a blocking rule it cannot
   anchor.
4. **Emit**: `rules/<scope>.next.yaml`, `curate-report.json` (one entry per rule: `keep` |
   `extend` | `narrow` | `propose` | `hold` | `retire`, with evidence and metrics), and a unified
   diff. Accepting the diff is a human or CI action.

Curation is a batch job over accumulated exploration runs, not a step of a single run. A rule
derived from one repository at one commit is overfitted; the evidence block must show where and when
it was learned.

## Refutation's job

Refutation does not disappear with the pipeline split, and it is not only a label generator. Its job
is to **keep false positives out of the rule file** — a wrong observation is expensive exactly once
(refuted, then forgotten), while a wrong rule is expensive every run.

- Its output becomes `verdict` + `reason` per observation: `stands`, `refuted`, `inconclusive`.
- A `refuted` observation may not become a rule. It may become a `benign_twin`, or be dropped.
- An `inconclusive` observation is held, not promoted: recorded, waiting for more runs.
- So a rule drawn by curation is a claim the refutation pass failed to break, across every site it
  was shown — not a claim the model liked.

With the gym deferred for refinement, this is currently the only guard against a false positive
crystallising into a permanent rule. Until the gym can authorise rules, refutation is load-bearing
rather than optional, and its own precision should be measured later with the same care as the
analysers'.

## Provenance, versioning, eviction

- Every rule carries `evidence`: repo, commit, path, lines, exploration id.
- The rule file is versioned like `policies/all.yaml`; `review` records the file's `version` and
  hash in `run.json`, so a build failure is reproducible.
- A rule with no evidence site is not a rule; it is a prompt sentence and is rejected by `curate`.
- `retire` exists: when a rule no longer matches anything and its evidence sites are gone from the
  code, it is dropped rather than accumulating. A rule that fires nowhere in the gym while
  contributing no precision is also a retirement candidate.
- Rules are scoped by `scope` and `applies_to`; a Rust rule is not applied to another language's
  files.

## Evidence behind this design

All from a real Rust codebase, 2026-12-08, model `deepseek/deepseek-v4.1-flash`, scope
`error-handling`, two files (`src/config.rs`, `src/tools/web.rs`):

| Run | Configuration | Findings | Duration |
| --- | --- | --- | --- |
| A | 3 runs, no rules | 4 | 561 s |
| B | 3 runs, + rule file | 9 | 534 s |
| C | 1 run, + rule file | 8 | 147 s |

- A single applied pass (C) covered every independent site of the three-run baseline (A): 4 → 8.
- B and C cover the same sites; C misses exactly one, the second instance of one idiom
  (`web.rs:517-522`). That is the case the `idiom_hints` search is designed to recover.
- A rule file derived from A closed three blind spots a second reviewer had found and errwise had
  not (`config.rs:694-697` empty `XDG_DATA_HOME`, `web.rs:325-331` credential in the URL,
  `web.rs:587` charset ignored) without a false positive on the deliberate reporting paths in the
  same module.
- The same leak site was labelled `EH12` (B) and `EH10` (C): knowledge stable, label not. Hence a
  label bound to the rule rather than chosen freely per run.

## Decisions (2026-12-08)

- **`review` is one pass, no quorum** — and it calls the model, because the rules are prose. There is
  no literal classifier, so the gate is *probabilistic, not deterministic*. Temperature is not
  pinned: these are reasoning models and the provider default is used deliberately. The expectation
  is that a precise rule set carries precision and recall on its own; whether it does is what the
  gym experiment measures. The one hard check that survives is the literal quote: a finding whose
  quote does not exist at the stated line is not a finding. `idiom_hints` broadens what the model is
  shown; it does not decide.
- **Two levels only: blocking and non-blocking.** `P0`–`P3` is retired.
- **A `blocking` finding needs a literal anchor.** The gate blocks only when an `idiom_hint` of the
  matched rule occurs literally in the unit; without that anchor the finding is reported but as
  non-blocking. It follows that a rule with no `idiom_hints` can never block — only advise.
- **Refutation stays, with a new job: keep false positives out of the rule file.** A refuted
  observation may never become a rule, only a benign twin. This is the guard that holds while the
  gym is not yet usable for authorisation.
- **Facts may only soften a rule's blocking default; never harden it.**
- **The budget is per batch, not per run.** A single run is a building block; what matters is what a
  batch adds to the rule file.
- **When in doubt, cut runs, not coverage.** Curation wants breadth: more files with two runs beat
  fewer files with three. The support label already has two states with two runs, and refutation
  supplies the third. Three runs stay the default where the budget allows, but they are the first
  thing to drop.
- **`curate` runs on a frontier model.** Rule authoring is rare and is the one step where the
  quality of the judgement is worth the price; exploration and review stay on the cheap model.
- **`curate` may propose `default: blocking` itself.** It is still an accepted diff: the proposal
  carries its rationale and its metrics. A `blocking` proposal without a gym measurement is written
  as `advisory` with a note, never as `blocking`.
- **How much evidence promotes a rule is unknown.** It is measured, not assumed; see "Finding the
  evidence threshold". Until then the threshold is a parameter, not a constant.
- **`gym_labels` stay.** The rule keeps the old taxonomy for the gym answer key and for grouping the
  report; the gate never reads it.
- **The free taxonomy leaves the submission.** `pattern_id` is gone; the model picks a rule `id` from
  the rule file instead. The model still names something, but from a closed set with a written
  statement behind each entry — and nothing checks that choice either.
- **The priority rules become the softening conditions inside the rule file.** `policies/*.yaml` is
  not a fourth artefact: its fact conditions move in, reduced to what can soften a rule.
- **Rules live per (scope, language) in the errwise repository.** Curation opens a PR; a human merges.
- **Gate file**: rule id, location, rule-file version and hash; fingerprint `path:line:hash(quote)`;
  the baseline stores rule fires, not findings.
- **The submission tool shrinks to what the model can be held to** — location, a literal quote, a
  prose note, and a rule id picked from the closed set. The eight fact enums and `confidence` leave the model's report and move to a
  deterministic `derived` block; see "What the model reports, and what the tool derives".

### Open

- Migration fidelity: the gym answer key is written in the old `EH`/`RE` taxonomy. Folding
  `policies/*.yaml` into the rule file means re-expressing those rules as rule entries with
  `gym_labels`, and then checking that the gym still measures the same thing it measures today.

## Finding the evidence threshold (experiment)

The question "how much evidence promotes a rule" is predictive, and the gym is the instrument that
answers it. What has to be measured is whether the size of a rule's evidence predicts whether the
rule survives the gym.

Sketch:

1. Run `exploration` over a set of repositories with the cheap model, accumulating exploration
   files across several commits — not one run per repository.
2. Run `curate` with the frontier model over that corpus and let it draw the candidate rules.
3. For every candidate, record the evidence features and the gym outcome:

   | Feature | Values |
   | --- | --- |
   | `n_sites` | number of distinct evidence sites |
   | `n_repos` | number of distinct repositories |
   | `support_fraction` | supporting runs / total runs at those sites |
   | `refutation_verdict` | stands / inconclusive / refuted |
   | `met_in_corpus` | further occurrences the literal `idiom_hints` search finds |

   | Outcome | Values |
   | --- | --- |
   | `gym_precision`, `gym_recall` | over the 141 labelled cases |
   | `promoted` | whether the rule was accepted |

4. Set the promotion threshold from the condition under which the evidence features predict
   `promoted`. Report the correlation, not just the resulting constant, so the threshold can be
   revisited when the rule set grows.

Expected shape, to be confirmed or refuted: `n_sites` alone will be a weak predictor — one more
instance of the same idiom is not evidence that the rule is right. `refutation_verdict` and the
precision on the benign twins should carry most of the signal. If that holds, the threshold rests on
negative evidence rather than on counting positive sites.

## Curation model

`curate` is the only step that wants a frontier model.

- exploration is a sampling job — volume and cheap runs are its value;
- review is an application job — it follows a rule file and should be cheap;
- curation is an authoring job: it must decide what a set of observations has in common, which benign
  twins bound it, and whether the result is worth a rule at all. That is where a stronger model
  changes the outcome.

The curation model id goes into each rule's provenance, and the exploration files that produced a
rule stay referenced, so a rule can be re-derived and compared when the curation model changes.

## Cost and cadence

Measured, not estimated. List prices for `deepseek/deepseek-v4.1-flash`: $0.05/M input, $0.48/M
output, $0.018/M cache read. Both runs below reviewed the same two files (~2,000 lines).

| Run | Model calls | Input (cached) | Output | Cost |
| --- | --- | --- | --- | --- |
| exploration, 3 runs | 60 | 760k (667k) | 218k | ~$0.12 |
| review, 1 pass | 16 | 198k (166k) | 79k | ~$0.04 |

Exploration costs about 3× a review pass, not 10×: ~88% of the exploration input is cache-read, and
output is the expensive part in both. A full exploration batch over a 17.6k-line repository lands
near ~$1; a review pass over an ordinary PR diff is well below a cent.

Caveat: neither run wrote a refutation artefact, so the refutation pass is not in these numbers.
Real exploration is somewhat more expensive.

Cadence:

- **`review`: every PR.** It costs nothing and belongs in CI.
- **`exploration`: never in CI, never per PR.** It is sampling, not a check. Run it as a budget-capped
  batch on the default branch (nightly or weekly), or on demand where the rule set is thin — a
  module no rule covers, for example.
- **`curate`: after a batch, not per exploration.** Weekly, or after N new exploration files. It is
  the only frontier-model job, so the most expensive single item, and it runs rarely.

## Backwards compatibility

- `review repo` / `review diff` become `exploration repo` / `exploration diff`. The multi-run
  defaults do not change; the artefacts do (`exploration.json` replaces the scored findings as the
  primary output, and the severity levels leave the artefact).
- Existing `findings.jsonl` / `review.md` move under `exploration/` as secondary output for
  diagnosis, but nothing in them may be used as a gate.
- `--baseline` and `--baseline-aware` move to `review`; `--fail-on` disappears.

## Before implementing

Everything settled is in **Decisions**. Still open:

1. **The gym has to be refined** before it can authorise anything: 141 cases, but only five
   reliability defects for four `RE` patterns. Until then, a rule without a usable measurement is
   promoted as `advisory` only.
2. **Analyser precision.** A softening condition is only as good as the analyser behind it, so
   `observability`, `test_covers_path` and `recoverability` each need their precision measured
   against the benign twins.
3. **Budget per batch.** The cadence is decided above; the number it is capped at is not.
4. **Implementation order.** First step changes artefacts without changing behaviour: emit
   `exploration.json` while `review` still runs today's pipeline, with a rule file v0 generated
   mechanically from the existing `policies/`.
