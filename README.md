# Errwise

**LLM observations. Deterministic priorities.**

> The direction on this branch changes the second half of that line. See
> [What we are building](#what-we-are-building), and the design in
> [docs/rule-lifecycle.md](docs/rule-lifecycle.md).

Errwise is an AI review agent and CI-friendly CLI for error-handling and
reliability defects. It reviews pull-request diffs or whole repositories using
OpenAI or OpenRouter: the agent reads the code with tools and extracts findings
and evidence, while a versioned policy assigns P0–P3 in deterministic Rust
code. Results are written as Markdown, JSON and SARIF, with CI-friendly exit
codes. GitHub Copilot and MCP are not required.

## What we are building

The tool above assigns P0–P3 with a versioned policy, and that policy decides on *facts the model
reports about the code*: how far a failure reaches, who can trigger it, whether a test covers it. A
model cannot observe most of that. It guesses, and the guess is fed to deterministic code that turns
it into a severity. The arithmetic is deterministic; the input is not. Worse, the user sees
high-severity findings that the rest of the pipeline then withdraws, so the severity means less than
it appears to.

This branch replaces that with three commands and three artefacts, so that the decision to block a
build rests on something a reader can check:

| Command | Reads | Writes |
| --- | --- | --- |
| `errwise exploration` | code | `exploration.json` — what the model saw and how uncertain the runs were |
| `errwise curate` | exploration files, a rule file | a rule file, as a candidate a human accepts |
| `errwise review --rules <file>` | code, a rule file | the gate file a PR check consumes |

No verdict is written into `exploration.json`: it carries what was seen and how many runs agreed,
and nothing a build could be failed on. Something that carries a verdict will eventually be used as
a gate, and a learning run is not a gate.

The **rule file** is the only place a gate decision is authored. Each rule carries a disposition,
the literal idiom it is about, the sites it was learned from, and the benign twins that keep it
precise. A finding blocks only when its rule says `blocking` *and* that rule's idiom occurs literally
on the lines the finding points at — so a mis-picked rule cannot block on a label alone.

In one line: **the model reports sites, the tool establishes facts, and the rules decide what
blocks.**

What is implemented on this branch, and what is still a design, is listed at the top of
[docs/rule-lifecycle.md](docs/rule-lifecycle.md). That document is the design; the rest of this
README describes the released tool, which this branch does not change.

> **Early technical preview:** v0.3.0 is the third release. The CLI is the
> product; the GitHub Action is a thin wrapper around the released binary.
>
> **Version note:** scope profiles, the gym, the health check, the tool-using
> review loop, the caller-context protocol and the literal search contract are
> part of v0.3.0. `v0.2.0` predates caller context and the `error-handling-v3`
> search wording; `v0.1.0` predates the scopes and the review loop and its CLI
> and action do not accept `--scope`. Pin `v0.3.0` or build from source from a
> checkout of this revision.

## What a finding looks like

Given this code from the included test fixture:

```python
def write_ledger(db, entry):
    db.execute("INSERT INTO ledger VALUES (?)", entry)
    try:
        db.commit()
    except Exception:
        pass
    return True
```

A shortened finding from `review.md`:

```text
### P1

EH02 · payment.py:17–19 · Swallowed error

A failed ledger commit is swallowed; the caller receives success and a missing
transaction goes unnoticed.

- Rule: `eh-r03` · The failure acts without being observed
- Facts: observability=neither
- Evidence: `payment.py:19` — `pass`
- Suggestion: Roll back and return a failure, or propagate the commit exception.
```

The model's job is the pattern, location, verbatim evidence, facts and message —
not the priority. The built-in policy assigns P1 through rule `eh-r03`, and the
exit code is `1` because P0/P1 findings block by default.

This example is reproducible offline from
`tests/fixtures/valid/swallowed-commit.json` with `errwise score`; see
[Offline scoring and validation](#offline-scoring-and-validation).

## Install

Linux and macOS, no root:

```sh
curl -fsSL https://raw.githubusercontent.com/klauslochmann/errwise/master/install.sh | sh
```

The installer detects your platform, downloads the release archive, verifies its
SHA-256 and installs to `~/.local/bin`. Set `ERRWISE_INSTALL_DIR` to change the
directory or `ERRWISE_VERSION` to pin a tag. A missing or mismatched checksum
aborts the install; there is no unverified fallback.

The Linux binaries are statically linked against musl, so one file runs on any
distribution — Alpine, Debian, Fedora, RHEL, openSUSE, Arch — regardless of
glibc, libssl or the installed package versions. Only a Linux kernel is
required; Rust is not needed to run them.

Release assets per target: `errwise-<target>.tar.gz` plus `.sha256` and a
combined `SHA256SUMS`. Targets are `x86_64-unknown-linux-musl`,
`aarch64-unknown-linux-musl`, `armv7-unknown-linux-musleabihf`,
`x86_64-apple-darwin`, `aarch64-apple-darwin` and `x86_64-pc-windows-msvc`.
Download and unpack by hand if you prefer.

Building from source needs Rust 1.85 or newer:

```sh
git clone https://github.com/klauslochmann/errwise.git
cd errwise
cargo install --path .
```

In every case the runtime requirements are:

- Git for `review diff` and `review repo`,
- an OpenAI or OpenRouter API key for reviews,
- a model that supports tool calling. A review round must be a tool call, and
  free-form answers are never parsed.

## Quick start

Review a whole repository with one run, so the first pass is inexpensive. The
explicit `--scope` names the vocabulary to look for:

```sh
export OPENAI_API_KEY=...

errwise review repo \
  --repo /path/to/your/repository \
  --scope error-handling \
  --include 'src/**/*.rs' \
  --provider openai \
  --model gpt-5.1 \
  --runs 1
```

`review repo` scans every tracked file (`git ls-files`) instead of a diff. The
scope is not just an output filter: it selects the system prompt, the submission
schema and the built-in policy together, so the run cannot ask for one
vocabulary and validate or score against another. The default is
`error-handling`; pass `--scope reliability` for RE13–RE16 only or `--scope all`
for both. See [Review scopes](#review-scopes).

`--include` restricts the scan to source files. It is repeatable and takes
globs; the default is `**`, which scans everything tracked. The glob matches
whole paths, so use `'src/**/*.rs'` (or `'**/*.py'`, `'**/*.ts'`) rather than a
bare directory name. Default excludes (`target/**`, `node_modules/**`, `*.min.js`,
images and archives) still apply on top.

To review a pull request instead, use `review diff` with a base ref that exists
in your repository — `origin/main` or `origin/master`. The CLI default is
`origin/main`, the GitHub Action defaults to `origin/master`, and the diff starts
at `merge-base(base, head)`:

```sh
errwise review diff \
  --repo /path/to/your/repository \
  --base origin/main \
  --head HEAD \
  --scope error-handling \
  --provider openai \
  --model gpt-5.1 \
  --runs 1
```

For OpenRouter, set `OPENROUTER_API_KEY` and use a provider-prefixed model ID:

```sh
export OPENROUTER_API_KEY=...

errwise review repo \
  --repo /path/to/your/repository \
  --scope error-handling \
  --include 'src/**/*.rs' \
  --provider openrouter \
  --model anthropic/claude-sonnet-4 \
  --runs 1
```

Exit codes:

- `0`: completed, no blocking finding (a hint that missed the run quorum does
  not block),
- `1`: at least one blocking finding,
- `2`: technical or validation failure. A failed review is never reported as a
  clean pass.

Artifacts are written to `.errwise/` by default:

- `review.md`: human-readable review,
- `findings.raw.json`: validated observations without priorities,
- `findings.scored.json`: priorities, matched rules and explanations,
- `findings.jsonl`: one flat scored finding per line; a multi-run review adds
  `runs_seen`, `runs_total`, `runs_required`, `agreement_quorum` and
  `advisory`, and a counter-checked review adds `refuted`, `refutation_verdict`
  and `refutation_reason`,
- `refutation.jsonl`: append-only progress of the counter-check, one line per candidate as it starts and as it finishes,
- `results.sarif`: SARIF 2.1.0 for code scanning,
- `run.json`: status, model, sampling, scope, prompt id, policy/schema/prompt
  hashes, the provider endpoint and the names of extra headers, plus
  reproducibility metadata,
- `coverage.json`: reviewed and skipped files in repository mode,
- `baseline-diff.json`: baseline comparison, when configured,
- `units/unit-NNN/status.json`: per-unit attempts and the computed summary,
- `units/unit-NNN/rounds.jsonl`: one JSON object per round, appended live while
  the unit runs.

### Endpoint and extra headers

Two environment variables point a run at something other than the provider's
public API — a gateway, a proxy, an Azure-style deployment URL or a local mock
server — and add request headers on the way:

```sh
export ERRWISE_ENDPOINT=https://gateway.example/v1/chat/completions
export ERRWISE_HEADERS='X-Api-Version: 2025-11-01; CF-Access-Client-Id: abc'
```

- `ERRWISE_ENDPOINT` applies to every provider.
  `ERRWISE_ENDPOINT_OPENAI` and `ERRWISE_ENDPOINT_OPENROUTER` apply to one
  provider each. Precedence: provider-specific, then generic, then the built-in
  default.
- `ERRWISE_HEADERS` is a `;`-separated list of `Name: value` pairs. The first
  colon separates name from value, so a value may contain colons. The same
  variables exist per provider: `ERRWISE_HEADERS_OPENAI`,
  `ERRWISE_HEADERS_OPENROUTER`. For the same header name the provider-specific
  value wins.
- The headers are sent with every call of the run, including the deduplication
  and counter-check calls. An `Authorization` header set this way replaces the
  bearer token built from the API key variable, so a gateway can use its own
  credential format.
- A URL that is empty, unparsable or not `http`/`https` fails before the first
  request, as does a malformed header list or an empty header value. Exit code
  `2`, like any other configuration error.
- `run.json` records the endpoint actually used, whether it was overridden, and
  the header *names*. Header values are never written: they may be credentials.
- `ERRWISE_INSECURE_TLS` turns certificate verification off, for an internal
  gateway with a self-signed certificate. It has to be set explicitly to `1`,
  `true` or `on`; any other non-empty value fails as a configuration error
  instead of guessing. A run that used it warns on stderr and records
  `insecure_tls: true` in `run.json`: the run is weaker evidence than one over a
  verified connection. `errwise health` gives the same flag, and its TLS advice
  only suggests it when verification was actually on.

### Reasoning effort

Newer OpenAI models reject a function tool call while reasoning is on:

```
Function tools with reasoning_effort are not supported for gpt-6-sol in
/v1/chat/completions. To use function tools, use /v1/responses or set
reasoning_effort to 'none'.
```

Errwise always forces a tool call, so the run has to say which effort to use.
Each provider has its own variable, because they spell the value differently:

```sh
export ERRWISE_REASONING_EFFORT=xhigh             # openai, written flat
export ERRWISE_REASONING_EFFORT_OPENROUTER=high   # openrouter, as reasoning.effort
# both take: none, minimal, low, medium, high, xhigh, max
```

- The variable of the *other* provider is a configuration error (exit `2`)
  rather than a value that is silently dropped: a run that looks pinned while it
  ran at the provider default is worse than one that fails.
- An unset effort means the provider's own default. On OpenRouter that is
  usually `medium`, so a comparison against a run pinned to `high` is not a
  comparison of models. `--no-reasoning` is the other OpenRouter setting, written
  as `reasoning.enabled: false`; on OpenAI the same flag means
  `reasoning_effort: none`, the only value that lets a tool call through there.
- An empty value counts as unset: an exported-but-empty variable is not a
  configuration.
- Any other value fails before the first request, naming the accepted ladder and
  the variable that was set. Which values a *model* accepts is the provider's
  business: `gpt-6-sol` takes all of them, `gpt-6.1-sol` rejects `none` and
  `minimal` and needs the Responses endpoint for any tool call with reasoning.
- `--no-reasoning` combined with an effort is a contradiction on either provider
  and fails before the first request.
- Recorded in `run.json` as `reasoning_effort` next to `temperature`: it decides
  whether a tool call is possible at all, so two runs that differ here are not
  comparable.
- `errwise health` sends the same value and prints it as `effort` in the report,
  so the probe answers the question a review would ask. Note that the probe caps
  its answer at 32 tokens: a model that spends that budget on reasoning finishes
  without a tool call and reports `truncated`, which is a statement about the
  probe, not about the review.

### Health check

Before a long review run, one call answers whether the configuration works at
all:

```sh
errwise health --provider openrouter --model deepseek/deepseek-v4.1-flash
```

The call is not a reachability ping. It sends the kind of request a review
sends — a forced tool call with a strict schema — with the smallest possible
answer, and reports what came back:

```
errwise health: ok
  provider      openrouter
  model         deepseek/deepseek-v4.1-flash
  endpoint      https://openrouter.ai/api/v1/chat/completions  (built-in default)
  api key       OPENROUTER_API_KEY set, 73 chars, sha256:1a2b3c4d5e6f…
  latency       812 ms
  http          200 (2)
  response id   gen-1730000000-AbCdEf
  finish        tool_calls
  usage         {"prompt_tokens":42,"completion_tokens":8,"total_tokens":50}
  tool result   {"ok":true,"answer":"errwise"}
```

A failure is classified rather than summarised, because "the request failed" is
not actionable at the moment a CI job is red:

- `missing_api_key`, `invalid_api_key_encoding`,
- `invalid_configuration` (bad endpoint or header list, before any request),
- `dns_failure`, `connection_failed`, `tls_failure`, `timeout`, `transport`,
- `http_status` (with the status, the response headers worth seeing and the
  provider's own error object),
- `invalid_json`, `invalid_response`, `missing_tool_call`,
  `invalid_tool_arguments`, `truncated`.

Every failure carries the error, the response body excerpt where one arrived,
the request as it was built — endpoint, whether it was overridden, the *names*
of the extra headers — and a short list of next steps. The API key is reported
by variable name, whether it was set, its length and a truncated SHA-256 digest;
its value is never printed, and neither are header values, which may be
credentials. `--json` prints the same report as JSON for a job to assert on.
`--timeout` (default 60, `ERRWISE_HEALTH_TIMEOUT`) sets the per-request
deadline, well below the review deadline of 600 s.

Exit code `0` when the probe answered, `2` otherwise.

### Debugging a rejected request

A provider that rejects a request says why in the response body, and a strict
schema rejection names the offending keyword. That body is only useful next to
the request that caused it, so one variable writes both to disk:

```sh
export ERRWISE_DEBUG_DIR=/tmp/errwise-dump
errwise review repo --repo . --include 'src/**'
```

Every request and its answer land in that directory as
`0001-request.json`, `0001-response.json`, `0002-request.json`, … in the order
they were sent — review rounds, the dedup adjudication, the counter-check and
`errwise health` alike, because all of them use the same transport.

- The request file holds the URL, the full body and the header *names*.
  Credentials are not written: the bearer token and an `Authorization` header
  from the environment both appear as a note. The dump is meant to be attachable
  to a bug report.
- The answer file holds the status, the HTTP version, all response headers and
  the body, pretty-printed when it is JSON. A transport failure that produced no
  answer is dumped as `…-transport-error.json` instead.
- The variable is unset by default, and unset or empty writes nothing. A path
  that cannot be created warns on stderr and the run continues: a debugging aid
  must never be the reason a review fails.

## Errwise gym

`errwise gym` is a synthetic benchmark with a known answer key: 83 seeded
error-handling and reliability defects and 58 deliberate benign twins. It
measures what the model campaigns could not — whether findings are real
(precision) and whether real defects are missed (recall) — without touching the
reviewed project or exposing the answer key to the reviewer.

```sh
errwise gym prepare --repo-dir .errwise-gym/repo
errwise gym run --repo-dir .errwise-gym/repo --output .errwise-gym/review \
  --scope reliability \
  --provider openrouter --model deepseek/deepseek-v4.1-flash --runs 1
errwise gym score --input .errwise-gym/review/findings.scored.json
```

`gym run` grades only the cases of the selected scope, so the benchmark can be
run per vocabulary. `gym prepare` and `gym run` default to `error-handling`;
`gym score` defaults to `all` because a scored report may contain either
vocabulary. Raw findings are validated against the selected scope's schema, so
a mixed raw report cannot be re-graded through a narrower scope — feed it
`findings.scored.json`, or use `--scope all`. Scoring is offline and
deterministic. See [docs/gym.md](docs/gym.md) for the corpus, matching rules
and how to read the result. The corpus covers every EH pattern, including
multi-line, cross-function and cross-file cases; when comparing models, read the
per-pattern results first — a pooled recall is dominated by whichever pattern
has the most cases. A first two-model run on the bundled corpus — `gpt-6-sol`
and `gpt-6-luna`, one run each, with the cost, token and miss data — is written
up in [docs/gym-sol-luna.md](docs/gym-sol-luna.md), with a second run on the
hardened corpus in [docs/gym.md](docs/gym.md#second-measurement-the-hardened-corpus-2026-12-08).

## What Errwise detects

The model must classify each observation as one of twelve error-handling
patterns or four evidence-bound reliability patterns:

| ID | Pattern | ID | Pattern |
|---|---|---|---|
| EH01 | Ignored error result | EH07 | Panic on recoverable path |
| EH02 | Swallowed error | EH08 | Partial write |
| EH03 | Silent wrong default | EH09 | Retry misuse |
| EH04 | Destructive wrapping | EH10 | Log-and-continue |
| EH05 | Generic catch or overbroad type | EH11 | Missing cleanup |
| EH06 | Missing expected handler | EH12 | Error erasure or lost context |
| RE13 | Non-idempotent retry | RE15 | Unbounded retry or resource growth |
| RE14 | Missing timeout or I/O bound | RE16 | Uncoordinated concurrent access |

The [reliability section](#reliability-categories-re13re16) defines the
evidence required for each RE pattern and cites the sources.

### Review scopes

`--scope` selects which defects a run looks for. A scope is not an output
filter: it picks the system prompt, the submission schema and the built-in
policy together, so a run cannot ask for reliability findings and then validate
or score them with the error-handling contract.

- `error-handling` (default): EH01–EH12 with the pre-scope prompt and policy
  v0.2.0. Pattern IDs, policy rules and finding fingerprints stay
  `path:pattern:line_start-line_end`; the run-level input fingerprint is scoped
  and is not comparable across scope profiles.
- `reliability`: RE13–RE16 only, with its own prompt and policy v0.2.0. The
  EH-specific rules are not part of this profile.
- `all`: both vocabularies in one prompt, with the combined policy v0.4.0. Its
  generic EH rules are explicitly bounded to EH01–EH12 so they cannot preempt
  the RE rules.

`run.json` records the scope, the prompt id (`error-handling-v3`,
`reliability-v3`, `all-v3`) and the hashes of the prompt, schema and policy that
were actually used. The id moved to `-v2` with the caller-context protocol (a
v1 run could not read a caller) and to `-v3` when the search tool was spelled
out as a literal substring rather than a regex, so a v3 finding set must never
be compared with a v2 or v1 one as if only the model had changed. `--scope` is
available on
`review diff`, `review repo`, `validate`, `score`, `baseline create`, `policy`
and `gym`; `gym score`
defaults to `all` because an existing report may contain either vocabulary.

Errwise is language-independent: it reviews UTF-8 source text and does not need
to compile the project. Diff mode limits findings to the changed lines; repo
mode uses `git ls-files`. Include/exclude globs and file/unit size limits bound
the work. `--max-units` fails instead of silently truncating an oversized scan.

Scopes change more than the output filter. `--scope reliability` asks only
about RE13–RE16, and findings from the other vocabulary cannot be validated or
scored through it. A diff with no relevant mechanism can legitimately return an
empty result; that is a scoped answer, not a failed review.

### Extending the prompt

`--extend-prompt FILE` appends the file's text to the built-in prompt of the
selected scope. It is for rules the built-in prompt cannot know: the idioms of
a language the model keeps missing, or a project convention that turns a
pattern into a defect.

```bash
cat > rules.md <<'EOF'
Rust-specific review rules:
- A `?` on a poisoned `Mutex::lock` is EH02 (swallowed error), not EH07.
- `unwrap()` on a `JoinHandle` from a worker pool is EH06 (missing handler).
EOF
errwise review diff --scope error-handling --extend-prompt rules.md
```

The extension adds to the prompt, it does not replace it. The built-in prompt
is sent first and stays in force, so the pattern vocabulary, the evidence rules
and the submission tool contract cannot be removed — a run cannot be talked out
of quoting a real line, or into a pattern outside its scope. The extension is
appended verbatim after it, and a marker line separates the two.

Cost and reproducibility:

- The extension is a normal prompt token cost and is billed on every review
  call in the unit. Keep it short; the cap is 256 KiB and a file past it is
  refused.
- `run.json` records `prompt_id` as `<scope>+ext` and a `prompt_extension`
  object with the file path and its own digest, so a run says which rules it
  used and can be repeated from the same file. The digest covers the
  whitespace-normalised text.
- `agentic_prompt_sha256` stays the digest of everything that was sent, so an
  extended run never shares a prompt digest with the built-in run of the same
  scope. Comparing the two is the point.
- A missing, unreadable, empty, non-UTF-8 or oversized file fails the run with
  exit code 2 before the first model call. Reviewing without the rules you
  asked for would be worse than not reviewing at all.

`--extend-prompt` is available on `review diff`, `review repo` and
`gym run`, so a language-specific rule can be measured against the
known-answer corpus instead of only being trusted.

## Deterministic priorities, not deterministic detection

The model returns only:

- one of EH01–EH12 or RE13–RE16,
- a source location and verbatim evidence,
- eight facts: failure point and effect, data class, blast radius, exposure,
  test coverage, observability and recoverability,
- a confidence value for the observation.

The schema has **no severity, priority, risk or critical field**. A versioned
policy then applies ordered rules, first match wins. Rule-based priorities name
the rule, policy version and facts that produced them.

Missing facts are `unknown`; they are never treated as the worst case. A P0/P1
match with an unknown decisive fact is downgraded to P2 and marked `unverified`.

This makes priorities repeatable for identical findings and policy input. It
does **not** make detection repeatable, and it does not prove that a finding is
true. A wrong observation can be stably wrong.

The counter-check is the one deliberate exception, and it only moves in one
direction: it can turn a blocking finding into a reported, non-blocking one when
the code proves it wrong, but it never raises a priority. See
[Counter-checking blocking findings](#counter-checking-blocking-findings).

Every submission is validated before scoring:

- unknown fields and severity leaks are rejected,
- paths, line ranges and verbatim source quotes must match the repository,
- findings outside the diff's changed lines are rejected in diff mode,
- an invalid submission is sent back with the validation errors and exact source
  lines, up to `--max-repairs` times (default 2),
- a submission that remains invalid fails the review instead of producing an
  empty successful result.

## Repeated runs and deduplication

By default, a review runs `--runs 3` independent times and merges the findings.
This improves detection in our experiments, but costs roughly three review
passes plus deduplication. Use `--runs 1` for the cheapest run.

Each inner review is preserved in `run-1/`, `run-2/`, and so on. The merged
output adds:

- `runs.json`: status, duration and findings per inner review,
- `findings.union.json`: deduplicated union before scoring,
- `dedup-report.json` and `dedup.jsonl`: adjudication status, verdicts and
  costs; the verdict cache is `dedup-cache.jsonl`.

`findings.jsonl` also gains `runs_seen` and `runs_total`. In multi-run mode,
`findings.raw.json` contains the same merged pre-scoring union as
`findings.union.json`; the individual observations remain in
`run-N/findings.raw.json`.

Deduplication modes:

- `--dedup llm` (default): the model adjudicates candidate pairs,
- `--dedup exact`: merge only identical fingerprints,
- `--dedup off`: keep every run's findings.

If LLM adjudication cannot be completed, Errwise falls back to `exact`.

### Blocking needs agreement between runs

A finding blocks only when the runs agree on it. A finding whose priority is in
`--fail-on` (by default `P0,P1`) blocks only if it was reported by **more than
half** of the completed runs. Anything below that is still reported, keeps its
priority, and is marked as a hint: `review.md` prints `advisory, not blocking`,
`findings.jsonl` carries `advisory: true`, and SARIF raises it as a `warning`
instead of an `error`. A hint never changes the exit code.

| runs completed | 1 | 2 | 3 | 4 | 5 |
|---|---|---|---|---|---|
| runs that must report it | 1 | 2 | 2 | 3 | 3 |

The gate needs a deduplicated union, so it is disabled under `--dedup off`,
which keeps every run's findings separate; `run.json` says so. A pair the
dedup adjudicated as `unsure` counts towards agreement without merging the
findings. A failed run carries no findings and is not in the denominator, so
the quorum rests on the completed runs; `run.json` and stderr warn when a run
fails, because fewer completed runs lower the bar. `findings.jsonl` records
`runs_seen`, `runs_total`, `runs_required`,
`agreement_quorum` and `advisory` per finding, and `run.json` carries the
`agreement` summary. With `--runs 1` there is no quorum question and a finding
blocks on its priority as before.

Use `--provider-slug` to pin an OpenRouter upstream. `--temperature` is omitted
unless you set it, so the provider default applies. `run.json` records the
model, sampling parameters, provider slug, policy/schema/prompt hashes and
repository head/tree.

## Counter-checking blocking findings

A blocking finding is the most expensive mistake the tool can make: it stops a
merge, and if it is wrong it costs trust. Before the report is written, every
finding that would block gets one adversarial second opinion: a bounded agentic
call that tries to refute it from the code — the caller, the configuration, the
language. A finding is refuted only with a quoted source line that shows the
defect cannot happen or is already handled.

A refuted finding keeps its priority (the policy stays deterministic) but is
reported as **not blocking**: `review.md` marks it, SARIF raises it as a
`warning`, and it does not change the exit code. A refutation whose evidence does
not validate, a provider error, or an exhausted budget leaves the finding
blocking.

The check runs on the union once, only on the findings that would block, so it
costs little. It is on by default:

- `--refute blocking` (default) checks every blocking finding,
- `--refute off` disables it,
- `--refute-model` uses a different (usually cheaper) model,
- `--refute-max` caps the findings checked per run,
- `--refute-steps` caps the rounds per finding.

Verdicts are cached in `refute-cache.jsonl`, keyed on the finding, the source
revision, the prompt, the schema and the model: a verdict never survives a code
change. `refutation.jsonl` is an append-only progress log: a `start` header, a
`candidate`/`start` line before each check and a `candidate`/`outcome` line
after it, then a `summary` — flushed line by line, so a run waiting on a model
call is visible while it waits. `run.json`
carries a `refutation` summary. Design notes: `docs/refutation-pass.md`.

### OpenRouter parameter filtering

An OpenRouter request carries `provider.require_parameters: true` by default:
rather than let an endpoint silently ignore a parameter, errwise asks the router
to keep only endpoints that advertise every parameter the request contains.

That filter can empty the pool. Every `openai/gpt-6-sol` endpoint omits
`temperature` and `parallel_tool_calls`, and errwise sends the latter always, so
the router answered `404 No endpoints found that can handle the requested
parameters` before any model saw the request. Nothing in that response names the
parameter responsible.

The client therefore retries once, without the filter, but only when the refusal
is recognisably a routing refusal — the same 404 for a misspelled model is
returned unchanged. The retry warns on stderr, because the run is no longer the
one that was requested: the provider may now drop a parameter that was pinned.
Pinning `--provider-slug` switches the filter off from the start, since routing
is already decided and the filter could only reject the one endpoint that was
asked for.

## Full repository scans and baselines

```sh
errwise review repo \
  --repo . \
  --provider openrouter \
  --model anthropic/claude-sonnet-4 \
  --baseline .errwise-baseline.json \
  --baseline-aware \
  --runs 1
```

Create a baseline from a reviewed run, selecting the scope that matches the
input (a baseline built from EH-only findings does not cover the RE findings of
a later `--scope all` run):

```sh
errwise baseline create \
  --input .errwise/findings.raw.json \
  --output .errwise-baseline.json \
  --scope error-handling
```

Baseline states are `new`, `known`, `changed`, `accepted` and `false_positive`.
With `--baseline-aware`, only `new` and `changed` findings can block. Accepted
and false-positive entries stay visible. A finding that disappears from a later
scan produces a `fixed` entry in `baseline-diff.json`.

Fingerprints currently use `path:pattern:line_start-line_end`; moved code can
therefore look new. Treat baselines as a review aid, not as proof of a fix.

## Policy

Show and customize the built-in policy:

```sh
errwise policy show-builtin > policy.yaml
errwise policy check policy.yaml
```

`show-builtin` prints the policy of the selected scope (`--scope`, default
`error-handling`): `error-handling` v0.2.0, `reliability` v0.2.0 or the combined
`all` v0.4.0. Pass a policy to a review with `--policy policy.yaml`; without it,
the scope's built-in policy applies. Rules are ordered and use
`all`, `any`, `pattern_id`, fact comparisons and `any_other`; unknown fields are
rejected. An example is in
[`examples/policy.yaml`](examples/policy.yaml).

Priorities by intent:

- P0: externally reachable data/integrity damage, or material partial writes,
- P1: silent failures, recoverable failures escalating to a larger outage, or
  material retry/timeout/boundedness/concurrency defects, or a concrete
  error-handling defect without external exposure or a material data class
  (rule `eh-r11`, the middle band),
- P2: unverified, or tested-and-observed paths,
- P3: logged or propagated diagnostic findings.

A policy change is a review-policy change: version it and test it.

## Offline scoring and validation

The deterministic parts run without an API key:

```sh
errwise validate --input findings.json --repo .
errwise score --input findings.json --output .errwise
errwise policy check policy.yaml
```

`validate` checks the strict schema and source evidence. `score` repeats the
same policy decision for the same JSON and policy and writes byte-identical
scored JSON. Both default to `--scope error-handling`; pass `--scope` so the
input is checked against the vocabulary that produced it. A raw `all` report
cannot be validated or scored with `error-handling` or `reliability` — use
`--scope all`. `gym score` is the exception: it also accepts a scored report.

## GitHub Action

[`action.yml`](action.yml) installs the released binary (checksum verified),
runs a review and exposes its exit code. A workflow example is in
[`.github/workflows/review-example.yml`](.github/workflows/review-example.yml):

```yaml
      - uses: klauslochmann/errwise@v0.3.0
        with:
          mode: diff
          base: ${{ github.event.pull_request.base.sha }}
          head: ${{ github.event.pull_request.head.sha }}
          provider: openai
          model: gpt-5.1
          api-key: ${{ secrets.OPENAI_API_KEY }}
          runs: "1"
```

The action also accepts `scope` (`error-handling`, `reliability`, `all`) and
`policy`; `scope` defaults to `error-handling` and selects the prompt, schema
and built-in policy. `errwise-version` defaults to `latest`; pin a tag for
reproducibility. SARIF upload to code scanning needs `security-events: write`.

The snippet above is the pre-scope core, without `scope`. With `v0.2.0` and
later the `scope` input is available, so the same step can select the prompt,
schema and built-in policy directly instead of passing `--scope` on the CLI.

## Privacy, cost and scope

- Selected source code and prompts are sent to the configured model provider.
  Check that provider's data policy before reviewing private code.
- Cost depends on repository size, model and `--runs`. Review usage is recorded
  in `run-N/run.json` (or `run.json` with `--runs 1`), dedup usage in
  `dedup-report.json`, and counter-check usage in the `refutation` summary of
  `run.json` and in `refutation.jsonl`, when the provider reports it. Start with
  `--runs 1` and a narrow diff.
- Errwise reviews error handling and selected reliability mechanisms. It is not a
  general AI reviewer.
- Findings are not proof of a defect. Review them like any other automated
  review comment.
- Executable witness tests and automated fix verification are not currently in
  scope.

## Stability

We measure instead of claiming. The strongest evidence is the gym: a synthetic
corpus with a known answer key, scored offline, reporting precision and recall
rather than agreement alone. On the hardened corpus (78 error-handling defects,
52 benign twins), one run each:

    gpt-6-sol:  63 of 78 defects found · precision 1.000 · recall 0.808 · $0.317607
    gpt-6-luna: 54 of 78 defects found · precision 1.000 · recall 0.692 · $0.010041

One run does not rank two models — this run inverts the ordering of the first —
so treat a single run as one sample. Corpus, matching rules and per-pattern
results are in [`docs/gym.md`](docs/gym.md).

Findings vary run to run; priorities do not. Repeated runs (`--runs 3`) raise
detection and keep priorities stable: over 15 reviews the union found 21 of 63
anchors in every invocation against 8 of 51 for single runs, and priorities were
identical for 20 of 21 recurring findings. Method and raw numbers:
[`docs/stability-experiments.md`](docs/stability-experiments.md), the cross-tool
baseline in [`docs/cross-tool-baseline.md`](docs/cross-tool-baseline.md) and the
184-file JavaScript campaign in
[`docs/campaign-javascript-service-corpus.md`](docs/campaign-javascript-service-corpus.md).

## How the review works

Each review unit is a short conversation, not a single prompt. The model starts
from an inventory of the unit's files and reviewed lines — and no source text —
and calls `read_file`, `list_files` and `search` to fetch what it needs before it
submits:

```sh
errwise review repo --max-steps 50
```

A round must call a tool (`tool_choice: required`); `submit_findings` is one of
them, so the model is never forced to submit, but it cannot finish by talking
either. Should a provider answer in prose anyway, it is never parsed: it is
nudged toward `submit_findings` rather than failing outright, and repeated
prose fails the unit. A submission that cites a file the model never read is
refused, so the review cannot degrade into answering from memory. The scope
selected for the run supplies the system prompt, the submission schema and the
built-in policy; validation, repair, priorities and exit codes work the same
way in every scope. Reach and cost are bounded, but a unit is not sealed: an
error-handling verdict often depends on the caller, so `read_file` and
`search` with `scope: "repo"` also reach the other files of the run. The reviewed unit
stays the *reportable* scope — a finding has to sit on a line under review, a
caller line can only be cited as further evidence — and caller context has its
own 1 MiB budget that the unit's own 2 MiB is never charged for. Beyond that,
the round budget defaults to 50 and is the primary cost control, and every round
is recorded per unit. A model that varies its searches without reading anything
new is nudged after three dry rounds and stopped after six. Errwise sends no
completion cap; a round cut off by the provider's default is still a typed error
that triggers a compaction, not a doomed replay.

Why this is the only way Errwise asks a model to review, what the cross-tool
baseline showed about it and how to measure it are in
[`docs/review-engine.md`](docs/review-engine.md) and
[`docs/agentic-vs-baseline.md`](docs/agentic-vs-baseline.md).

## Scientific background

Errwise's categories are informed by a study of 942 confirmed
exception-handling bugs from 550 Python projects. The study identifies 12 root
causes and 25 fix patterns:

> Jairo Souza, Eric Coelho, João Correia, Rodrigo Lima, Leopoldo Teixeira and
> Baldoíno Fonseca (2026). “Exception handling bugs in Python: An empirical
> study of root causes, fix patterns, and anti-patterns.”
> *Information and Software Technology*, 199, 108264.
> [https://doi.org/10.1016/j.infsof.2026.108264](https://doi.org/10.1016/j.infsof.2026.108264)

EH01–EH12 are adapted for language-independent review and deterministic policy
evaluation; they are not a one-to-one reproduction of that taxonomy.

<details>
<summary>BibTeX</summary>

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

</details>

## Reliability categories (RE13–RE16)

The error-handling vocabulary is deliberately narrow. Four reliability
categories extend it where the source shows a concrete failure mechanism, not
merely an architectural preference:

| ID | Category | What must be visible in the reviewed code |
|---|---|---|
| RE13 | Non-idempotent retry | A retry or redelivery repeats a non-idempotent effect with no visible idempotency key, deduplication or conditional write |
| RE14 | Missing timeout or I/O bound | An operation on an external resource has no visible deadline or cancellation path |
| RE15 | Unbounded retry or resource growth | A retry loop or accumulating resource has no visible limit |
| RE16 | Uncoordinated concurrent access | Shared state is used concurrently without the required synchronisation, or a lock spans a blocking or re-entrant call |

They are intentionally evidence-bound. A missing circuit breaker, a preference
for a different client library, or an unbounded structure whose size is already
limited by its caller is not a finding. RE13 is for repeated effects, not
read-only retries; RE16 needs shared mutable state, not simply the presence of
threads or `unsafe`.

The RE rules live in the `reliability` and `all` scopes. `eh-r07`–`eh-r10`
assign P1 only when facts support material impact (for example money or
business-critical data for a repeated charge, or service/system blast radius
for unbounded growth). `eh-r12`, the RE middle band, then grades a concrete
reliability defect without such material-impact evidence P1 — the same gap the
EH middle band closes, and it is identical in both scopes so a finding's
priority does not depend on which one ran. The model still never assigns
severity.

`eh-r11` (the middle band, `error-handling` and `all` scopes) covers the
concrete defects that the P0 rules reject because their gates are cut for a
networked service — no external exposure, no money or business-critical data
class, no service-wide blast radius — which is the shape of a local tool. It
grades them P1, so they block under the default `--fail-on P0,P1` instead of
being filed as a quiet P2. `degraded_only` and `unknown` effects are excluded:
the first is the weakest effect and `eh-r06` already grades it P3 when the path
is tested and observed, the second is not evidence. `eh-r12` excludes the same
two for the same reasons.

### Sources and how they were used

The reliability extension is a synthesis, not a reproduction of one taxonomy:

- Weijie Shao, Yuyang Gao, Fu Song, Sen Chen, Lingling Fan and JingZhu He
  (2023), “A Comprehensive Empirical Study of Bugs in Open-Source Federated
  Learning Frameworks.” The study separates 12 symptoms from 12 root causes
  and 18 fix patterns across 1,119 bugs. Its concurrency root cause and its
  hang/memory-leak symptoms motivate looking at synchronisation and resource
  lifetime; its symptom/root-cause separation supports keeping a classification
  vocabulary distinct from policy rules. Most of its categories (FL privacy,
  build/installation, framework API misuse) are out of scope for a
  language-independent reliability review.
  [arXiv:2308.05014v2](https://arxiv.org/abs/2308.05014v2) ·
  [DOI](https://doi.org/10.48550/arXiv.2308.05014)
- Xiaoxue Ma, Wanwei Zhan, Jiale Chen, Yishu Li, Jacky Keung and Federica Sarro
  (2025), “A Comprehensive Study of Bugs in Modern Distributed Deep Learning
  Systems.” Its 849 issues, 34 symptoms, 28 root causes and six fix patterns
  document communication timeouts/hangs, resource exhaustion and memory
  management as recurring failure modes. Those observations support RE14–RE16
  as review targets, but the paper is about distributed deep-learning
  frameworks, not general-purpose services; its environment, dependency and
  launcher categories were not imported.
  [arXiv:2512.20345](https://arxiv.org/abs/2512.20345) ·
  [DOI](https://doi.org/10.48550/arXiv.2512.20345)
- Roman Burdiuzha, “Software Reliability Engineering: SRE, DevOps, SLIs & SLOs”
  (Gart Solutions, published 2026-05-20, modified 2026-11-25). This is
  practitioner guidance, not an empirical bug taxonomy. It explicitly
  recommends idempotent retries, exponential backoff with jitter and retry
  limits, deadlines on synchronous external calls, and bounded queues/rate
  limits. These recommendations are the direct source for RE13–RE15 and for
  treating a fixed retry budget or explicit bound as a benign twin.
  [gartsolutions.com/software-reliability](https://gartsolutions.com/software-reliability/)

The distinction matters for interpretation: the first two sources establish
that these failure modes occur and that symptoms should not be confused with
root causes; the third supplies the operational design rules. None of them
validates Errwise's precision. The gym measures only whether the model finds
the seeded mechanisms and leaves their safe twins alone. The category-by-category
assessment, including rejected candidates, is in
[docs/reliability-review.md](docs/reliability-review.md).

<details>
<summary>BibTeX</summary>

```bibtex
@misc{Shao2023FederatedLearningBugs,
  author        = {Shao, Weijie and Gao, Yuyang and Song, Fu and Chen, Sen
                   and Fan, Lingling and He, JingZhu},
  title         = {A Comprehensive Empirical Study of Bugs in Open-Source
                   Federated Learning Frameworks},
  year          = {2023},
  eprint        = {2308.05014},
  archivePrefix = {arXiv},
  primaryClass  = {cs.SE},
  doi           = {10.48550/arXiv.2308.05014},
  url           = {https://arxiv.org/abs/2308.05014v2}
}

@misc{Ma2025DistributedDLBugs,
  author        = {Ma, Xiaoxue and Zhan, Wanwei and Chen, Jiale and Li, Yishu
                   and Keung, Jacky and Sarro, Federica},
  title         = {A Comprehensive Study of Bugs in Modern Distributed Deep
                   Learning Systems},
  year          = {2025},
  eprint        = {2512.20345},
  archivePrefix = {arXiv},
  primaryClass  = {cs.SE},
  doi           = {10.48550/arXiv.2512.20345},
  url           = {https://arxiv.org/abs/2512.20345}
}

@online{Burdiuzha2026SoftwareReliability,
  author  = {Burdiuzha, Roman},
  title   = {Software Reliability Engineering: SRE, DevOps, SLIs & SLOs},
  year    = {2026},
  url     = {https://gartsolutions.com/software-reliability/},
  urldate = {2026-12-07},
  note    = {Gart Solutions; published 2026-05-20, modified 2026-11-25}
}
```

</details>

## Development

```sh
cargo fmt --all
cargo clippy --all-targets -- -D warnings
cargo test --all-targets
```

Tests cover golden policy cases, severity-leak rejection, evidence verification,
deterministic score bytes, baseline transitions, CLI exit codes, provider
request shape and multi-run merging.

## License

Apache-2.0. See [LICENSE](LICENSE).
