# Errwise — technical reference

This is the reference for the current tool. The design notes and the measurement campaigns it grew
out of live under [`Legacy/`](Legacy/) and describe earlier revisions; where the two disagree, this
file and the binary describe what the tool does now.

Errwise finds error-handling and reliability defects in a code review with an LLM. Its one rule
throughout: **the model reports sites, and a rule file decides what blocks a build.** The model never
assigns a severity, and nothing it says alone stops a merge.

## Pipeline

Two commands, three stages:

| Stage | Command | Artefact | Gates CI? |
| --- | --- | --- | --- |
| first review | `errwise review repo\|diff` without `--rules` | `findings.json` and the rest | yes, on damage alone |
| curation | `errwise curate` | a rule file (candidate; a human accepts it) | no |
| review | `errwise review repo\|diff --rules <file>` | `review.md`, `findings.json`, `results.sarif`, `run.json` | yes |

`curate` reads the `findings.json` a review writes, with each finding's refutation verdict and damage
category. It still reads an `exploration.json` from the deprecated `exploration` command. `--from` takes
one or more files and repeats; a quoted pattern is expanded by errwise (`--from
'~/runs/*/findings.json'`: `*` within one directory, `**` across directories, `{a,b}` alternatives).
A pattern that matches nothing is an error.

Until 0.9.0 a separate `errwise exploration` wrote the material for curation. A review without
`--rules` sees the same and adds the damage pass, so `exploration` is deprecated: it is hidden, prints
a warning and is removed in 0.11.

## Install

Linux and macOS, no root:

```sh
curl -fsSL https://raw.githubusercontent.com/klauslochmann/errwise/master/install.sh | sh
```

The installer detects the platform, downloads the release archive, verifies its SHA-256 and installs
to `~/.local/bin`. `ERRWISE_INSTALL_DIR` changes the directory, `ERRWISE_VERSION` pins a tag. A
missing or mismatched checksum aborts the install; there is no unverified fallback. The Linux
binaries are statically linked against musl.

From crates.io or from source needs Rust 1.96+:

```sh
cargo install errwise
```

or

```sh
git clone https://github.com/klauslochmann/errwise.git
cd errwise
cargo install --path .
```

Runtime requirements: Git (for `review diff`/`review repo`), an OpenAI or OpenRouter API key, and a
model that supports tool calling. A review round must be a tool call; free-form answers are never
parsed.

## Commands

### `errwise review repo|diff`

The only command a CI job runs. It applies a rule file and gates.

```sh
export OPENROUTER_API_KEY=...

# whole repository
errwise review repo --rules errwise-rules.yaml \
  --repo . --scope error-handling --include 'src/**/*.rs' \
  --provider openrouter --model deepseek/deepseek-v4.1-flash --runs 3

# a pull request
errwise review diff --rules errwise-rules.yaml \
  --repo . --base origin/main --head HEAD \
  --provider openai --model gpt-5.1 --runs 1
```

Key flags and defaults:

| Flag | Default | Meaning |
| --- | --- | --- |
| `--rules` | none | the project rule file. A rule that names a damage category makes its findings block (see [The gate](#the-gate)) |
| `--scope` | `error-handling` | `error-handling` (EH01–EH12), `reliability` (RE13–RE16) or `all` |
| `--include` / `--exclude` | `**` / built-in list | globs; repeatable; the glob matches whole paths |
| `--runs` | `3` | independent reviews merged by the union; `1` is the cheap single pass |
| `--dedup` | `llm` | `llm`, `exact` or `off` |
| `--refute` | `all` | `all`, `blocking` or `off` |
| `--damage-model` | review model | model for the damage classification every review runs (see [Damage category](#damage-category)) |
| `--units` | `plan` | `plan`, `pack` or `off` — how a repo run is split |
| `--unit-bytes` / `--unit-files` | `65536` / `0` (no cap) | unit size bounds |
| `--unit-parallel` / `--refute-parallel` | `5` / `5` | concurrency |
| `--max-steps` | `1000` | model rounds per review, the primary cost control |
| `--max-file-bytes` | `200000` | largest file to review |
| `--strict` | off | confine the read tools to the reviewed files |
| `--baseline` / `--baseline-aware` | — | only `new` findings block |
| `--extend-prompt` | — | append project rules to the built-in prompt |
| `--verify-with-tests --unsafe` | off | a model writes and runs a test per finding — **gives it a shell**, see [Verification with tests](#verification-with-tests) |
| `--integrate-tests --unsafe` | off | the same, but each test is added to the project's own suite and delivered as a patch, see [Tests in the project's suite](#tests-in-the-projects-suite) |

Exit codes:

- `0` — completed, no blocking finding.
- `1` — at least one blocking finding.
- `2` — a technical failure: an error, a run that failed, or a counter-check that returned no
  verdict. A failed review is never reported as a clean pass.

A failure late in a run does not throw away what the run already found. When some units of a review
(or some of the `--runs`) fail, the findings of the ones that completed are still written to the
usual result files (`findings.json`, `review.md`, `results.sarif`, `run.json`), `run.json` says
`"status": "partial"`, `coverage.json` lists the unreviewed files as skipped, an `error.json` names
the failed units, and the exit code is `2`. Only when nothing completed is there no result file.

### `errwise exploration repo|diff` (deprecated)

Deprecated in 0.9.1 and removed in 0.11: run `errwise review repo|diff` without `--rules` and curate
its `findings.json`. Until then the command still works, and prints a warning.

Reads code and writes observations. It carries **no verdict** and never exits non-zero for a finding.
It exits `2` only for a technical failure: when a run or a unit failed, `exploration.json` is still
written from what completed, and the exit code says the exploration is incomplete.

```sh
errwise exploration repo --repo . --include 'src/**' \
  --provider openrouter --model <model> --output .errwise/exploration
```

`exploration.json` records, per observation, what was reported and how uncertain the runs were: how
many runs reported it (`support`) and what the counter-check said about it. It is deliberately useless
as a gate — anything that carries a verdict will eventually be used as one.

### `errwise curate`

Turns one or more findings files plus the current rule file into a **candidate** rule file. `--from`
repeats, so the findings of many runs are one curation's material; an `exploration.json` from the
deprecated command is still read and can be mixed in. Each finding goes to the model with its
refutation verdict and the damage category the damage pass named.

The same report from different material files (same path, overlapping lines, same quote) is merged
into one observation that records how often it recurred. When the material fits `--max-material-bytes`
(64 KB), one model call rewrites the file whole. When it does not, it is split into batches:

- one call per batch (`--jobs` at a time, on `--map-model` if given) proposes candidate rules,
  citing only observations of its own batch;
- one call on `--model` merges the candidates into rules, citing candidates, never observations;
  the harness expands each rule into the observations of the candidates it merges;
- an existing rule the merge does not name is kept as it is.

Every accepted call is cached in `--cache-dir` (`.errwise/curate-cache`), so a rerun after a
failed batch pays only for that batch.

**Questions.** The call that writes the final rule set may ask the user where the code does not
settle a point (is a pattern intended, would the project ship it, how far does a rule reach, which
of two conflicting observations is right). errwise itself asks about every rule that rests on a
single report: a practice, or a one-off bug? With questions open, no candidate is written. The
proposals and questions go to a session file (`<candidate>.session.yaml`, or `--session`):

```yaml
questions:
- id: q1
  rule_id: atomic-artifact-replacement
  question: What must the rule require?
  options:
  - {key: a, label: "Unique temp file + rename + fsync of the parent directory", effect: accept}
  - {key: b, label: "Unique temp file + rename only", effect: revise}
  answer: b        # the key of an option, or your own words
```

`errwise curate --resume <session>` applies the answers. An option with a fixed effect (`accept`,
`keep_damage`, `no_damage`, `drop`) is applied without a model call. `keep_damage` keeps the rule's
damage category even on a single report, `no_damage` removes it. An answer in your own words, or an
option whose effect is `revise`, reruns the final call with every decision in its prompt; the batch
calls are cached, so only that call is paid again. A rewrite can change the rules a great deal, and
questions still open before it are replaced by the new round's. Once no question is open, the
candidate is written. A resume refuses material or a rule file that changed since the session
started. `--no-questions` asks nothing and writes the candidate in one go, for runs nobody answers.

**Dialogue.** In a terminal (`--dialog auto`, the default, when stdin and stdout are one), the open
questions are asked one at a time instead of only being written to the file: first those whose
options all have a fixed effect, then those that may rewrite the rules; within each, the rules with
the most reports first. Each question shows its rule, its damage category and evidence; `m` lists every
report the rule cites with its note, `s` skips, `q` quits, and any text that is not a key is an
answer in your own words. Every answer is saved to the session file at once. After the last
question the answers are applied as `--resume` applies them, and a rewrite that asks new questions
asks them in the same dialogue, until nothing is open. `--dialog never` keeps the file-only flow;
`--dialog always` runs the dialogue on any stdin.

**Guidance.** When a session ends in a candidate, its decisions are added to the project's guidance
file, `errwise-guidance.yaml` (or `--guidance`), which is meant to be committed and reviewed like
code. Every curation reads it, whatever its scope:

- the final call is told every entry, so a rule the user dropped does not come back under another
  id or wording, and a settled point is not asked again;
- an entry with a fixed effect (`drop`, `keep_damage`, `no_damage`) on a rule id is applied to a proposal
  with that id, before the current session's decisions, which win;
- a question the guidance answers, or a single-report rule it decided, is not asked again.

Edit or delete an entry to change a decision. `--no-guidance` neither reads nor adds to the file.

```sh
errwise curate --rules errwise-rules.next.yaml \
  --from .errwise/first/findings.json \
  --from .errwise/findings.json \
  --provider openrouter --model <model>
```

What the model proposes, the harness checks, and every check is reported rather than applied
silently:

- every rule must cite the observations it was learned from, and they must exist;
- a rule whose observations were all refuted is dropped;
- a rule loses its damage category when the damage pass classified every finding it stands on and
  found damage in none of them (`damage_unsupported`), unless you confirmed it;
- ids must be unique and statements non-empty;
- evidence is assembled from the cited observations, not written by the model.

A file that is neither an exploration nor a findings file is a hard error; a run record is refused
with a pointer to the findings file it wraps.

A missing/unreadable input or an empty set of rules is a hard error. Nothing measures a candidate
yet — a human reads it.

### `errwise validate`

Checks a findings file against the strict schema and the source evidence, offline, without an API
key:

```sh
errwise validate --input findings.json --repo .
```

It defaults to `--scope error-handling`; pass the scope that produced the input.

### `errwise baseline`

```sh
errwise baseline create --input .errwise/findings.raw.json \
  --output .errwise-baseline.json --scope error-handling
```

Baseline states are `new`, `known`, `accepted` and `false_positive` (`changed` is still read from
older files but no longer assigned). With `--baseline-aware`, only `new` findings can block. A finding
that disappears from a later scan produces a `fixed` entry in `baseline-diff.json`.

A model's finding moves between runs: an edit above it shifts its lines, and the next run words the
message differently. So a finding matches a baseline entry, one to one and nearest first, by the first
of: the same fingerprint (`path:line_start-line_end`); the same path and a shared evidence quote,
whitespace collapsed; the same path and overlapping lines. The last two also need the same `rule_id`
when both name one. The message is never compared. Baselines written by older versions carry no
quotes and match by fingerprint and overlap only; recreate them to get the quote match. Treat a
baseline as a review aid, not proof of a fix.

### `errwise gym`

A synthetic benchmark with a known answer key (seeded defects plus deliberate benign twins).

```sh
errwise gym prepare --repo-dir .errwise-gym/repo
errwise gym run --repo-dir .errwise-gym/repo --output .errwise-gym/review \
  --scope reliability --provider openrouter --model <model> --runs 1
errwise gym score --input .errwise-gym/review/findings.json
```

`gym run` grades only the selected scope; `gym score` defaults to `all`. Scoring is offline and
deterministic. See [`Legacy/gym.md`](Legacy/gym.md) for the corpus and for the per-model numbers
(`gpt-6-sol` 63/78 found, precision 1.000; `gpt-6-luna` 54/78, precision 1.000, on the hardened
corpus).

### `errwise health`

One forced tool call that answers whether the configuration works at all, with a classified failure
rather than "the request failed":

```sh
errwise health --provider openrouter --model deepseek/deepseek-v4.1-flash
```

The API key is reported by variable name, length and a truncated SHA-256 — never by value. Exit `0`
when the probe answered, `2` otherwise. `--timeout` (default 60 s) bounds the whole probe. The probe
is one call: it does not retry unless `THEGAN_RETRIES` is set.

## The rule file

A rule file is the project's own review rules, written down once.

```yaml
kind: errwise-rules
version: 1
scope: error-handling
applies_to: ["**/*.rs"]
damage_categories:             # optional: the project's own, on top of the built-in ones
  - id: privilege_escalation
    description: a user gains rights the policy does not grant them
damage_notes:                  # optional: what the damage pass should know about these files
  - A failed write to the audit log is reported by the caller in src/audit.rs.
blocking_triggers:             # optional: trigger classes that block here besides normal_use
  - environment_fault
rules:
  - id: EH-PARTIAL-WRITE
    statement: A file must not be truncated in place; a failed write must leave the original content intact.
    damage: data_loss            # optional: a built-in category or one of damage_categories
    gym_labels: [EH08]           # measurement and reporting only; never read by the gate
    evidence:
      - repo: example
        commit: 1a2b3c4
        path: src/tools/edit.rs
        lines: 29-32
    benign_twins:
      - path: src/fs/write_atomic.rs
        lines: 40-48
        why: writes a temp file and renames it, so the original is never truncated
```

The file is validated on load: `kind` must be `errwise-rules`, `version` at least `1`, `scope` must
match the run or be `any`, `applies_to` non-empty with valid globs, at least one rule, damage note,
damage category or blocking trigger, ids unique, `blocking_triggers` known trigger classes without
repeats, statements and notes non-empty, `damage_categories` ids in lower snake case, unique, not a built-in name and with a
description, and `damage`, where given, one of the five built-in categories or of the file's own. Unknown
fields are rejected (a typo is an error, not something silently ignored).

A rule says nothing about "blocking" or "advisory". `damage` is optional: a rule that names one makes
every finding of the rule block, whatever the damage pass says; a rule without it leaves each finding
to the damage pass. The `default: blocking|advisory` field of errwise 0.8 and earlier is refused with
a message that says what to write instead.

`damage_categories` adds the project's own kinds of damage to the five built-in ones — a
`privilege_escalation`, a `security_bypass`, whatever this project will not ship. They are damage
like the built-in ones: the damage pass offers them with their description, ranks them before the
built-in ones in the order the file lists them, and a finding classified as one blocks. A rule may
name them under `damage:`.

`damage_notes` tells the damage pass facts about the code the file governs: of the language, the
build or the project, the kind that decide whether a failure happens in normal use. For a finding in
a file matching `applies_to`, the damage pass gets the notes with the finding; it still decides
itself. A note never lowers a rule's `damage`: a rule can only raise, and a note only informs the
pass. The notes are part of the damage cache key, so a changed note classifies again.

`blocking_triggers` lets damage with other trigger classes than `normal_use` block in the files the
rule file governs: `environment_fault` for storage, backup or logging code, where a full disk or an
I/O error hits data somebody needs. See [Trigger class](#trigger-class).

The rules are appended to the review prompt as text; the model applies them as prose — they are
judgements about code, not patterns. The file is the contract and the memory both: curation maintains
it, review applies it.

### Several rule files and the standard ones

`--rules` repeats, and the files apply together: `--rules builtin:c --rules errwise-rules.yaml`.
Each rule governs the files its own file's `applies_to` matches, each file's damage notes and
blocking triggers reach findings in its own files, and the damage categories of all files are offered in file order. A rule
id or a damage category may appear in only one file. `run.json` lists every file with its digest.

errwise carries standard rule files for languages, named `builtin:<name>`:

| Name | For | Carries |
| --- | --- | --- |
| `builtin:c` | `**/*.c`, `**/*.h` | damage notes: `assert` and NDEBUG, allocation failure, calls that do not fail, SIGPIPE |

A standard file has `scope: any`, so it fits every scope, and it comes with the errwise release:
[`rules/c.yaml`](../rules/c.yaml) is its text. `curate` does not revise a standard file; curate your
own and apply both.

## The gate

Every finding falls into one of **three categories**, and `review.md`, the SARIF and the exit code all
read the same one. They are decided in this order; the first that applies wins:

1. A `--verify-with-tests` test drove the reported path and passed (`not_reproduced`) →
   **likely false positive**.
2. The counter-check refuted it (`refuted`) → **likely false positive**.
3. The counter-check could not settle it (`unsure`), the baseline already knows it (with
   `--baseline-aware`), or it missed the run quorum → **non-blocking**.
4. The rule it names has a damage category (`damage:` in the rule file) → **blocking**.
5. The damage pass found real damage — `data_corruption`, `data_loss`, `crash`, `hang`,
   `silent_failure`, or one of the rule file's own `damage_categories` — with a trigger class that
   may block for the file: `normal_use`, or one a rule file's `blocking_triggers` adds → **blocking**.
6. Otherwise (`none`, `unsure`, or damage whose trigger class may not block) → **non-blocking**.

So a finding blocks when it is still believed and does real damage in normal use — by its rule's
word, or by the damage pass's. A rule can only **raise** a finding to blocking; no rule can lower
one the damage pass found damaging. A run without a rule file is decided by the damage pass alone.

- **likely false positive** — `review.md` groups it last; SARIF raises it as a `note`.
- **non-blocking** — reported, not worth a gate. SARIF raises it as a `warning`.
- **blocking** — it stops the gate. SARIF raises it as an `error`, and the exit code is `1`.

`run.json` counts the three under `categories`.

The model never emits severity, priority, risk or facts, and its confidence is not a gate. It returns
the rule id it thinks the finding belongs to, a location, verbatim evidence and a message. Which rule a
finding belongs to is the model's call; a finding that names no rule, a rule id the file does not
contain, or sits in a file outside the rule file's `applies_to`, is decided by the damage pass alone.
A multi-run review takes the rule most of the runs named for the merged finding; a run that named no
rule does not vote. The finding's message, suggestion and evidence come only from runs that named
that rule (or none), so the message, the rule and the gate always describe the same report: a run
that filed the same lines under another rule may have seen another defect there, and its rule does
not decide this finding. Two findings the deduplication kept apart on the same lines keep their own
run counts.

When a rule names a damage category but the damage pass, reading the finding itself, finds `none`,
the finding still blocks (a rule only raises), and `review.md` says that the two disagree, next to
the finding and in the damage summary. It usually means the finding was filed under a rule it is not
an instance of.

## Agreement and the quorum

A multi-run review merges the runs. `--agreement` decides how many of the completed runs have to
report a finding before it may block:

- `--agreement any` (the default): one run is enough. The review takes the union of the runs.
- `--agreement majority`: a strict majority, `required = runs_total / 2 + 1`.

| completed runs | 1 | 2 | 3 | 4 | 5 |
| --- | --- | --- | --- | --- | --- |
| must report to block, `any` | 1 | 1 | 1 | 1 | 1 |
| must report to block, `majority` | 1 | 2 | 2 | 3 | 3 |

`quorum = runs_seen >= required`. The counter-check and the damage pass run once on the union in
both cases, so the rule only decides which findings may block, not what they cost.

### Why the union is the default

A single run finds only part of what the model can find. On tinyproxy (C, 10 single runs with
`anthropic/claude-haiku-5.5`, 6 with `openai/gpt-6.1-terra`, scored against 31 hand-checked real
defects), two runs of the same model shared 0.42 (Haiku) and 0.60 (Terra) of their findings
(Jaccard). Many findings turn up in about every second run. A majority vote drops them as often as
it keeps them, so it does not converge; the union keeps them.

The multi-run reviews below were simulated from those single runs: findings were merged by location,
and each merged finding kept the counter-check and damage verdict of one run that reported it, as
the union pass does. 200 random splits each; *stability* is the Jaccard similarity of the blocking
sets of two independent reviews.

| model, runs | gate | real defects blocked<br>majority → any | precision<br>majority → any | stability<br>majority → any |
| --- | --- | --- | --- | --- |
| Haiku, 3 | `normal_use` | 2.7 → 4.7 | 79% → 71% | 0.30 → 0.28 |
| Haiku, 3 | `+ environment_fault, dependency_outage` | 5.1 → 7.7 | 39% → 32% | 0.42 → 0.44 |
| Haiku, 5 | `normal_use` | 2.8 → 5.3 | 79% → 67% | 0.24 → 0.24 |
| Haiku, 5 | `+ environment_fault, dependency_outage` | 5.4 → 8.6 | 41% → 30% | 0.44 → 0.46 |
| Terra, 3 | `normal_use` | 5.3 → 9.3 | 49% → 55% | 0.46 → 0.43 |
| Terra, 3 | `+ environment_fault, dependency_outage` | 9.4 → 14.0 | 39% → 45% | 0.56 → 0.59 |

A single run blocked 2.7 (Haiku) and 6.3 (Terra) real defects with the `normal_use` gate.

- The majority vote buys almost nothing: with Haiku it blocks as many real defects as a single run,
  with Terra fewer.
- The union blocks 70–90% more real defects for the same runs.
- Precision drops by 8–12 points with Haiku and rises with Terra, whose counter-check stops the
  extra findings.
- Stability does not change. Neither rule makes two reviews agree; that takes more runs, not a
  different threshold.

The measurement is one project, location-based merging instead of the LLM dedup, and damage verdicts
from errwise 0.10. Use `--agreement majority` where a false block costs more than a missed defect.

With `--agreement majority`, a finding that misses the quorum is still reported, keeps its rule
and its damage category, and is marked as a hint: `review.md` prints `no quorum · not blocking`, `findings.jsonl` carries
`advisory: true`, SARIF raises it as a `warning`, and it never changes the exit code. With `--runs 1`
there is no quorum. `--dedup off` disables the gate (there is
no union to confirm against), and `run.json` says so.

A failed run carries no findings and is not in the denominator, so a failure lowers the bar; `run.json`
and stderr warn when it happens. It is still a technical failure: a run that failed makes the whole
review exit `2`, whatever the surviving runs reported.

## The counter-check (refutation)

Before a finding is believed, a bounded agentic call tries to **refute** it from the code — the
caller, the configuration, the language. A refutation is a verdict about the code the check read; the
verdict is not held to the quotes it offers. Verdicts: `refuted`, `stands`, `unsure`.

- It runs on the **union, once**, after the agreement gate, so a finding without a quorum is not a
  candidate under `--refute blocking`.
- It runs on **every finding** by default (`--refute all`); `--refute blocking` checks only the ones
  that could still gate — it runs before the damage pass, so it skips only the findings the baseline
  or the quorum already excludes — and `--refute off` skips it.
- It can only ever **remove** a block. A `refuted` finding becomes a likely false positive; an
  `unsure` finding is reported and does not gate. A counter-check that ends without a validated
  verdict (a provider error, no submission, a rejected answer) is a technical failure, not a
  verdict: the finding's refutation is recorded as `error` and the finding **keeps its block**, so a
  provider outage cannot open the gate. It counts under `refutation.errors` in `run.json`, the run's
  `status` is `partial`, `error.json` says why, and the run exits `2`.

Flags: `--refute-model` (a cheaper model for the check), `--refute-max` (default 50), `--refute-steps`
(default 100 rounds per check; a runaway guard, not a cost control), `--refute-parallel` (default 5).

`--refute-max` spends its checks on the findings that could block first, and among them the ones
their rule already makes blocking: a check only ever removes a block, so one spent on a finding that
cannot block cannot change the exit code. A finding past the cap keeps its decision without a check,
so one that does damage, blocks; stderr warns, and `run.json` counts
them under `refutation.skipped`.

Verdicts are cached in `refute-cache.jsonl`, keyed on the finding, the source revision, the prompt,
the schema and the model: a verdict never survives a code change. `refutation.jsonl` is an
append-only progress log, flushed line by line. `run.json` carries a `refutation` summary.

## Damage category

Every review asks one bounded call per finding what harm the defect does in normal use, and records
the answer as `damage` on the finding. It runs after the counter-check, on every finding it did not
refute, and the category decides whether the finding blocks (see [The gate](#the-gate)). The
built-in categories are fixed; a rule file can add its own (see [The rule file](#the-rule-file)),
which the damage pass offers first:

| Category | Meaning |
| --- | --- |
| `data_loss` | data is afterwards gone, truncated, or never written although it should have been |
| `data_corruption` | data is present but wrong — inconsistent, duplicated, failing its checksum — or a side effect is carried out twice |
| `hang` | no progress, and nothing bounds it: an endless loop, a busy spin, a deadlock, a wait without a timeout, a retry without a limit |
| `crash` | a realistic failure terminates the process, a worker or a service although it should have been reported — a library that takes its host down. A command-line program that stops with an error message and a non-zero exit is not a crash |
| `silent_failure` | the main result the user or caller asked for is wrong or incomplete, and nothing reports it. A wrong diagnostic, display, status line or hint does not count. For a command-line program the exit status is the report: a warning on stderr with exit 0 is a silent failure |
| `none` | none of these: the failure is reported, only context is missing, or only a side result suffers |
| `unsure` | the code the call could read is not enough to decide |

Each answer names the trigger and the consequence in one sentence each. A write to a peer that has
closed loses nothing the peer still needs, and a log line or pid file lost to a full disk is a side
result: both are `none`. Facts of one language or project belong in a rule file's `damage_notes`,
such as the ones `builtin:c` carries.

### Trigger class

Every answer also classifies the trigger: what has to happen for the defect to fire. The class is
mandatory, and it decides together with the category:

| Trigger class | Meaning |
| --- | --- |
| `normal_use` | a valid input a user can give, the usual configuration, the usual behaviour of peers and services: a client that disconnects, one timeout, a malformed input file, a race under ordinary load. Rare inputs count |
| `environment_fault` | the machine or the operating system fails: a full disk, an I/O error, a descriptor or process limit, or memory running out for an allocation whose size the input sets |
| `dependency_outage` | a service the code depends on is down, or overloaded beyond what its client retries |
| `misconfiguration` | an operator sets an invalid or unusual value: a bad pattern in a setting, a missing environment variable |
| `contrived` | only a programmer error, a broken invariant, a value the API never returns, a call that cannot fail with these arguments, or a failed allocation of a fixed or small size |

**Only `normal_use` blocks by default — and `misconfiguration` together with `silent_failure`,
`data_loss` or `data_corruption`**: a bad setting that the program takes without a word and that
leaves a wrong result, which the operator cannot notice. A crash or a hang on a bad setting shows
itself and does not block. A damaging category with any other class is reported — `review.md`
marks it `not blocking: trigger class` — and does not change the exit code. A project where
another class is everyday adds it in a rule file, for the files the rule file governs:

```yaml
kind: errwise-rules
version: 1
scope: any
applies_to: ["src/storage/**"]
blocking_triggers: [environment_fault]   # a full disk or EIO here loses user data
```

Like everything else in a rule file, `blocking_triggers` can only widen the gate. The model's
answer does not depend on it, so changing it needs no new model call: the cached classification is
reused and only the decision changes. A rule that names a damage category still blocks whatever the
trigger. In `errwise curate`, a finding whose damage did not block for its trigger counts as a
finding without damage, so it cannot support a rule's damage category.

The category appears in `findings.json` (with `trigger_class` and `trigger_blocks`), `findings.jsonl`
(`damage_category`, `damage_trigger`, `damage_trigger_class`, `damage_trigger_blocks`,
`damage_consequence`, `damage_reason`, next to the agreement fields of a multi-run review),
`review.md` (the damage and the trigger with its class on their own lines, and a count per category
at the top), the SARIF properties and `run.json` (`damage`,
with a count per category and per trigger class, and `held_by_trigger`). A call that ends without a category is recorded as `error`: the finding
does not block for it, the run is `partial`, and it exits `2`.

Flags: `--damage-model` (also `ERRWISE_DAMAGE_MODEL`), `--damage-steps` (default 100),
`--damage-parallel` (default 5), `--damage-cache` (default `<output>/damage-cache.jsonl`). Every
finding the counter-check did not refute is classified; there is no cap. `--damage-category` is no
longer needed and does nothing.

`errwise damage --findings <findings.json> --repo <path> [--rules <file>]…` classifies the findings
of an existing review without running it again — with the rule files' own categories and damage
notes when `--rules` is given — and writes `findings.json`, `damage.json` and the call log
`damage.jsonl` to `--output` (default `.errwise-damage`). It takes the same provider and `--damage-*`
flags.

## Verification with tests

`errwise review … --verify-with-tests --unsafe` adds a last pass: for every finding the counter-check
did not refute, a model writes a small test that tries to reproduce the defect, runs it, and reports
one verdict:

- `reproduced` — the test drives the reported path, the defect shows, and the test exits non-zero
  because of it;
- `not_reproduced` — the test drives the path, the code behaves correctly, and the test exits 0;
- `inconclusive` — no test could decide it (an environment the machine does not have, a race that
  cannot be forced, a dependency that is not installed);
- `error` — the pass produced no verdict at all (a provider error, the round budget ran out).

A test asserts the correct behaviour, so it exits non-zero while the defect is present. errwise holds
the model to that: before it accepts a `reproduced` or `not_reproduced`, it runs the submitted
command once more and refuses the verdict when the exit status contradicts it — the model sees the
refusal and the output and can fix its test. A `reproduced` therefore always comes with a command that
failed when errwise ran it; whether it failed *because of the defect* is the model's claim, and the
recorded output is there for a human to check.

A **`not_reproduced`** finding is downgraded to a **likely false positive**, like a refuted one: it
no longer blocks, `review.md` lists it last and SARIF raises it as a `note`. The other verdicts change
nothing: `reproduced` does not add a block (a verification, like the counter-check, only ever removes
one), and `inconclusive` or `error` is no evidence either way — the finding keeps its decision, and a
verification `error` does not change the exit code. The verdict is recorded on the finding (`verification` in `findings.json`, a `Verification:` line in
`review.md`, `properties.verification` in `results.sarif`), summed in `run.json` (`verification`), and
each test stays in `<output>/verify/NN/` beside a `trace.jsonl` of the model's tool calls.
`verification.jsonl` is the progress log. The usage counts into `usage_total`.

The model gets `read`, `grep` and `list` on the project, `write_file` into its scratch directory
`<output>/verify/NN/`, and `shell`, which runs `sh -c` there. It is told not to change the project
and to copy it into the scratch directory when a test can only live inside it (a Rust integration
test, a Go package test). A command is killed after `THEGAN_BASH_TIMEOUT` seconds (default 60).

### Tests in the project's suite

`--integrate-tests --unsafe` (it implies `--verify-with-tests`) puts the test where a maintainer would
put it: in the project's own test suite, with its framework, layout and runner.

- Each finding gets a copy of the project in `<output>/verify/NN/project/`: the files git lists
  (tracked, and untracked but not ignored), with `node_modules`, `target`, `vendor`, `.venv` and
  `venv` linked rather than copied. The copy is committed once into a fresh git repository; the
  project's own repository is never touched. It must be a git repository.
- The model works in the copy: `read`, `grep`, `list`, `write_file` and `shell` all start there. It
  is told to find out how the project tests, add its test beside the tests of the reported code,
  and run only that test with the project's runner.
- Before a `reproduced` or `not_reproduced` is accepted, the copy may differ from its commit only in
  the files the model names as its test, and each named file must differ. A change to the code
  under test, its configuration or a stray file is refused, with the file named. The exit-status
  check is the same as above.
- The diff of the test files is the finding's `verify/NN/test.patch` (`patch` on the verification in
  `findings.json`, a `Patch:` line in `review.md`). The patches of every **reproduced** finding are
  gathered in `verify/tests.patch`; paths are relative to `--repo`:

  ```sh
  git apply --check .errwise/verify/tests.patch && git apply .errwise/verify/tests.patch
  ```

  Each patch is made against the reviewed project on its own. Two that change the same test file
  may not apply together; apply the per-finding patches one by one then.

**An integrated test fails while the defect is present.** It is not marked skipped, expected to fail
or to-do: the patch is a regression test, and it goes in together with the fix — or it turns the
suite red. That is deliberate: a known defect should be visible, not silenced by a marker.

Linked directories are shared: a build in the copy writes into the project's own `target/`, for
instance, and a test that writes into `node_modules` writes into the project's. In the container
recommended below that is the container's copy.

### Run it in a container

**`--verify-with-tests` runs commands the model chose, as your user, with your files, your
credentials and your network.** The scratch directory is where the commands start, not a boundary;
errwise builds no isolation. A prompt injection in the reviewed code — a comment that addresses the
model — reaches a shell. That is why the flag does nothing without `--unsafe`.

Run it inside a throwaway container with errwise, the project's toolchain and its dependencies
installed, and nothing you would mind losing or leaking (`my-project-dev-image` below stands for
such an image):

```sh
docker run --rm -it \
  -v "$PWD":/src:ro \
  -v "$PWD/.errwise-verify":/out \
  -e OPENROUTER_API_KEY \
  my-project-dev-image \
  sh -c 'cp -r /src /work && cd /work && \
         errwise review repo --repo . --model deepseek/deepseek-v4.1-flash \
           --runs 1 --output /out --verify-with-tests --unsafe'
```

The project is mounted read-only and copied, so a test that writes into it changes only the copy.
The API key is the one secret the container needs; it can read it, so use a key with a spending
limit. Cut the network down to the provider where the container runtime allows it.

Flags: `--verify-model` (default: the review model; writing a test that runs takes a capable model),
`--verify-max` (default 20 findings), `--verify-steps` (default 60 rounds per finding),
`--verify-parallel` (default 2; tests can compete for a port or a lock). It runs once, on the union,
after the counter-check; `exploration` does not offer it.

## Repeated runs and deduplication

`--runs N` runs the review N times and merges the findings by the union; each inner review is kept in
`run-1/`, `run-2/`, … The counter-check is not one of them: it runs on the union, so an inner run
records none. The merged output adds `runs.json`, `findings.union.json`, `dedup-report.json`,
`dedup.jsonl` and the verdict cache `dedup-cache.jsonl`. Dedup modes: `llm` (default, the model
adjudicates candidate pairs), `exact` (identical fingerprints only), `off` (keep every run's findings
separate; disables the gate). If LLM adjudication cannot finish, it falls back to `exact`.

A pair the dedup adjudicated as `unsure` counts towards agreement without merging the findings.

## Repo-wide runs: units

One turn over a whole repository is where recall collapses: the transcript is compacted mid-run and
the model re-reads the same files. So the kernel forms **units** first:

- a model groups the files (`--units plan`, the default) and the packer turns the groups into
  budget-sized units; on any failure it falls back to `pack` (no model call). The model sees paths,
  sizes and, per file, the files it imports. The imports come from a heuristic over the import lines
  of JS/TS, Python, Rust, Go, Java/Kotlin/Scala and C/C++, and a generic keyword rule (`import`,
  `use`, `require`, `include`, `open`, `uses`, …) for other languages. An import is only shown when
  it resolves to exactly one file of the selection; files that touch a third of the selection are
  named once instead of after every file;
- a file too large for one unit is cut at its block boundaries;
- each unit is reviewed on its own, up to `--unit-parallel` at once (default 5), and the results are
  merged in plan order, so the report does not depend on completion order.

`--unit-reach unit` (default) confines a unit's read tools to its own files; `repo` lets them reach the
whole repository so a unit can cite its callers. `--max-units` fails instead of silently truncating an
oversized scan.

### The review loop

Each unit is one turn of Thegan's agent loop, not a single prompt. The model starts from an inventory
of the unit's files and reviewed lines — and no source text — and calls `read` and `grep` before it
submits. Reach and cost are bounded, but a unit is not sealed: a defect often depends on its caller, so
the read tools reach the repository root while the reviewed unit stays the *reportable* scope.

A model that ends its turn without calling the submission tool is nudged, up to three times, before
the unit is reported as failed: the files it read are still in its history, so a short "you have not
called the tool yet" usually lands the submission. A hard failure — a transport error, an exhausted
round budget — is not nudged. The run record says when a nudge was needed.

## Scopes

`--scope` selects the vocabulary and, with it, the system prompt and the submission schema together:
`error-handling` (EH01–EH12, default), `reliability` (RE13–RE16), `all` (both, experimental). A scope
is not just an output filter: a run cannot ask for one vocabulary and validate against another.
`run.json` records the scope and the hashes of the prompt and schema actually used.

`--extend-prompt FILE` appends project rules after the built-in prompt; the built-in text stays in
force. `run.json` records the extension path and digest, so an extended run never shares a prompt
digest with the built-in run of the same scope.

## Providers and environment

`--provider openai|openrouter|anthropic|google`, `--model <id>`, `--temperature` (omitted means the
provider default), `--provider-slug` (pin an OpenRouter upstream), `--no-reasoning`.

`anthropic` talks to the Anthropic Messages API and `google` to the Gemini API, each in its own wire
format, for example `--provider anthropic --model claude-haiku-5-5` or `--provider google --model
gemini-3.5-flash`. errwise cannot pass a reasoning setting to either: `--no-reasoning` and the
`ERRWISE_REASONING_EFFORT*` variables are refused for them, and the model's own default applies.

| Variable | Effect |
| --- | --- |
| `OPENAI_API_KEY` / `OPENROUTER_API_KEY` / `ANTHROPIC_API_KEY` / `GEMINI_API_KEY` (or `GOOGLE_API_KEY`) | the credential |
| `ERRWISE_ENDPOINT`, `ERRWISE_ENDPOINT_OPENAI`, `…_OPENROUTER`, `…_ANTHROPIC`, `…_GOOGLE` | override the endpoint |
| `ERRWISE_HEADERS`, `…_OPENAI`, `…_OPENROUTER`, `…_ANTHROPIC`, `…_GOOGLE` | extra headers (`Name: value; …`) |
| `ERRWISE_INSECURE_TLS` | `1`/`true`/`on` to skip certificate verification (recorded as weaker evidence); `0`/`false`/`off` or unset to keep it. Any other value is refused before the first request |
| `ERRWISE_REASONING_EFFORT` / `ERRWISE_REASONING_EFFORT_OPENROUTER` | reasoning effort for `openai` / `openrouter` |
| `ERRWISE_DEBUG_DIR` | dump every request and response for debugging |
| `ERRWISE_NO_ATTRIBUTION` | `1` to stop naming errwise to OpenRouter (see below) |

Header values are never written to a record — they may be credentials. Header *names* are recorded.

To OpenRouter only, errwise sends the app attribution OpenRouter documents: `HTTP-Referer:
https://github.com/klauslochmann/errwise` and `X-Title: errwise`, which OpenRouter uses to list apps.
Nothing about you, the repository or the code is in them. A header of the same name in
`ERRWISE_HEADERS` replaces it; `ERRWISE_NO_ATTRIBUTION=1` turns both off.

## Artefacts

Written to `--output` (default `.errwise/`):

| File | What it holds |
| --- | --- |
| `review.md` | the human-readable review, grouped by the three categories |
| `findings.raw.json` | the observations as submitted |
| `findings.json` | the scored report: the gate decision, baseline status, agreement, refutation |
| `findings.jsonl` | one flat finding per line (adds `runs_seen`, `runs_required`, `advisory`, `refuted`, `refutation_verdict`) |
| `results.sarif` | SARIF 2.1.0 for code scanning |
| `run.json` | status, model, sampling, scope, prompt/schema hashes, endpoint, `categories`, `agreement`, `refutation`, `usage_total` |
| `refutation.jsonl`, `refute-cache.jsonl` | the counter-check progress and its cache |
| `verification.jsonl`, `verify/NN/` | `--verify-with-tests`: the progress log, and each finding's test with its `trace.jsonl` |
| `verify/NN/project/`, `verify/NN/test.patch`, `verify/tests.patch` | `--integrate-tests`: the project copy with the test, its patch, and the reproducing patches together |
| `coverage.json` | reviewed and skipped files (repo mode) |
| `units/unit-NNN/status.json`, `rounds.jsonl` | per-unit attempts and the live round log |

## Tokens and cost

Every command that reviews code ends with one line that sums all of its model calls: planner,
review, deduplication, counter-check, damage classification and verification.

```
errwise: usage 7 call(s), 24023 tokens (21329 in, 2694 out), $0.00348
```

The same total is `usage_total` in `run.json`, `runs.json` (per run), `exploration.json`, `gym.json`
and `error.json`, a footer in `review.md`, and `runs[0].properties.usage` in `results.sarif`.

The cost is what the provider reports (OpenRouter does). For the others, set `THEGAN_PRICE_IN` and
`THEGAN_PRICE_OUT` to the price in USD per million input and output tokens; the one pair applies to
every model of the run, so it is off when `--refute-model`, `--dedup-model` or `--verify-model` name a model with
another price. Without either, the line says `cost unknown`: Errwise keeps no price table.

## GitHub Action

`action.yml` installs the released binary (checksum verified), runs a review and exposes its exit
code. Inputs: `mode` (`diff`/`repo`), `base`, `head`, `provider`, `model`, `api-key`, `runs`, `scope`,
`rules` (one file per line, `builtin:c` included), `damage-model`, `refute`, `refute-model`, `baseline`, `baseline-aware`, `include`,
`exclude`, `errwise-version` and a few size limits; see [`action.yml`](../action.yml). A finding
blocks when it does real damage (see [The gate](#the-gate)). `default-disposition` was removed in
v0.9.0 and fails the step when set; `damage-category` is no longer needed. SARIF upload to code
scanning needs `security-events: write`.

A copy-paste example that reviews a pull request and gates on the exit code is in
[`examples/errwise-review.yml`](examples/errwise-review.yml).

## Privacy, cost and scope

- Selected source and prompts are sent to the configured provider; check its data policy before
  reviewing private code.
- Cost depends on repository size, model and `--runs`; start with `--runs 1` and a narrow diff.
- Findings are not proof of a defect. Review them like any other automated review comment.
- `--verify-with-tests --unsafe` lets the model run shell commands; use it only in a container
  (see [Verification with tests](#verification-with-tests)).
- Errwise reviews error handling and selected reliability mechanisms; it is not a general reviewer.

## Development

```sh
cargo fmt -p errwise
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
```

Tests cover the rule gate, severity-leak rejection, evidence verification, baseline transitions, CLI
exit codes, provider request shape and multi-run merging.

## Where the vocabulary comes from

EH01–EH12 are adapted from the exception-handling research Errwise started from; the reliability
categories RE13–RE16 extend it from three published sources (a federated-learning bug study, a study
of distributed deep-learning systems, and an SRE reliability checklist). None of them validates
Errwise's precision. The full citations and the per-category assessment are in
[`Legacy/reliability-review.md`](Legacy/reliability-review.md) and the reliability section of
[`Legacy/released-cli.md`](Legacy/released-cli.md).

## License

Apache-2.0. See [LICENSE](../LICENSE).
