# Errwise

**LLM observations. Tools that establish facts. Rules that gate.**

Errwise is an AI review agent for error-handling and reliability defects. It runs in three stages —
**exploration, curation, review** — and one division runs through all of them: *the model reports
sites, deterministic code establishes facts, and a rule file decides what blocks a build.*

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

In one line: **the model reports sites, the tool establishes facts, and the rules decide what blocks.**

## The pipeline

```mermaid
flowchart TB
  code["code — a repository or a pull-request diff"]

  subgraph E["1 · exploration — what was seen, no verdict"]
    turn["the agent turn: read · grep · list, read-only"]
    merge["N runs merged: union + dedup; support = how many runs saw it"]
    refuteE["refutation: a second opinion tries to refute each observation"]
    turn --> merge --> refuteE
  end

  obs["exploration.json — observations, support and a verdict. No priority, no gate."]

  subgraph C["2 · curation — what is worth remembering"]
    author["a frontier model authors the rules"]
    check["the harness checks them: evidence exists, idiom literal, ids unique"]
    file["rule file: one per scope and language"]
    author --> check --> file
  end

  subgraph R["3 · review — what blocks a build"]
    apply["apply the rule file"]
    refuteR["refutation: on every finding, by default"]
    gate["gate artefact: review.json · SARIF · exit code"]
    apply --> refuteR --> gate
  end

  code --> turn
  refuteE --> obs
  obs --> author
  file --> apply
  code --> apply
```

Read top to bottom: code goes in, **observations** come out with no verdict; curation turns
observations into a **rule file**; review applies that file to the code and produces the **gate** —
`review.json`, `review.md`, SARIF and an exit code.

## The refutation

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

It is fail-safe: a refuted finding keeps its priority (the policy stays deterministic) but is reported
as **not blocking** — `review.md` marks it, SARIF raises it as a `warning`, the exit code ignores it. A
refutation whose evidence does not validate, a provider error, or an exhausted budget leaves the
finding blocking.

## Where we are

Implemented on this branch: `exploration` with its own pipeline, `curate`, and `review --rules` with
the anchor rule above. `--fail-on` is gone from `review`; a run given no rule file keeps the historical
P0/P1 band and says so on stderr.

`exploration` and `review` share a decision-free kernel — the file selection, the agent turn and the
union of the runs (`KernelOptions`, `select_unit`, `run_unit_turn`, `build_union`) — and differ only
above it: the exploration applies no policy and writes `exploration.json`, the review scores, gates and
writes the SARIF a scanner reads. `--strict` confines the read-only tools to the reviewed files.

Still a design: the analysers that establish the facts a rule can be softened by, the gym as the
instrument that would authorise a rule, and the promotion threshold that decides how much evidence a
rule needs. Curation measures nothing yet — a human reads the candidate.

The design, and that list kept up to date, is [docs/rule-lifecycle.md](docs/rule-lifecycle.md).

## Quick start

```sh
cargo build --release
export OPENROUTER_API_KEY=...            # or OPENAI_API_KEY

# Learn: look at code and write down what was seen. Never gates.
errwise exploration repo --repo . --include 'src/**' \
  --provider openrouter --model <model> --output .errwise/exploration

# Curate: turn what was seen into rules. A frontier model authors; you accept.
errwise curate --rules rules/error-handling.yaml \
  --from .errwise/exploration/exploration.json \
  --provider openrouter --model <model>

# Gate: apply the rules. This is the only command a CI job should run.
errwise review repo --rules rules/error-handling.next.yaml \
  --repo . --include 'src/**' --provider openrouter --model <model>
```

## Layout

| Path | What it holds |
| --- | --- |
| `src/exploration.rs` | the exploration's own pipeline and its artefact: what was seen, and how uncertain the runs were |
| `src/curate.rs` | the curation call and the checks the harness applies to what the model proposes |
| `src/rules.rs` | the rule file: the contract `review` refuses to run without |
| `src/review.rs`, `src/review/multi.rs` | the shared kernel (selection, turn, union) and the review that scores, gates and writes SARIF on top of it |
| `src/policy.rs` | the P0–P3 policy the released design used, until the rules replace it |
| `rules/` | rule files; the ones here are derived mechanically from `policies/` and carry no anchors |
| `policies/`, `prompts/`, `schemas/` | the released design's policies, prompts and tool schemas |
| `tests/fixtures/gym/` | a synthetic repository with a known answer key |
| `docs/` | the design (`rule-lifecycle.md`) and everything measured so far |

## Documentation

- [docs/rule-lifecycle.md](docs/rule-lifecycle.md) — the design this branch implements.
- [docs/released-cli.md](docs/released-cli.md) — the manual for the released tool: every command,
  flag, artefact and measurement behind the P0–P3 design.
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
