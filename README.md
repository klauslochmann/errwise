# Errwise

**LLM observations. Rules that gate.**

Errwise is an AI review agent for error-handling and reliability defects. It runs in three stages —
**exploration, curation, review** — and one division runs through all of them: *the model reports
sites, and a rule file decides what blocks a build.*

## The approach

```mermaid
flowchart LR
  E["1 · exploration<br/>what was seen"] --> C["2 · curation<br/>what is worth remembering"] --> R["3 · review<br/>what blocks a build"]
```

A model reading code can point at a place that is probably wrong. It cannot be trusted to say *how*
wrong. It does not know the call graph or the test suite, so "how far does this failure reach", "who
can trigger it", "does a test cover the path" are guesses — and a guessed severity is not something to
fail a build on. Worse, when the pipeline then withdraws some of those findings, the severity that
remains means less than it appears to.

Errwise separates three questions a single reviewer conflates. Each has its own command, its own
artefact and its own verb:

1. **What was seen?** — `errwise exploration` reads the code and writes down observations. It carries
   **no verdict**: no priority, no blocking flag, no exit code. Several runs are merged, and *how many
   runs reported the same observation* is recorded as **support**. This is raw material, deliberately
   useless as a gate — anything that carries a verdict will eventually be used as one.
2. **What is worth remembering?** — `errwise curate` turns observations into a **rule file**. A
   frontier model authors the rules; the harness checks what it proposes (that the evidence exists,
   that the idiom is literal, that the ids are unique); a human accepts the candidate.
3. **What blocks a build?** — `errwise review` applies the rule file. A finding blocks only when its
   rule says `blocking` **and** that rule's idiom occurs literally on the lines the finding points at,
   so a mis-picked rule cannot block on a label alone. This is the only stage a CI job runs.

In one line: **the model reports sites, and the rules decide what blocks.**

## The refutation

```mermaid
flowchart LR
  code["code"] --> r1["run 1"]
  code --> r2["run 2"]
  code --> rN["run N"]
  r1 --> union["the union: what repeated, and how often — support"]
  r2 --> union
  rN --> union
  union --> refute["refutation: try to refute each observation"]
  refute --> obs["exploration.json — no verdict"]
```

An exploration is not one reading: **N runs** read the same code independently, the union records what
repeated and how often (**support**), and only then does the counter-check run.

The counter-check is what keeps both ends honest. Before a finding is believed, a bounded agentic
second opinion tries to **refute** it from the code — the caller, the configuration, the language. A
finding is refuted only with a quoted source line that shows the defect cannot happen or is already
handled; else it `stands`, or the verdict is `unsure`.

It runs in both directions, and it matters in both:

- in **exploration**, on every observation, so what reaches curation carries a verdict about itself.
  A rule is learned only from observations that **stood**; an observation that was refuted becomes a
  rule's `benign_twins` instead.
- in **review**, on every finding by default (`--refute all`), so a block is the opinion that survived
  an attempt to disprove it.

Every finding falls into one of **three categories**, and the report, the SARIF and the exit code all
read the same one:

- **likely false positive** — the counter-check refuted it. Grouped last in `review.md`, a `note` in
  SARIF.
- **non-blocking** — reported, but not worth a gate: the counter-check could not settle it (`unsure`),
  a rule put it below blocking, its anchor did not match, or the run had no rules at all. A `warning`
  in SARIF.
- **blocking** — it stops the gate: an `error` in SARIF, and the exit code is `1`.

`run.json` counts the three under `categories`. Only a `stands` verdict leaves the gate to the rules —
the counter-check can only ever *remove* a block. The counter-checks fan out five wide
(`--refute-parallel`) and each gets a generous
round budget (`--refute-steps`, default 100): the budget is a runaway guard, not a cost control,
because a counter-check that gives up returns `unsure` — which keeps the finding reported rather than
saying it is a defect.

## Where we are

Implemented on this branch: `exploration` with its own pipeline, `curate`, and `review --rules` with
the anchor rule above. A run given no rule file cannot block anything and says so on stderr.

`exploration` and `review` share a decision-free kernel — the file selection, the agent turn and the
union of the runs (`KernelOptions`, `select_unit`, `run_unit_turn`, `build_union`) — and differ only
above it: the exploration writes `exploration.json`, the review gates and
writes the SARIF a scanner reads. `--strict` confines the read-only tools to the reviewed files.

A **repo-wide run is not one turn**. One turn over a whole repository is exactly where recall
collapses: the transcript is compacted mid-run and the model re-reads the same files. So the kernel
forms **units** first — a model groups the files, a deterministic packer turns the groups into
budget-sized units, and a file too large for one unit is cut at its block boundaries — and then
reviews each unit on its own. Units and counter-checks both run **up to five at a time**
(`--unit-parallel`, `--refute-parallel`), and the results are merged in plan order, so the report
does not depend on which one finished first. The design and the measurement behind it are in
[docs/repo-units.md](docs/repo-units.md).

Still a design: the promotion threshold that would let the gym authorise a rule, and how much
evidence a rule needs. The gym itself is built (`errwise gym prepare|run|score`) — it measures, it does
not yet decide. Curation measures nothing yet — a human reads the candidate.

The design, and that list kept up to date, is [docs/rule-lifecycle.md](docs/rule-lifecycle.md).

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

## Documentation

- [docs/rule-lifecycle.md](docs/rule-lifecycle.md) — the design this branch implements.
- [docs/repo-units.md](docs/repo-units.md) — repo-wide runs: why one turn does not work, and the
  units, the block scanner and the model planner that are built from it.
- [docs/released-cli.md](docs/released-cli.md) — the manual for the released tool: every command,
  flag, artefact and measurement behind the released design.
- [docs/gym.md](docs/gym.md), [docs/agreement-gate.md](docs/agreement-gate.md),
  [docs/refutation-pass.md](docs/refutation-pass.md) — what was measured and why those passes exist.

## Where the vocabulary comes from

The reliability patterns are not invented here. EH01–EH12 come from the
exception-handling research Errwise started from; the reliability categories
were extended from three published sources:

- <https://arxiv.org/abs/2308.05014v2> and <https://doi.org/10.48550/arXiv.2308.05014>
  — what practitioners report as the reliability defects that reach production;
- <https://arxiv.org/abs/2512.20345> and <https://doi.org/10.48550/arXiv.2512.20345>
  — the taxonomy those reports are classified against;
- <https://gartsolutions.com/software-reliability/> — the operational checklist
  the categories were checked against.

None of them
validates Errwise's precision. They say which defects are worth naming; whether
Errwise names them correctly is measured in [docs/gym.md](docs/gym.md) and the
campaigns next to it.

## Development

```sh
cargo fmt -p errwise
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
```

## License

Apache-2.0. See [LICENSE](LICENSE).
