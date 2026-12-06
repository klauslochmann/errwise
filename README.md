# Errwise

**Findings can vary. Priorities don’t.**

Errwise is a CI-native review agent for error-handling defects. An LLM extracts
findings and evidence; deterministic Rust code assigns priorities. It works with
OpenAI or OpenRouter, reviews pull-request diffs or a full repository, and does
not require GitHub Copilot or MCP.

## What makes it different

The model returns only observations:

- one of twelve error-handling patterns (EH01–EH12),
- a source location and verbatim evidence,
- eight facts such as failure effect, exposure and observability,
- a confidence value for the observation.

It has **no severity, priority, risk or critical field**. A versioned policy
then applies ordered rules, first match wins. Every priority in the output names
the rule, policy version and facts that produced it. Missing facts are `unknown`;
they are never treated as the worst case. A P0/P1 decision with an unknown
decisive fact is downgraded to P2 and marked `unverified`.

This makes priorities repeatable for identical findings and policy input. It
does **not** prove that a finding is true. A wrong observation can be stably
wrong. Evidence validation and human review remain necessary.

## Install

Download a release binary for Linux (x86_64/aarch64), macOS or Windows from the
GitHub releases page, or build from source:

```sh
cargo install --path .
```

Errwise needs `git` only for `review diff` and `review repo`.

## Quick start

```sh
export OPENAI_API_KEY=...       # or OPENROUTER_API_KEY
errwise review diff \
  --repo . \
  --base origin/main \
  --head HEAD \
  --provider openai \
  --model gpt-5.1
```

Use `--provider openrouter` with a provider-prefixed model ID. The CLI exits
with:

- `0`: completed, no blocking finding,
- `1`: at least one blocking finding,
- `2`: technical or validation failure.

Artifacts are written to `.errwise/` by default:

- `findings.raw.json`: validated model observations, no priority,
- `findings.scored.json`: deterministic priorities and rule explanations,
- `review.md`: human-readable review,
- `results.sarif`: SARIF 2.1.0 for code scanning,
- `run.json`: status, model, duration and usage metadata,
- `coverage.json`: repository-mode coverage and skipped files,
- `baseline-diff.json`: baseline comparison, when configured.

By default a review runs `--runs 3` independent times and merges the results.
Each inner review is preserved in `run-1/`, `run-2/`, … and the merge adds:

- `runs.json`: status, duration and findings per inner review,
- `findings.union.json`: deduplicated union before scoring,
- `findings.jsonl`: scored findings with `runs_seen`/`runs_total`,
- `dedup-report.json` and `dedup.jsonl`: adjudication status, verdicts and
  costs; the verdict cache is `dedup-cache.jsonl`,
- `run.json`: the environment record (model, sampling parameters — `temperature`
  is `null` unless `--temperature` was passed — provider slug,
  policy/schema/prompt hashes, repo head/tree) for reproducibility.

`--runs 1` disables the union. `--dedup llm` (default) adjudicates candidate
pairs with the model; `--dedup exact` merges only identical fingerprints;
`--dedup off` keeps every run's findings. Adjudication that cannot be completed
falls back to `exact`. Use `--provider-slug` to pin the OpenRouter upstream and
`--temperature` to control sampling; temperature is omitted unless you set it,
so the provider default applies.

A submission that fails validation is sent back to the model with the errors
and the character-exact source lines, up to `--max-repairs` times (default 2).
The repair prompt prints the real line next to the rejected quote, because a
model that only sees its own rejected quote tends to reproduce it verbatim
instead of re-reading the file; sampling does not change that (the model
reasoned again and emitted the same character-identical wrong payload, at
`temperature 0` and with the provider default alike). A
quote that differs only by a trailing `,`/`;`, whitespace or a `\u{...}` escape
of a character the file contains literally counts as matching: the model read
the line, and presentation is not evidence quality.

A validation failure is a technical failure, not an empty successful review.
There is no silent pass.

## Full repository scans

```sh
errwise review repo \
  --repo . \
  --provider openrouter \
  --model anthropic/claude-sonnet-4 \
  --baseline .errwise-baseline.json \
  --baseline-aware
```

`repo` mode uses `git ls-files`, stable sorting, include/exclude globs and
size-bounded units. Findings must point to existing files, lines and verbatim
source quotes. Create a baseline from a reviewed run with:

```sh
errwise baseline create \
  --input .errwise/findings.raw.json \
  --output .errwise-baseline.json
```

Baseline states are `new`, `known`, `changed`, `accepted` and
`false_positive`. With `--baseline-aware`, only `new` and `changed` findings can
block. Accepted and false-positive entries stay visible in the report. Removing
a finding from a later scan produces a `fixed` entry in
`baseline-diff.json`.

Fingerprints currently use `path:pattern:line_start-line_end`; moved code can
therefore look new. Treat baselines as a review aid, not as proof of a fix.

## Offline scoring and validation

The deterministic parts run without an API key:

```sh
errwise validate --input findings.json --repo .
errwise score --input findings.json --output .errwise
errwise policy check --policy policy.yaml
```

`validate` checks the strict schema, forbidden severity fields, paths, line
ranges and source quotes. `score` repeats the same policy decision for the same
JSON and policy and writes byte-identical scored JSON.

## Policy

Show the built-in policy:

```sh
errwise policy show-builtin > policy.yaml
```

The built-in policy is German-labeled for historical reasons; rule IDs are
stable. An example custom policy is in [`examples/policy.yaml`](examples/policy.yaml).
Rules are ordered and use `all`, `any`, `pattern_id`, fact comparisons and
`any_other`. Unknown fields are rejected.

Priorities by intent:

- P0: externally reachable data/integrity damage, or material partial writes,
- P1: silent failures or recoverable failures escalating to a larger outage,
- P2: default / unverified / tested-and-observed paths,
- P3: logged or propagated diagnostic findings.

A policy change is a review-policy change and should be versioned and tested.

## GitHub Action

The composite action is in [`action.yml`](action.yml). A workflow example is in
[`.github/workflows/review-example.yml`](.github/workflows/review-example.yml).
The SARIF upload job needs `security-events: write`.

## Development

```sh
cargo fmt --all
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
```

Tests include golden policy cases, schema rejection of a severity leak,
evidence verification against real source lines, deterministic score bytes,
baseline transitions, CLI exit codes and provider request shape. Provider calls
are deliberately forced through a single `submit_findings` tool; free-form
answers are rejected.

## Scope and non-goals

Errwise reviews error handling. It is not a general AI reviewer and not a proof
that generated findings are correct. Executable witness tests and automated
fix verification are not part of the current scope. Findings should be reviewed
like any other automated review comment.

## Stability

Five independent full-repository reviews of the same frozen codebase produce
different findings. In our measurements, three runs merged with LLM dedup raise
the mean pairwise Jaccard similarity of the finding sets from 0.38 to 0.59 and
the number of findings seen by every invocation from 8 to 21. Priorities were
identical across runs for 20 of 21 such recurring findings.

The one remaining shift is not caused by the merge: the same defect is labelled
EH01 in some runs and EH02 in others, and the built-in rule `eh-r03` only matches
some patterns. That is a policy/taxonomy issue, documented with the raw numbers
in [`docs/stability-experiments.md`](docs/stability-experiments.md). The
measurement tool is in [`experiments/`](experiments/).

## Scientific background

The empirical starting point for Errwise's error-handling categories is a
large-scale study of 942 confirmed exception-handling bugs from 550 Python
projects. It identifies 12 root causes and 25 fix patterns:

> Jairo Souza, Eric Coelho, João Correia, Rodrigo Lima, Leopoldo Teixeira and
> Baldoíno Fonseca (2026). “Exception handling bugs in Python: An empirical
> study of root causes, fix patterns, and anti-patterns.”
> *Information and Software Technology*, 199, 108264.
> [https://doi.org/10.1016/j.infsof.2026.108264](https://doi.org/10.1016/j.infsof.2026.108264)

Errwise's EH01–EH12 categories are informed by this work but are not a
one-to-one reproduction of its root-cause taxonomy. They are adapted for
language-independent review and deterministic policy evaluation.

```bibtex
@article{Souza2026ExceptionHandling,
  author  = {Souza, Jairo and Coelho, Eric and Correia, João and Lima, Rodrigo
             and Teixeira, Leopoldo and Fonseca, Baldoíno},
  title   = {Exception handling bugs in Python: An empirical study of root
             causes, fix patterns, and anti-patterns},
  journal = {Information and Software Technology},
  volume  = {199},
  pages   = {108264},
  year    = {2026},
  doi     = {10.1016/j.infsof.2026.108264},
  url     = {https://doi.org/10.1016/j.infsof.2026.108264}
}
```

## License

Apache-2.0. See [LICENSE](LICENSE).