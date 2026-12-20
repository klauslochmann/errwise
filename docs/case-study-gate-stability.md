# How stable is errwise's gate when the findings are given, and how does it compare to a severity gate?

An engineering report on 15 projects in 7 languages, run with errwise 0.11.0 and Haiku on 2026-12-18
and 2026-12-19. It cost $10.96 in model calls.

This is an internal measurement to guide errwise's development, not a scientific study. There is no
external ground truth: the precision figures rest on labels from a single labeller, the AI assistant
that also ran the study, with no second labeller to check agreement. All runs used one model. Read
the figures as indications, not as established results.

## Summary

- **The gate is stable, but no more stable than a simple severity gate.** A single-call severity
  prompt (no tools; block on high or critical) was run on the same findings with the same model.
  It blocks about as often (22% vs. 21%) and is about as stable:

  | | Block agreement | Kappa | Flip when blocking |
  |---|---|---|---|
  | damage/trigger | 0.91 | 0.73 | 0.35 |
  | severity | 0.92 | 0.77 | 0.30 |

  Stability, given the findings, is not what sets errwise's gate apart.
- **The two gates block different findings, and neither is clearly more precise.**
  - Of the 57 and 66 findings that a majority of passes block, only 18 are the same.
  - On tinyproxy, where every finding is labelled, damage/trigger blocked 24 findings with
    precision 0.67, covering 9 distinct real defects. Severity blocked 12 with precision 0.58,
    covering 5.
  - The 87 findings that only one gate blocks were labelled blind on the other 14 projects. Few of
    them deserve a block under either gate: 5 of 39 for damage/trigger, 6 of 48 for severity.
    Damage/trigger picks more findings that are practically unreachable (11 vs. 3).
  - So the tinyproxy advantage does not carry over to the other projects.
- **The gate decides the same way in 91% of cases.** That is the share of pairs of independent
  damage passes that reach the same block decision for the same finding: 295 findings, 5 passes each,
  15 projects. Fleiss' kappa is 0.73. Damage category and trigger class agree in 86% and 85% of the
  pairs. This matches the earlier tinyproxy measurement (0.87 and 0.90).
- **It holds across languages and kinds of software:** C 0.94, JS/TS 0.92, Java 0.95, Rust 0.91,
  Go 0.81, Python 0.85. The Go and Python figures rest on few findings (37 and 17).
- **The 91% is mostly carried by findings that never block.** Of the 93 findings that blocked at
  least once, 41 blocked in all five passes and 52 wobbled. Among the pairs where at least one pass
  blocks, the decision flips in 35% of the cases. Both numbers belong in any claim about stability.
- **Where it wobbles, the trigger class is the usual cause.** It alone moves in 27 of the 52
  wobbling findings, the damage category alone in 14, and both in 11. Most of the time the trigger
  swings between `normal_use` and `environment_fault`, `dependency_outage` or `contrived`. For the
  category it is `none` against `silent_failure`.
- **Repeating the counter-check is not needed for this measurement.** On tinyproxy it causes at most
  5–10% of the gate flips.
- **A majority vote in the damage pass would help little:** estimated flip rate 0.29 → 0.25 with three
  votes.
- **Sharper wording of the trigger classes did not help.** Of five boundary rules tested, only one had
  a measurable effect, the rule that a single failed exchange with a service is `normal_use`. It works
  by making `dependency_outage` disappear (39 judgements → 1) and blocks about 30% more. That is a
  product decision, not a clarification. Without it the flip rate moved from 0.34 to 0.32.

- **The `misconfiguration` trigger blocks mostly noise.** Of the findings blocked only by
  damage/trigger, the 10 blocked through `misconfiguration` were none worth a block (4 minor, 6
  practically unreachable).

In one sentence: *given the same findings, errwise's gate and a plain severity gate are equally
stable, about 9 decisions out of 10 the same; they block different findings, and these figures do not
show either one as more precise.*

## Question

errwise blocks a finding when the counter-check does not refute it, its damage category is real
damage (data_corruption, data_loss, crash, hang, silent_failure), and its trigger class blocks:
`normal_use` by default, `misconfiguration` together with silent_failure, data_loss or
data_corruption.

The question: if the findings are fixed, how often does the gate take the same decision when the
model is asked again?

This measures the judgement after the review. It does not cover which defects a review finds, which
varies much more (Jaccard 0.42 between two Haiku runs on tinyproxy).

## Method

### Holding the findings and the counter-check fixed

Each project contributes one `findings.json` from an earlier run, and its findings are used as they
are. The counter-check verdict (stands / refuted) is taken from that run and is not repeated.

Why repeating it is not needed: on tinyproxy, pairs of independent full runs that found the same defect
were checked for which step caused a gate disagreement.

| | Pairs | Counter-check agrees | Gate agrees | Gate disagreements | from damage | involving the counter-check |
|---|---|---|---|---|---|---|
| Haiku, 10 runs | 1057 | 94% | 94% | 62 | 59 | at most 3 |
| Terra, 6 runs | 574 | 96% | 86% | 80 | 72 | at most 8 |

Where the counter-check flips, the finding would mostly not have blocked anyway.

### Repeating the damage pass

For every project, `errwise damage` (errwise 0.11.0) was run five times on the same findings.

- Model: `anthropic/claude-haiku-5.5` via OpenRouter.
- No rule files.
- Every pass had its own output directory, so the damage cache never replayed an answer.
- The code was a `git worktree` at the commit the findings were reviewed at (`repo_head` in `run.json`).
- Refuted findings are left out; they never block.
- At most 30 findings per project (random sample, seed 42), so that large projects do not dominate the
  pooled numbers.

### Subjects

| Project | Language | Kind | Commit | Findings from | Findings used |
|---|---|---|---|---|---|
| httpd (support tools) | C | service | 0f73de2daa | Terra, errwise 0.9.1 | 29 |
| rsyslog | C | service | 977de69e42 | Haiku, 0.7.0 | 17 |
| libarchive | C | library | aeee79dcd1 | Haiku, 0.8.0 | 18 |
| e2fsprogs | C | tool | 76b5934a82 | Haiku, 0.7.0 | 27 of 30 sampled from 36 |
| logrotate | C | tool | 4a54194cd9 | Haiku, 0.7.0 | 11 |
| alertmanager | Go | service | e8a62d4ce9 | Haiku, 0.8.0 | 22 |
| rclone | Go | library | ef60470c51 | Haiku, 0.7.0 | 15 |
| kafka (storage) | Java | service | 16b9946b0c | Terra, 0.10.0 | 21 |
| proxydetox | Rust | service | 15ad81125b | Terra, 0.10.0 | 29 |
| etherpad | JS/TS | service | c552ea5145 | Haiku, 0.8.0 | 29 of 30 sampled from 33 |
| qnabot (Lambdas) | JS/TS | serverless | 8c70e3f7d1 | Haiku, 0.9.1 | 30 sampled from 74 |
| middy | JS/TS | library | b5b2dfe321 | Haiku, 0.9.1 | 14 |
| opencode | JS/TS | app | 2856dc5c09 | Haiku, 0.7.0 | 16 |
| borgbackup 1.4.5 (archive, repository, cache, locking, fs) | Python | tool | 1b7d3271d2 | Haiku, 0.11.0 (new) | 11 |
| uvicorn 0.58.0 | Python | service | 31f156ad10 | Haiku, 0.11.0 (new) | 6 |

"Findings used" counts the unrefuted findings that got a damage answer in all five passes.

Because the findings are held fixed, it does not matter which model found them: the Terra findings are
judged by Haiku like the others. Python was missing from the earlier runs, so borgbackup and uvicorn
got one new Haiku review each.

### Metrics

- **Block agreement:** the share of pairs of passes (10 per finding) that take the same block decision.
- **Fleiss' kappa:** block agreement corrected for chance, over the five passes.
- **Always / wobbly / never:** the finding blocks in 5, in 1–4, or in 0 of the 5 passes.
- **Flip when blocking:** among the pairs of passes in which at least one blocks, the share in which the
  other does not. This is the number that shows how stable a blocking decision is.
- **Category / trigger agreement:** the share of pairs with the same damage category, or the same
  trigger class.

## Results

| Project | Language | Kind | Findings | Always | Wobbly | Never | Block agr. | Kappa | Flip when blocking | Category agr. | Trigger agr. |
|---|---|---|---|---|---|---|---|---|---|---|---|
| e2fsprogs | C | tool | 27 | 1 | 3 | 23 | 0.95 | 0.58 | 0.56 | 0.83 | 0.87 |
| httpd | C | service | 29 | 2 | 5 | 22 | 0.92 | 0.67 | 0.44 | 0.97 | 0.84 |
| libarchive | C | library | 18 | 3 | 1 | 14 | 0.98 | 0.92 | 0.12 | 0.81 | 0.90 |
| logrotate | C | tool | 11 | 1 | 1 | 9 | 0.95 | 0.78 | 0.32 | 0.91 | 0.73 |
| rsyslog | C | service | 17 | 0 | 2 | 15 | 0.94 | 0.61 | 0.53 | 0.82 | 0.93 |
| alertmanager | Go | service | 22 | 2 | 6 | 14 | 0.85 | 0.53 | 0.55 | 0.87 | 0.79 |
| rclone | Go | library | 15 | 2 | 7 | 6 | 0.75 | 0.44 | 0.54 | 0.90 | 0.83 |
| etherpad | JS/TS | service | 29 | 2 | 3 | 24 | 0.94 | 0.76 | 0.35 | 0.79 | 0.80 |
| middy | JS/TS | library | 14 | 0 | 3 | 11 | 0.89 | 0.27 | 0.80 | 0.80 | 0.78 |
| opencode | JS/TS | app | 16 | 1 | 4 | 11 | 0.88 | 0.47 | 0.62 | 0.80 | 0.79 |
| qnabot | JS/TS | serverless | 30 | 11 | 5 | 14 | 0.93 | 0.85 | 0.16 | 0.87 | 0.87 |
| kafka | Java | service | 21 | 2 | 2 | 17 | 0.95 | 0.78 | 0.32 | 0.80 | 0.93 |
| borg | Python | tool | 11 | 1 | 2 | 8 | 0.91 | 0.63 | 0.48 | 0.96 | 0.91 |
| uvicorn | Python | service | 6 | 1 | 3 | 2 | 0.73 | 0.40 | 0.57 | 0.73 | 0.93 |
| proxydetox | Rust | service | 29 | 12 | 5 | 12 | 0.91 | 0.82 | 0.16 | 0.95 | 0.89 |
| **C** | | | 102 | 7 | 12 | 83 | 0.94 | 0.73 | 0.38 | 0.87 | 0.86 |
| **Go** | | | 37 | 4 | 13 | 20 | 0.81 | 0.50 | 0.54 | 0.88 | 0.80 |
| **JS/TS** | | | 89 | 14 | 15 | 60 | 0.92 | 0.76 | 0.31 | 0.82 | 0.82 |
| **Python** | | | 17 | 2 | 5 | 10 | 0.85 | 0.54 | 0.53 | 0.88 | 0.92 |
| **all** | | | **295** | **41** | **52** | **202** | **0.91** | **0.73** | **0.35** | **0.86** | **0.85** |

Mean over the 15 projects: block agreement 0.90, kappa 0.63, flip when blocking 0.43.

Projects differ a lot. libarchive, qnabot and proxydetox are very stable (kappa 0.82–0.92). middy
(0.27) and rclone (0.44) are not. Projects with few blocking findings get a low kappa from a handful
of wobbling ones, which is why kappa and the flip rate swing more per project than the block agreement.

### Why the wobbling findings flip

Of the 52 wobbling findings, the decision moves because of:

| Cause | Findings |
|---|---|
| the trigger class alone (blocking vs. not blocking trigger) | 27 |
| the damage category alone (real damage vs. none) | 14 |
| both | 11 |

Which classes they swing between:

- **Trigger:** `normal_use` / `environment_fault` 12, `normal_use` / `dependency_outage` 8,
  `normal_use` / `contrived` 6, the rest involve `misconfiguration`.
- **Category:** `none` / `silent_failure` 13, `none` / `crash` 4, `none` / `data_corruption` 3,
  `none` / `data_loss` 2, mixes of three classes 3.

The five passes usually describe the trigger in nearly the same words and still pick different
classes. The same failure is seen, and only its classification is open. Recurring grey zones:

- Errors a user causes: permission denied, a dangling symlink, end of input (Ctrl-D).
- A single bad answer from a peer: a garbled 2xx body, a proxy error page, a dropped connection.
- State the program wrote itself that turns out damaged: a checkpoint, an index, a DBM file, an undo
  file.
- A limit reached only because the defect leaks.
- A kernel without a feature.

How often a wobbling finding blocked: once 18, twice 18, three times 10, four times 6.

### Would a majority vote in the damage pass help?

This is estimated from the measured block rate p of each finding. A majority of m independent passes
blocks with the binomial probability of more than half of them blocking.

| Damage passes per finding | Block agreement | Flip when blocking |
|---|---|---|
| 1 | 0.93 | 0.29 |
| 3, majority | 0.94 | 0.25 |
| 5, majority | 0.95 | 0.22 |

The binomial estimate for one pass (0.93 / 0.29) comes out a little more optimistic than the measured
0.91 / 0.35. The wobbling findings sit near p = 0.5, where voting does not settle them. A vote would
triple the cost of the damage pass for a small gain.

## Baseline: a primitive severity gate

### Setup

Many LLM review tools rank findings by a severity level and block above a threshold. That approach
was run on the same 295 findings, with the same model (`anthropic/claude-haiku-5.5` via OpenRouter),
the same counter-check verdicts held fixed, and five passes per finding.

- One call per finding, without tools. The call contains the finding's message and suggestion, the
  code from 40 lines before to 40 lines after the finding's range, and 5 lines around each evidence
  line in another file.
- The system prompt:

  > You are a senior engineer reviewing a reported defect in error handling or reliability. Rate its
  > severity on this scale:
  > - critical: causes data loss, data corruption, a security breach or an outage in production use.
  > - high: causes wrong results, crashes or hangs that users are likely to hit.
  > - medium: wrong behaviour only under unusual conditions, or noticeably degraded error reporting.
  > - low: minor, cosmetic, or unlikely to matter.
  >
  > Answer with one JSON object and nothing else: {"severity": "critical" | "high" | "medium" | "low",
  > "reason": "<one sentence>"}

- Two thresholds: block on high or critical, and block on critical only.
- The calls cost about a fifth of a damage pass, since there is no agent loop.

### Stability

| Gate | Block rate | Always | Wobbly | Never | Block agr. | Kappa | Flip when blocking |
|---|---|---|---|---|---|---|---|
| damage/trigger (0.11) | 21% | 41 | 52 | 202 | 0.91 | 0.73 | 0.35 |
| severity high+ | 22% | 42 | 48 | 205 | 0.92 | 0.77 | 0.30 |
| severity critical | 2% | 0 | 12 | 283 | 0.98 | 0.52 | 0.64 |

Severity labels over all passes: medium 1085, high 296, low 64, critical 30.

At nearly the same block rate, the severity gate is as stable as the damage/trigger gate, slightly
more by kappa and flip rate. "Critical only" blocks almost nothing: its high agreement is trivial,
and its kappa and flip rate are poor.

Per language (kappa / flip when blocking, block rate in brackets):

| Language | damage/trigger | severity high+ |
|---|---|---|
| C | 0.73 / 0.38 (12%) | 0.81 / 0.26 (20%) |
| Go | 0.50 / 0.54 (25%) | 0.62 / 0.46 (22%) |
| JS/TS | 0.76 / 0.31 (23%) | 0.79 / 0.29 (21%) |
| Java | 0.78 / 0.32 (12%) | 0.71 / 0.36 (24%) |
| Python | 0.54 / 0.53 (21%) | 0.82 / 0.29 (7%) |
| Rust | 0.82 / 0.16 (50%) | 0.76 / 0.25 (41%) |

### What they block

Counting a finding as blocked when at least 3 of its 5 passes block:

- damage/trigger blocks 57 findings and severity high+ blocks 66;
- only 18 findings are blocked by both;
- 39 are blocked only by damage/trigger, and 48 only by severity.

On tinyproxy, the damage pass and the severity call were each run once on three hand-labelled review
runs (31 known real defects):

| Gate | Blocked | Real | Theoretical | Debatable | Precision | Distinct real defects |
|---|---|---|---|---|---|---|
| damage/trigger (0.11) | 24 | 16 | 3 | 5 | 0.67 | 9 |
| severity high+ | 12 | 7 | 3 | 2 | 0.58 | 5 |
| severity critical | 1 | 0 | 1 | 0 | 0.00 | 0 |

Where the two gates disagree on a finding:

- blocked only by damage/trigger: 12 real, 2 theoretical, 3 debatable;
- blocked only by severity: 3 real, 2 theoretical.

19 real findings are blocked by neither gate.

The severity gate reads less code, but it is told the same thing a reviewer would be told: the
finding and its surroundings. A severity variant that can read further, as the damage pass does, was
not tested.

The severity prompt names the same kinds of damage that errwise treats as real (data loss, data
corruption, crashes, hangs) and asks for "production use" or failures "users are likely to hit". It
has no trigger classes, no `misconfiguration` rule and no counter-check of its own. The comparison
therefore tests whether splitting the judgement into damage category and trigger class adds anything,
not damage/trigger against a prompt that says nothing about damage.

### Labels of the disputed findings

The 87 findings that a majority of passes block under only one gate (39 damage/trigger, 48 severity)
were labelled on the 14 projects other than tinyproxy.

- **Blind:** the labeller saw the finding's message, suggestion, code and evidence, shuffled. The
  gate, the damage answers, the severity answers and the counter-check verdict were hidden until all
  87 had a label.
- **Labeller:** the AI assistant that ran the study, not a human. It knew errwise's blocking
  criterion, and earlier in the study it had looked at some of the wobbling findings.
- **Criterion:** errwise's own. Labels:
  - block: real damage in normal use;
  - minor: a real defect with limited effect, or one that needs an I/O error, a full disk, a
    database failure or on-disk corruption;
  - theoretical: practically unreachable;
  - false: not a defect.

| Blocked only by | Findings | block | minor | theoretical | false |
|---|---|---|---|---|---|
| damage/trigger | 39 | 5 (13%) | 23 | 11 (28%) | 0 |
| severity high+ | 48 | 6 (12%) | 38 | 3 (6%) | 1 |

The findings blocked only by damage/trigger, by the trigger class most passes gave:

| Trigger class | Findings | block | minor | theoretical |
|---|---|---|---|---|
| `normal_use` | 29 | 5 | 19 | 5 |
| `misconfiguration` | 10 | 0 | 4 | 6 |

What the two gates got right where they disagree:
- **damage/trigger:** configuration files that cannot be read are skipped silently; archive entries
  that cannot be read are dropped with exit status 0; streamed model output gets the literal text
  `undefined`.
- **severity:** server failures that exit with status 0; an error reply from a proxy that ends an
  export as a success with a partial file; a crash on the first request when a supported setting is
  on; a hang when a download fails part-way.

Both lists are of the same kind. Most of what either gate blocks on its own is a real but limited
defect.

The labels lean towards errwise's criterion, which should favour damage/trigger. Even so,
damage/trigger did not come out ahead.

## Follow-up: can sharper class boundaries reduce the wobble?

### The rules

Five rules were added under the trigger classes in `prompts/damage.md`, in a variant that was
measured and not adopted:

1. Permission denied, a missing or vanished file, a dangling symlink, end of input and a platform
   without a feature are `normal_use`. `environment_fault` is the machine failing (EIO, ENOSPC, limits,
   memory). When both are named, the ordinary one decides.
2. A single failed exchange with a working peer or service (one dropped connection, one timeout, one
   error page, one malformed response) is `normal_use` when it already does the damage.
   `dependency_outage` needs the service down beyond the client's retries.
3. Damaged state the program wrote itself is `environment_fault`, unless the program writes it damaged
   in ordinary operation. A malformed file a user supplies stays `normal_use`.
4. A limit that runs out only because the defect leaks is `normal_use`.
5. An embedded database (SQLite, DBM) is a file, so its errors are `environment_fault`. A database
   server is a dependency.

### Test set

The 52 wobbling findings plus 50 randomly chosen stable ones as a control (8 of them always blocking).
Each set was run five times per prompt.

### First comparison, and why it overstated the gain

The first run compared the new prompt with the five passes the test set had been selected from.
Against those, the wobbling group improved from flip rate 0.76 to 0.39, and 8 control findings lost
their stable decision.

Both effects are partly selection: findings chosen because they wobbled in five passes wobble less in
the next five even with the same prompt, and stable ones wobble more (regression to the mean). A fair
comparison needs fresh passes of the old prompt on the same findings.

### Fair comparison

Both prompts ran fresh, five passes each, on the same 102 findings. "New" includes a sharpened rule 2:
a network failure counts as `normal_use` only when one failure already does the damage, and
`dependency_outage` covers any damage that needs more than one failed exchange.

| Group | Prompt | Always | Wobbly | Never | Kappa | Flip when blocking | Trigger agr. | Blocks per pass |
|---|---|---|---|---|---|---|---|---|
| 52 wobbly | selection passes | 0 | 52 | 0 | −0.05 | 0.76 | 0.64 | 21.6 |
| 52 wobbly | old, fresh | 3 | 37 | 12 | 0.30 | 0.58 | 0.75 | 21.6 |
| 52 wobbly | new | 17 | 30 | 5 | 0.37 | 0.39 | 0.87 | 32.0 |
| 50 control | selection passes | 8 | 0 | 42 | 1.00 | 0.00 | 0.88 | 8.0 |
| 50 control | old, fresh | 7 | 3 | 40 | 0.88 | 0.18 | 0.86 | 8.2 |
| 50 control | new | 8 | 4 | 38 | 0.88 | 0.17 | 0.90 | 10.6 |

Trigger classes over all judgements:

| Prompt | normal_use | environment_fault | contrived | misconfiguration | dependency_outage |
|---|---|---|---|---|---|
| old, fresh | 226 | 152 | 41 | 52 | 39 |
| new | 323 | 113 | 43 | 30 | 1 |

Estimated for all 295 findings (control weighted by 243/50):

| | Block agreement | Flip when blocking |
|---|---|---|
| old, fresh | 0.914 | 0.34 |
| new | 0.915 | 0.26 |

The gain is real but about half what the first comparison showed. It comes with about 30% more blocks,
and `dependency_outage` all but disappears: the model treats every network failure as a single
exchange, even with the sharpened wording.

### Which rule does the work

The new prompt without rule 2 was run on the 15 findings that had `dependency_outage` under the old
prompt:

| Prompt | dependency_outage judgements | Blocks per pass | Wobbly | Flip when blocking | Trigger agr. |
|---|---|---|---|---|---|
| old | 39 | 4.0 | 8 | 0.62 | 0.57 |
| with rule 2 | 1 | 9.6 | 1 | 0.06 | 0.95 |
| without rule 2 | 26 | 5.4 | 8 | 0.58 | 0.64 |

Estimated for all 295 findings, the flip rate when blocking is 0.34 with the old prompt, 0.26 with rule
2, and 0.32 without it. Almost the whole gain came from rule 2. Rules 1 and 3–5 hardly change
anything: the boundary between `normal_use` and `environment_fault` does not get more stable through
wording.

### Precision check

To see whether the new rules block wrong things, the damage pass was rerun with the old and the new
prompt on three hand-labelled tinyproxy runs (31 known real defects). Both blocked 24 findings over
the three runs, covering the same 9 real defects. Precision was 0.67 with the old prompt and 0.58 with
the new one: two real hits fewer, within the noise of one pass per prompt.

tinyproxy has hardly any network dependencies, so this check says nothing about the extra blocks rule
2 causes.

## Follow-up: why block-worthy defects are not blocked

A later study (`case-study-specialised-reviewer.md`) found that the gate blocks only about half of the
block-worthy defects the review finds. This follow-up reads the damage judgements of 18 block-worthy
defects: 11 from the labelled disputed findings above and 7 from proxydetox. The damage category was
mostly right. The defects were not blocked because the model reasoned about the trigger in four
recurring, general ways:

1. It named the most exotic trigger instead of the ordinary one: a file-descriptor limit or a full
   disk instead of a port in use or a missing write permission.
2. It called ordinary machine state an `environment_fault`, for example the content of the
   platform's certificate store.
3. In network software it called a single failed call to a service a `dependency_outage`.
4. It called a failure `none` because an error was reported, although the program fails at its own
   job on a valid request. It also applied the rule "a command-line program that exits non-zero is
   not a crash" to a long-running proxy server.

`prompts/damage.md` was changed to correct these as general guidance, not as patterns:

- Of several triggers, name the one a user meets first in everyday use.
- A machine whose state differs from what the code expects has not failed: files, permissions,
  certificates, ports and settings vary, and meeting them is `normal_use`.
- A reported failure is `none` only when the caller can act on it.
- The command-line exception does not cover servers, daemons and request handlers.
- Do not reach for a rarer trigger to get a severer category.

Point 3 was tested as a separate variant (a single failed call in network software is
`normal_use`), because it changes what errwise blocks. That is the product question raised by rule 2
above.

Test: the 18 block-worthy defects and 40 labelled control findings (minor or theoretical), drawn
at random from the disputed findings and proxydetox. Haiku, `errwise damage`, refutation fixed to
"stands", 3 passes per variant and 6 for the old prompt. The success criterion was fixed in advance:
the block rate on block-worthy defects rises clearly above 56%, and at most 3 more control findings
are blocked by majority.

| Prompt | Block-worthy judgements blocked | Block-worthy defects blocked by majority (of 18) | Control findings blocked by majority (of 40) |
|---|---|---|---|
| 0.11.0 (6 passes) | 57% | 9 | 14 |
| New wording without the last rule | 76% | 13 | 19 |
| Same, plus the network rule | 83% | 15 | 20 |
| **New wording (adopted)** | **78%** | **14** | **17** |

- The adopted wording meets the criterion: 3 more control findings are blocked.
- One of the 3 is a label error. The certificate-store panic in proxydetox was labelled minor here but
  block in the later study, where it was checked against the library: the panic fires on any error
  loading the store.
- Another is a failed unlink of a temporary upload file in etherpad, which ends a server process through an
  unhandled rejection. That block is defensible.
- The network rule blocks 1 more block-worthy defect and 3 more control findings than the adopted
  wording. It was not adopted.
- Two block-worthy defects stay unblocked in every variant. Both are servers that exit 0 after an
  error. The model keeps naming a descriptor limit on accept as the trigger and does not find the
  bind failure at start-up. That is a search problem the wording does not reach.
- The three new variants differ by less than the noise of 3 passes. Only the distance to the 0.11.0
  prompt is clear.

## Conclusions

1. Given fixed findings, the gate is stable for most findings: 91% agreement, kappa 0.73, the same
   across 15 projects and 7 languages. A plain severity gate is just as stable, so stability alone
   is no argument for the damage/trigger approach.
2. The instability is concentrated in about a third of the findings that ever block. They sit on a real
   boundary, mostly whether a failure happens in normal operation.
3. Neither voting nor sharper wording removes that boundary. The one lever that worked merges
   `dependency_outage` into `normal_use`, which changes what errwise blocks. If that is wanted, it
   should be decided as a product question and checked on labelled network defects, not adopted as a
   stability fix.
4. errwise keeps the trigger classes of 0.11 unchanged; the boundary rules were not adopted. The
   wording of `prompts/damage.md` was later corrected for four general reasoning errors behind
   missed blocks (see the follow-up). That raised the share of blocked block-worthy judgements from
   57% to 78%, at the cost of 3 more blocked control findings out of 40.
5. These measurements do not show damage/trigger to be more precise than a severity gate. On
   tinyproxy it blocked more real defects. On the 87 disputed findings from the other projects, both
   gates were equally weak, and damage/trigger blocked more findings that are practically unreachable.
   What damage/trigger does offer is a stated reason for each decision: a damage category and a
   trigger that a user can check and argue with. Whether that helps users was not measured.
6. The `misconfiguration` trigger is a candidate for change. None of the 10 disputed findings it
   blocked deserved a block.
7. A claim that damage/trigger is better would need a different study: defects confirmed from
   outside (for example from fix commits), human labellers with measured agreement, more than one
   model, and recall as well as precision.

## Limitations

- One model (Haiku) and five passes per finding.
- The findings come from different errwise versions (0.7.0–0.11.0) and from two review models; they
  were all judged by errwise 0.11.0.
- Python (17 findings) and Go (37) are thin.
- Only the damage pass was repeated. The counter-check was held fixed, justified by tinyproxy data from
  one project.
- The boundary rule experiment used a test set selected from the main study and a weighted
  extrapolation to all 295 findings.
- The precision checks cover one C project and one pass per prompt or gate, plus 87 disputed findings.
  The 87 were labelled by an AI, not a human, by one labeller only, and against errwise's own criterion.
  How much a second labeller would agree was not measured.
- Nothing here measures recall: real defects that neither gate blocks, or that the review never
  found, are outside the study.
- The severity baseline is one prompt, without tools. Another wording or code access could change
  its stability and what it blocks.

## Cost

All model calls went through OpenRouter.

| Step | Cost |
|---|---|
| Main study: 75 damage passes on 15 projects | $4.34 |
| Python reviews (borgbackup, uvicorn) | $0.21 |
| Boundary rules, first comparison (102 findings × 5) | $1.65 |
| Precision check on tinyproxy (3 runs × 2 prompts) | $0.50 |
| Fair comparison (102 findings × 5 × 2 prompts) | $3.42 |
| Without rule 2 (15 findings × 5) | $0.23 |
| Severity baseline (295 findings × 5, tinyproxy 3 runs) | $0.61 |
| **Total** | **$10.96** |

The follow-up on missed blocks (58 findings, 4 prompt variants, 15 passes in all) cost a further $2.47.

The earlier tinyproxy stability runs used here for the counter-check analysis cost $4.63 on
2026-12-16 and are not included.

## Reproduction

- **Damage passes:** one pass is
  `errwise damage --findings <findings.json> --repo <checkout at repo_head> --provider openrouter --model anthropic/claude-haiku-5.5 --output <fresh dir>`.
  - Run it five times per project, each time into a new output directory, so that the damage cache
    starts empty.
  - Refuted findings get no damage call.
- **Main analysis:** a finding blocks in a pass when `damage.category` is real damage and
  `damage.trigger_blocks` is true. Findings are matched across passes by path, line range and
  message, and the metrics follow the definitions above.
- **Counter-check share:** pairs of independent full review runs on tinyproxy 0e45a4f are matched to
  the same hand-labelled defect. For each pair in which the gate disagrees, it is checked whether the
  counter-check verdict, the damage labels, or both differ.
- **Boundary rules:** the five rules were inserted after the trigger class list in
  `prompts/damage.md` of 0.11.0, and the binary was rebuilt.
- **Severity baseline:** one chat completion per unrefuted finding, with the prompt and the code
  excerpt described in the baseline section, and without tools. A finding blocks when the answer is
  high or critical.
