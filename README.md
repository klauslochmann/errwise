# Errwise

**LLM observations. Rules that gate.**

Errwise uses an LLM to look for error-handling and reliability defects in a pull request or a
repository: swallowed errors, dropped results, partial writes. Several independent runs review the
same code, a second model pass tries to refute each finding, and a rule file you accepted decides
which kinds of finding fail the build.

Website: <https://klauslochmann.github.io/errwise/>

It is an LLM reviewer with guard rails, not a static analyser. Read [What it does not
promise](#what-it-does-not-promise) before you make it a required check.

![errwise reviewing a small payments module: three findings, each through a refutation attempt, two blocking, exit 1](docs/demo/demo.svg)

*A real run on [the demo project](docs/demo) with `deepseek/deepseek-v4.1-flash`: 13 seconds, under
a cent. [Try it yourself](#try-it-in-a-minute).*

## How it differs from a general AI reviewer

- **One defect class.** It looks only at error handling and reliability, not at style, naming or
  general bugs.
- **The consequence is written down.** A finding blocks when it does real damage in normal use —
  `data_loss`, `data_corruption`, `crash`, `hang` or `silent_failure` — with the trigger and the
  consequence named in one sentence each. A rule in the project's rule file can name that damage up
  front. There is no severity and no confidence score in the decision. Whether something is a
  finding, and what it does, is still the model's call.
- **A finding has to survive.** Several runs review the code and their findings are merged; a
  finding blocks only when the refutation pass did not refute it or leave it unsure.

## What a finding looks like

A finding from a review of a Rust codebase, abridged from `review.md`:

```text
### Blocking

EH-PARTIAL-WRITE · src/tools/edit.rs:29–32

The edit is committed with std::fs::write, which opens the target with truncate
semantics before writing the replacement. If the write fails partway through (disk
full, I/O error, the process is killed), the original file content is already
destroyed and the file is left truncated or partially written; the error path only
formats the error and the user is left with a corrupted file.

- Rule: EH-PARTIAL-WRITE · damage data_loss, blocks
- Agreement: 3/3 runs (required 1)
- Refutation: stands. std::fs::write is the sole write path (no temp file, no
  rename, no backup); the failure branch returns text and nothing restores the file
- Damage: data_loss — the original file is left truncated
- Trigger: environment_fault — the disk fills up during the write
- Evidence: src/tools/edit.rs:29: `match std::fs::write(path, updated) {`
- Suggestion: write the new content to a temporary file in the same directory and
  atomically rename it over the target, so a failed write leaves the original intact
```

All three runs reported it, the refutation pass read the surrounding code and could not refute it,
and it loses data. Its trigger, a full disk, is an `environment_fault`, which alone would not block;
but the rule file names `data_loss` for `EH-PARTIAL-WRITE`, so the run exits `1`.

## Reliably detecting findings

The code is reviewed in units small enough to read in full, several independent runs have to agree,
a second pass tries to refute every finding, and on request a test reproduces it.

### Units

A whole repository in one model turn loses recall: the context is compacted mid-run and the model
re-reads files. A repository review is therefore split into **units**: by default a model groups the
files (skipped when everything fits in one unit), a packer cuts the groups to a size budget, and a
file too large for one unit is split at block boundaries. Each unit is reviewed on its own, up to five
at a time (`--unit-parallel`), and the results are merged in plan order. A diff review is one turn.

### Scanning with an agent

The model reviews each unit as an agent: it reads the files, follows the code it needs and reports
findings, each with the rule it belongs to. Code checks that every cited file, line and quote exists
in the source and that the model read the file first.

Several independent runs review the same code (`--runs 3` by default). A model call decides which
findings from different runs are the same finding (`--dedup llm`, the default); code counts them. By
default a finding one run reported may block (`--agreement any`): a single run finds only part of
the defects, and a majority vote discarded real ones without making the result more stable.
`--agreement majority` lets only findings a strict majority of the runs reported block.

### Refutation

A bounded agentic pass reads the callers, the configuration and the surrounding code and returns
`refuted`, `stands` or `unsure`. Only `stands` keeps a finding eligible to block: `refuted` makes it a
likely false positive, `unsure` makes it non-blocking. The pass never adds a block. Its verdict is the
model's: the quotes it gives are recorded, not verified. A check that returns no verdict at all (a
provider error, an exhausted budget) removes nothing: the finding keeps its block and the run exits
`2`. By default (`--refute all`) up to 50 findings per review are checked, the ones that would block
first; any beyond that keep their decision unchecked, and stderr says so.

### Test case creation (opt-in, unsafe)

`--verify-with-tests --unsafe` lets a model write a small test for every finding the refutation pass
did not refute, run it, and report `reproduced`, `not_reproduced` or `inconclusive`. A test fails
while the defect is present. Errwise runs the command once more and refuses a verdict whose exit
status contradicts it. The tests stay in `<output>/verify/`. A finding whose test passed
(`not_reproduced`) becomes a likely false positive; a reproduced defect never adds a block.

`--integrate-tests --unsafe` adds each test to the project's own test suite instead, in a copy of the
project, using its framework and runner. Errwise accepts the verdict only if the copy changed nothing
but the test files, and writes the tests that reproduced their finding to `verify/tests.patch` for
`git apply`. They fail until the defect is fixed, so they belong in the same change as the fix.

**Both give the model a shell that runs as your user, with no isolation.** Run them only inside a
throwaway container. [The documentation](docs/documentation.md#verification-with-tests) has a
`docker run` example.

## Gating a pull request

A finding that survived detection blocks the build when it does real damage in normal use. Three
things decide that: the damage, its trigger, and the project's rules.

### Damage

A separate model call reads the code and names what the defect does: `data_loss`,
`data_corruption`, `hang`, `crash`, `silent_failure`, `none` or `unsure`, with the trigger and the
consequence in one sentence each. A rule file can add the project's own categories
(`damage_categories`, for example `privilege_escalation`); the damage pass offers them first, and
they block like the built-in ones. `errwise damage` classifies an existing review again.

### Trigger

The same call classifies what sets the damage off:

- `normal_use`: a valid input, the usual configuration, ordinary behaviour of clients and services
  (a disconnect, a timeout, an empty file).
- `environment_fault`: the machine fails: a full disk, an I/O error, a descriptor or process limit,
  memory running out for an allocation whose size the input sets.
- `dependency_outage`: a service the code needs is down or overloaded beyond its retries.
- `misconfiguration`: an operator sets an invalid or unusual value.
- `contrived`: only a programmer error, a value the API never returns, or a failed allocation of a
  small fixed size.

By default `normal_use` blocks, and `misconfiguration` blocks with `silent_failure`, `data_loss` or
`data_corruption`: a bad setting that leaves a wrong result nobody notices. A crash or a hang on a
bad setting shows itself and does not block. A rule file can let other classes block in its files,
for example `blocking_triggers: [environment_fault]` for storage code, where a full disk loses user
data.
`review.md` shows the damage and the trigger of every finding, and marks damage that does not block
because of its trigger.

### Rules

A rule can name its damage up front with `damage: <category>`; then every finding of the rule blocks,
whatever the damage pass says, as in the example above. A rule can only raise a finding to blocking,
never lower one. A finding that names no rule, an unknown one, or sits outside the rule file's
`applies_to` is decided by the damage pass alone, as is every finding of a run without a rule file.
With several runs, the rule most runs named for the finding decides, and the finding's message comes
from a run that named it. When a rule blocks a finding in which the damage pass sees no damage,
`review.md` says so. Rule files come from [`errwise curate`](#curating-rules).

### The decision

Code applies these steps in order:

1. a test could not reproduce it → **likely false positive**;
2. the refutation pass refuted it → **likely false positive**;
3. the refutation pass was unsure, the baseline already knows it (`--baseline-aware`), or too few
   runs reported it → **non-blocking**;
4. its rule names a damage category → **blocking**;
5. the damage pass found real damage with a trigger class that may block → **blocking**;
6. otherwise → **non-blocking**.

`review.md`, the SARIF file and the exit code use the same category: a likely false positive is
listed last and is a `note` in SARIF, a non-blocking finding is a `warning`, and a blocking one is an
`error` and makes the run exit `1`.

## What it does not promise

- **It is not deterministic.** The same code can produce different findings on different runs, so the
  same pull request can pass once and fail the next time. Several runs and the refutation pass reduce
  this; they do not remove it. A baseline (`--baseline`, `--baseline-aware`) keeps known findings
  from blocking again.
- **It does not find everything.** Recall depends on the model and on how the files are split into
  units. A clean run is not proof that there is no defect.
- **Its precision is not measured for your code.** The gym (`errwise gym prepare|run|score`) measures
  a review against a synthetic known-answer corpus, but no rule has to pass it, and curation measures
  nothing; a human reads the candidate rules.
- **It is not cheap.** A default review is three runs over every unit, plus a planning call, a dedup
  call and up to 50 refutation conversations of up to 100 rounds each. `--runs 1`, `--refute
  blocking` or `--refute off` cut that down, at the cost of the guard rails above.

## Install

Linux and macOS, no root:

```sh
curl -fsSL https://raw.githubusercontent.com/klauslochmann/errwise/master/install.sh | sh
```

The installer picks the binary for your machine from the latest release, verifies its SHA-256 and
installs it in `~/.local/bin`. `ERRWISE_VERSION` pins a tag (for example `v0.9.0`);
`ERRWISE_INSTALL_DIR` changes the directory.

Release binaries: Linux x86_64, aarch64 and armv7 (static musl), macOS x86_64 and aarch64, and
Windows x86_64 (download it from the release page; the installer covers Linux and macOS). From
crates.io, with Rust 1.96 or newer: `cargo install errwise`.

There is also a GitHub Action ([action.yml](action.yml)); an example workflow is in
[docs/examples/errwise-review.yml](docs/examples/errwise-review.yml).

## Use it from a coding agent

[skills/errwise/SKILL.md](skills/errwise/SKILL.md) is an agent skill on top of the binary: the agent
runs `errwise` on your current changes, checks each blocking finding against the code, explains it,
and fixes it when you ask. It needs `errwise` installed and a provider key. For Claude Code:

```sh
mkdir -p ~/.claude/skills/errwise
curl -fsSL https://raw.githubusercontent.com/klauslochmann/errwise/master/skills/errwise/SKILL.md \
  -o ~/.claude/skills/errwise/SKILL.md
```

Then ask it to "run errwise on my changes". To share the skill with a project, put the file in the
repository's `.claude/skills/errwise/` instead.

## Try it in a minute

The repository has a small payments module with three planted defects and a rule file with three
rules, two of which name the damage they do ([docs/demo](docs/demo)). With an OpenRouter key:

```sh
git clone https://github.com/klauslochmann/errwise && cd errwise
export OPENROUTER_API_KEY=...
errwise review repo --repo . --include 'docs/demo/payments/**' \
  --rules docs/demo/errwise-rules.yaml --runs 1 \
  --provider openrouter --model deepseek/deepseek-v4.1-flash
```

It finds the swallowed charge failure and the ledger that is truncated in place, both blocking by
their rules' damage category, and the unreadable limits file that silently becomes `{}`, which the
damage pass classifies as `silent_failure`, so it blocks too (exit `1`). Each finding has been
through a refutation attempt and a damage classification; `.errwise/review.md` shows why it stands.
On our run this cost under a cent. Cost grows with the code, the model and the number of runs: the [thegan
case study](#a-first-case-study-thegan) (22,800 lines, `amazon/ergo-1.0`, every finding refuted)
cost $8.61.

## Quick start

```sh
export OPENROUTER_API_KEY=...   # or OPENAI_API_KEY, ANTHROPIC_API_KEY, GEMINI_API_KEY

# 1. Review without rules: what errwise finds on its own. Exits 1 when a finding blocks.
errwise review repo --repo . --include 'src/**' \
  --provider openrouter --model <model> --output .errwise/first

# 2. Curate: a model drafts rules from the findings and asks you what the code
#    does not settle; you read the candidate.
errwise curate --from .errwise/first/findings.json \
  --out errwise-rules.next.yaml --provider openrouter --model <model>
mv errwise-rules.next.yaml errwise-rules.yaml      # accept it once you have read it

# 3. Review: apply the accepted rules. This is the command for CI.
errwise review repo --rules errwise-rules.yaml \
  --repo . --include 'src/**' --provider openrouter --model <model>
```

For C code, add the standard rule file errwise carries: `--rules builtin:c --rules
errwise-rules.yaml`. It tells the damage pass what C builds do — an `assert` is gone with
`NDEBUG`, a small `malloc` does not fail — so such findings do not block for a crash that cannot
happen. `--rules` repeats; the files apply together.

`errwise review diff --base origin/main` reviews only the changed lines. `--head` (default `HEAD`)
must be the checked-out commit, and the reviewed files must have no uncommitted changes; otherwise
the run stops with exit `2`.

Exit codes: `0` no blocking finding, `1` at least one, `2` a technical failure (an error, a run that
failed, a refutation that returned no verdict, or a damage classification that returned no category).
A failed review is never reported as a clean pass.

## Curating rules

`errwise curate` sends the findings to a model, which drafts a rule file. The same report from
several review rounds counts once, with how often it recurred; material too large for one call is
curated in parallel batches whose candidates one more call merges, with every call cached. `--from`
takes several files and expands a quoted pattern: `--from '.errwise/runs/*/findings.json'`.

Code then checks the draft: every rule cites the observations it was learned from, ids are unique,
statements are not empty, a rule whose cited observations were all refuted is dropped, refuted
observations are kept as `benign_twins` (code that looks like the defect but is not), and a rule
resting on a single report may not name a damage category.

Where the code does not settle a point, the model asks you, and errwise asks about every
single-report rule: a practice, or a one-off bug? In a terminal the questions come one at a time.
Elsewhere they go to `errwise-rules.next.session.yaml`: answer them there and run `errwise curate
--resume errwise-rules.next.session.yaml`. `--no-questions` asks nothing, for unattended runs. Your
answers are kept in `errwise-guidance.yaml`, which later curations read, so a dropped rule does not
come back; commit it with the rules.

To revise an existing rule file, pass it with `--rules errwise-rules.yaml`: the candidate is written
to `errwise-rules.next.yaml`, and `--write` replaces the rule file with it instead. A human reads the
candidate and accepts it.

## Status

Built: `curate` with batched curation, questions, a terminal dialogue and project
guidance, `review` with the damage gate, the run quorum, the refutation pass and baselines, the
damage classification, reproduction by tests (`--verify-with-tests`, `--integrate-tests`),
token and cost totals, SARIF output, the GitHub Action and the gym.

Not built: any measured threshold a rule must meet before it may block. The gym measures, it does
not decide; curation relies on a human reading the candidate. A batched curation keeps every existing rule
its merge does not name, so it never retires one, and a rule cannot be dictated without observations
behind it.

## A first case study: thegan

errwise reviewed [thegan](https://github.com/klauslochmann/thegan), a Rust LLM agent of about 22,800
lines, with `amazon/ergo-1.0` (`--runs 1`, the refutation pass on every finding), and every one of the
60 findings was then checked by hand against the source:

- **55 real, 1 debatable, 4 false positives.** The refutation pass rejected exactly those 4 and no
  real finding.
- **8 findings would block under today's gate**, by a damage pass run afterwards ($0.13), among them
  a cut-off reply returned as success, a panic on a broken pipe and a `--send` message dropped after
  the CLI was told "OK". 22 of the findings are reproduced by failing tests.
- **Real damage held back by its trigger:** a curation that overwrites an unreadable memory profile
  and an `edit` tool that truncates the file when the write fails both lose data, but only after a
  bad read or a full disk. `blocking_triggers: [environment_fault]` would make them block.
- **The noise is in importance, not in truth:** 16 real findings are theoretical. In the original
  run they all blocked; with the damage pass, one does.
- 95 minutes and $8.61 for 30 files. Recall was not measured.

The full report, with method, all 60 verdicts and observations about errwise itself, is
[docs/case-study-thegan.md](docs/case-study-thegan.md).

## A second case study: errwise on itself

errwise reviewed its own `src/` (28 files, about 20,800 lines) with the same model and `--scope all`:

- **42 real, 4 debatable, 5 false positives.** Again the refutation pass rejected exactly the false
  positives and no real finding.
- **13 findings would block under today's gate**, by a damage pass run afterwards ($0.11), among them
  a read gate that opened before the read succeeded. The pass missed the worst one:
  `ERRWISE_INSECURE_TLS=yes` turning certificate checks off while `run.json` said they were on. 34
  findings are reproduced by failing tests, and all real findings are fixed.
- 28 minutes and $8.37. Recall was not measured.

The full report is [docs/case-study-errwise.md](docs/case-study-errwise.md).

## Documentation

- [docs/documentation.md](docs/documentation.md): the reference for every command and flag, the rule
  file, the gate, the quorum, the refutation pass, the artefacts and the exit codes.
- [docs/case-study-thegan.md](docs/case-study-thegan.md): the first full review of a real project,
  with every finding verified by hand.
- [docs/case-study-errwise.md](docs/case-study-errwise.md): errwise reviewing its own code, with
  every finding verified and the real ones fixed.
- [docs/case-study-gate-stability.md](docs/case-study-gate-stability.md): how stable the gate's
  decision is when the findings are given, over 15 projects in 7 languages, compared with a plain
  severity gate.
- [docs/case-study-specialised-reviewer.md](docs/case-study-specialised-reviewer.md): whether a
  reviewer specialised on error handling is more stable than a general one, on 5 projects.
- [docs/Legacy/](docs/Legacy/): earlier design notes and measurement campaigns. They describe how
  the design came about and may not match the current behaviour.

## Development

```sh
cargo fmt -p errwise
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
```

## License

Apache-2.0. See [LICENSE](LICENSE).
