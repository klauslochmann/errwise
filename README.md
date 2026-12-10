# Errwise

**LLM observations. Rules that gate.**

Errwise finds error-handling and reliability defects in a code review with an LLM — and never lets
the model decide what breaks your build.

Independent runs collect observations, an adversarial pass tries to disprove each one, and a rule
file — authored once and accepted by a human — decides whether a finding stops a merge.

## What a finding looks like

A real finding from a review of a Rust codebase, as `review.md` prints it:

```text
### Blocking

EH-PARTIAL-WRITE · src/tools/edit.rs:29–32

The edit is committed with std::fs::write, which opens the target with truncate
semantics before writing the replacement. If the write fails partway through (disk
full, I/O error, the process is killed), the original file content is already
destroyed and the file is left truncated or partially written; the error path only
formats the error and the user is left with a corrupted file.

- Rule: EH-PARTIAL-WRITE · blocking
- Agreement: 3/3 runs (required 2)
- Refutation: stands — std::fs::write is the sole write path (no temp file, no
  rename, no backup); the failure branch returns text and nothing restores the file
- Evidence: src/tools/edit.rs:29 — `match std::fs::write(path, updated) {`
- Suggestion: write the new content to a temporary file in the same directory and
  atomically rename it over the target, so a failed write leaves the original intact
```

Three independent runs found that line on their own; a fourth, adversarial pass read the callers and
the rest of the tree and could **not** refute it; the project's rule file marks `EH-PARTIAL-WRITE`
blocking, so the run exits `1`.

A normal LLM reviewer can write the same sentence. Errwise is the part around it: the finding
survived an attempt to disprove it, and the decision to fail a build is a line in a text file a human
accepted — not a model's confidence.

## Why it holds up

**A finding is worth a gate only when it survives.**

- **It was found more than once.** N runs read the same code independently, and how many runs reported
  the same observation is recorded as *support*. With more than one run, a build stops only for a
  finding a strict majority of the runs agree on: a finding only one run saw stays in the report as a
  hint and does not gate. With `--runs 1` there is no quorum, and the finding blocks on its rule
  alone.
- **It survived an attempt to disprove it.** A bounded agentic second opinion tries to **refute**
  each finding from the code — the caller, the configuration, the language. A finding is refuted only
  with a quoted source line that shows the defect cannot happen or is already handled; otherwise it
  `stands`, or the verdict is `unsure`.
- **The model never assigns severity.** There is no priority in a finding, and no confidence used as
  a gate. The model names the rule it thinks the finding belongs to; the rule file decides the
  consequence. Blocking is the default — only a rule marked `advisory` opens the gate.

`runs` is the knob behind the first point: three independent reviews and a union by default, one for a
cheap first pass.

## Quick start

```sh
cargo build --release
export OPENROUTER_API_KEY=...            # or OPENAI_API_KEY

# Learn: look at code and write down what was seen. Never gates.
errwise exploration repo --repo . --include 'src/**' \
  --provider openrouter --model <model> --output .errwise/exploration

# Curate: turn what was seen into rules. A frontier model authors; you accept.
errwise curate --rules errwise-rules.next.yaml \
  --from .errwise/exploration/exploration.json \
  --provider openrouter --model <model>

# Gate: apply the accepted rules. This is the only command a CI job should run.
errwise review repo --rules errwise-rules.yaml \
  --repo . --include 'src/**' --provider openrouter --model <model>
```

A run given no rule file blocks every finding it reports and says so on stderr. Exit codes: `0` no
blocking finding, `1` at least one, `2` a technical or validation failure. A failed review is never
reported as a clean pass.

## How it works

Three questions a single reviewer conflates, each with its own command, artefact and verb:

```mermaid
flowchart LR
  E["1 · exploration<br/>what was seen"] --> C["2 · curation<br/>what is worth remembering"] --> R["3 · review<br/>what blocks a build"]
```

1. **What was seen?** — `errwise exploration` reads the code and writes observations down. It carries
   **no verdict**: no priority, no blocking flag, no exit code. It is raw material, deliberately
   useless as a gate — anything that carries a verdict will eventually be used as one.
2. **What is worth remembering?** — `errwise curate` turns observations into a **rule file**. A
   frontier model authors the rules; the harness checks what it proposes (that the evidence exists,
   that the ids are unique); a human accepts the candidate. A rule is learned only from observations
   that **stood**; an observation that was refuted becomes a rule's `benign_twins` instead.
3. **What blocks a build?** — `errwise review` applies the rule file. Blocking is the default: a
   finding stops the build unless its rule is marked `advisory`. A finding that names no rule, or
   comes from a run with no rule file, blocks too.

In one line: **the model reports sites, and the rules decide what blocks.**

The counter-check runs in both directions: in exploration on every observation, so what reaches
curation carries a verdict about itself, and in review on every finding by default (`--refute all`), so
a block is the opinion that survived an attempt to disprove it. It only ever removes a block — an
`unsure` finding is reported and does not gate.

Every finding falls into one of **three categories**, and the report, the SARIF and the exit code all
read the same one:

- **likely false positive** — the counter-check refuted it. Grouped last in `review.md`, a `note` in
  SARIF.
- **non-blocking** — reported, but not worth a gate: the counter-check could not settle it (`unsure`),
  or a rule marked it `advisory`. A `warning` in SARIF.
- **blocking** — it stops the gate: the default for a finding no rule pulled to advisory. An `error`
  in SARIF, and the exit code is `1`.

### A repo is not one turn

One turn over a whole repository is exactly where recall collapses: the transcript is compacted
mid-run and the model re-reads the same files. The kernel forms **units** first — a model groups the
files, a deterministic packer turns the groups into budget-sized units, and a file too large for one
unit is cut at its block boundaries — and then reviews each unit on its own. Units and counter-checks
both run up to five at a time (`--unit-parallel`, `--refute-parallel`), and the results are merged in
plan order, so the report does not depend on which one finished first.

## Where we are

Implemented: `exploration` with its own pipeline, `curate`, and `review` with the rule gate above,
the three categories, the agreement quorum, and the refutation pass. `--strict` confines the read-only
tools to the reviewed files.

Not yet built: the promotion threshold that would let the gym authorise a rule, and how much evidence
a rule needs. The gym itself is built (`errwise gym prepare|run|score`) — it measures, it does not yet
decide. Curation measures nothing yet — a human reads the candidate.

The design, and that list kept up to date, is [docs/rule-lifecycle.md](docs/rule-lifecycle.md).

## Documentation

- [docs/rule-lifecycle.md](docs/rule-lifecycle.md) — the design this branch implements.
- [docs/repo-units.md](docs/repo-units.md) — repo-wide runs: why one turn does not work, and the
  units, the block scanner and the model planner that are built from it.
- [docs/released-cli.md](docs/released-cli.md) — the manual for the released tool: every command,
  flag, artefact and measurement behind the released design.
- [docs/gym.md](docs/gym.md), [docs/agreement-gate.md](docs/agreement-gate.md),
  [docs/refutation-pass.md](docs/refutation-pass.md) — what was measured and why those passes exist.

## Layout

| Path | What it holds |
| --- | --- |
| `src/exploration.rs` | the exploration's own pipeline and its artefact: what was seen, and how uncertain the runs were |
| `src/curate.rs` | the curation call and the checks the harness applies to what the model proposes |
| `src/rules.rs` | the rule file: the contract `review` refuses to run without |
| `src/review.rs`, `src/review/multi.rs` | the shared kernel (selection, turn, union) and the review that gates and writes SARIF on top of it |
| `src/units.rs`, `src/planner.rs`, `src/blocks.rs` | the units: the deterministic packer, the model that groups the files, and the block scanner that cuts an oversized file |
| `prompts/`, `schemas/` | the prompts and tool schemas, one per phase and scope (`<phase>-<scope>`) |
| `tests/fixtures/gym/` | a synthetic repository with a known answer key |
| `docs/` | the design (`rule-lifecycle.md`) and everything measured so far |

## Where the vocabulary comes from

The reliability patterns are not invented here. EH01–EH12 come from the exception-handling research
Errwise started from; the reliability categories were extended from three published sources:

- <https://arxiv.org/abs/2308.05014v2> and <https://doi.org/10.48550/arXiv.2308.05014>
  — what practitioners report as the reliability defects that reach production;
- <https://arxiv.org/abs/2512.20345> and <https://doi.org/10.48550/arXiv.2512.20345>
  — the taxonomy those reports are classified against;
- <https://gartsolutions.com/software-reliability/> — the operational checklist the categories were
  checked against.

None of them validates Errwise's precision. They say which defects are worth naming; whether Errwise
names them correctly is measured in [docs/gym.md](docs/gym.md) and the campaigns next to it.

## Development

```sh
cargo fmt -p errwise
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
```

## License

Apache-2.0. See [LICENSE](LICENSE).
