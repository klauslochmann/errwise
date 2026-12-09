# Errwise

**LLM observations. Tools that establish facts. Rules that gate.**

Errwise is an AI review agent for error-handling and reliability defects. An agent reads the code
with read-only tools, a rule file decides what blocks a build, and the results are written as
Markdown, JSON and SARIF with CI-friendly exit codes. It runs against a pull-request diff or a whole
repository, over OpenAI or OpenRouter.

## What we are building

The released tool assigns P0–P3 with a versioned policy, and that policy decides on *facts the model
reports about the code*: how far a failure reaches, who can trigger it, whether a test covers it. A
model cannot observe most of that. It guesses, and the guess is fed to deterministic code that turns
it into a severity. The arithmetic is deterministic; the input is not. Worse, the user sees
high-severity findings that the rest of the pipeline then withdraws, so the severity means less than
it appears to.

This repository is moving to three commands and three artefacts, so that the decision to block a
build rests on something a reader can check:

| Command | Reads | Writes |
| --- | --- | --- |
| `errwise exploration` | code | `exploration.json` — what the model saw and how uncertain the runs were |
| `errwise curate` | exploration files, a rule file | a rule file, as a candidate a human accepts |
| `errwise review --rules <file>` | code, a rule file | the gate file a PR check consumes |

No verdict is written into `exploration.json`: it carries what was seen and how many runs agreed, and
nothing a build could be failed on. The run does not score at all — no policy is applied to its
findings — so no severity exists that a later decision could mistake for a gate. Something that
carries a verdict will eventually be used as a gate, and a learning run is not a gate.

The **rule file** is the only place a gate decision is authored. Each rule carries a disposition, the
literal idiom it is about, the sites it was learned from, and the benign twins that keep it precise.
A finding blocks only when its rule says `blocking` *and* that rule's idiom occurs literally on the
lines the finding points at — so a mis-picked rule cannot block on a label alone.

In one line: **the model reports sites, the tool establishes facts, and the rules decide what
blocks.**

## Where we are

Implemented on this branch: `exploration` with its own pipeline, `curate`, and `review --rules` with
the anchor rule above. `--fail-on` is gone from `review`; a run given no rule file keeps the
historical P0/P1 band and says so on stderr.

`exploration` and `review` share a decision-free kernel — the file selection, the agent turn and the
union of the runs (`KernelOptions`, `select_unit`, `run_unit_turn`, `build_union`) — and differ only
above it: the exploration applies no policy and writes `exploration.json`, the review scores, gates
and writes the SARIF a scanner reads. The counter-check runs on **every** finding by default
(`--refute all`, `--refute-max 50`), and `--strict` confines the read-only tools to the reviewed
files.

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
| `src/review.rs`, `src/review/multi.rs` | the shared kernel (selection, turn, union) and the review that scores, gates and writes SARIF on top of it |
| `src/curate.rs` | the curation call and the checks the harness applies to what the model proposes |
| `src/rules.rs` | the rule file: the contract `review` refuses to run without |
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
