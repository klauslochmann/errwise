# Repo-wide units

A repo-wide run (`exploration repo`, `review repo`) puts every file of the
selection into **one agent turn**: the run builds a single inventory and the
model reads what it needs from that one context. That holds for a handful of
files and falls apart for a repository. This document records the failure, what
other reviewers do about it, and the design Errwise means to follow. Nothing here
is implemented yet.

## The failure, measured

The first repo-wide exploration of a 30-file, ~21k-line Rust repository, three
runs over the same commit, one model:

- run 1 reported 2 findings, run 2 three, run 3 six, before the union;
- the context compacted mid-turn — `compacting history (107 messages, 234833
  tok)` → `compacted to 30 messages` — and after it the model re-read files it
  had already read: `telegram.rs` 16 times, `mcp.rs` 9 times;
- every file was read at least once, so nothing was missed for want of time, yet
  recall stayed in single digits.

The cause is structural, not the model's. One turn has to hold every file it
reads; when it cannot, compaction drops what was read and the model reads it
again. That is the "lost in the middle" effect with a feedback loop. The earlier
note that a repo-wide run produced no findings over 63 files is the same failure.

The limit is not the file count, it is the *shape of the turn*: a diff review
selects hunks and stays small; a repo review selects whole files and does not.

## What the field does

Every product that reviews a whole repository splits the work. The patterns
below are what they have in common; the names are only there to show the pattern
is not invented here.

- **Isolated contexts, fan-out/fan-in** (Claude Code subagents): a subagent gets
  its own context window, reads its slice, and returns a *summary*, not the raw
  reads, so the parent's context never holds the file bodies. A cheap model does
  the exploring, an expensive one the judging.
- **A staged harness** (CodeRabbit): understand/plan → investigate with tools in
  a sandbox → review batches in parallel → *reconcile* the batches (cross-file
  defects only appear when the parts meet) → *verify* against the live code →
  publish. AST and a live call graph are built at run time rather than trusted
  from a stale index.
- **A cheap whole-repo outline** (Aider's repo map): tree-sitter extracts
  definitions and references only, elides the bodies, and a personalized PageRank
  over the symbol graph fits the most-connected signatures into a small token
  budget. The model sees the *interface* of the whole project and opens only what
  it needs.
- **A controlled feed** (SWE-agent's agent-computer interface): a windowed file
  viewer instead of `cat`, search results capped so a broad query forces a better
  one, tool output truncated, history pruned, the prompt prefix cached.
- **Change detection as a graph problem** (Cursor; Graphite/Bugbot): a Merkle
  tree over file contents plus per-chunk hashes so unchanged code is never
  re-reviewed, and *diff-context retrieval* that pulls the definitions and the
  callers around a changed symbol.

Two things follow for Errwise. First, the unit is the lever: shrink what one turn
has to hold. Second, the *context* around a unit (the callers, the imported
types) is what makes a small unit safe to judge — it must travel with the unit
without enlarging what the unit is responsible for.

## Language independence

Errwise reviews UTF-8 source text, not one language, so a parser cannot be
mandatory. The chunker is therefore a ladder, every rung producing the same
`Unit`, and a grammar is only an accelerator:

- **Tier 0 — text.** Blocks separated by blank lines, headings and form feeds.
  Coarse, but it never fails, and it covers the non-code files a repository
  contains.
- **Tier 1 — block scanner.** Nesting of `()[]{}` plus indentation runs, with
  string and comment skipping so a brace inside a literal does not count. Finds
  balanced blocks in brace languages and, through indentation or `end` keywords,
  in the rest.
- **Tier 2 — universal definition patterns.** One merged pattern set over
  `def|func|fn|function|class|struct|enum|interface|trait|type|impl|module` …
  `Name(…)`, the same idea as universal-ctags' optlib and the semantic libraries.
  Heuristic, and enough to name a unit and find its extent.
- **Tier 3 — tree-sitter.** Precise boundaries when a grammar is shipped. The
  grammars are optional (`--grammar`), never required: making them a dependency
  is exactly what would break language independence.

For the *graph* around the units, no language server is needed either:

- **Import lines are near-universally textual** — `use`, `import`, `include`,
  `require`, `from … import` give file-to-file edges with a pattern set.
- **Identifier co-occurrence** gives symbol edges: tokenize words, subtract a
  fixed multi-language stop list, and treat a shared identifier in another file
  as a weak edge. Ranking then works on any graph, so the same PageRank idea
  applies without a parser.
- **Callers are a `grep` for the symbol name.** For error-handling and
  reliability review that is usually enough: the anchors that matter are the
  enclosing block and whoever calls it, not full type semantics.

The honest limit: without a grammar the boundaries are heuristic. The exotic
shapes fall back to Tier 0. That is why it is a ladder and not a switch.

## What a unit is

A unit is **not a file**. It is a set of whole blocks, packed by a token budget
and by coherence:

- a large file becomes several units (a struct and its impl; a group of handler
  functions), each carried with the file's head — module declaration, imports,
  the types it needs — so the model can place it;
- small files are packed together into one unit when they belong together (same
  module or directory), so a unit may span files;
- packing stops at a token ceiling **without ever cutting a block in half**; a
  single definition larger than the ceiling is split into its logical blocks but
  keeps its enclosing signature as a wrapper.

Each unit plays two roles, and the two must not be confused:

- the unit itself is a **partition**: every line of the selection belongs to
  exactly one unit, and a finding has to sit on one of its lines — the unit is
  the *reportable* scope;
- the anchors around it are **context**: the referenced definitions, the callers.
  They are read and may be cited as further evidence, but a finding on an anchor
  line is not reportable. Context grows; responsibility does not.

The existing pipeline already speaks this language: a selection is a list of
`path` plus line ranges, and the diff mode already turns hunks (± context lines)
into ranges. The repo mode is the one place that returns the whole file as a
single range. Composing units is a change in how those ranges are produced, not a
change to the turn, the submission, or the union.

## Making the units: a model planner

The coherence question — which files belong together, which are generated or
vendored and can be dropped — is the one part of chunking that heuristics are bad
at and a model is good at. So a model is asked that question, and only that
question:

- **Input is small and deterministic**: the directory tree, the file names and a
  line count per file. No source text, so the call is cheap.
- **Output is a schema, not prose**: a list of *groups*, each a list of paths that
  belong together, plus a list of paths to drop (generated, vendored, out of
  scope). The model does not budget: it never counts bytes and never has to
  respect a ceiling.
- **The packer turns groups into units.** [`units::plan`](repo-units.md) packs each
  group to the budget — splitting a group too large for one unit, never merging
  two groups — so the budget, the partition and the oversized flag are enforced
  by code, not by the model. The grouping is the coherence boundary: a unit never
  spans two groups.
- **What is validated is the grouping**: every path either grouped or explicitly
  dropped, no invented path, and the dropped set is what the caller asked for
  (an `--include`d file is not silently skipped). A refusal is returned as the
  tool's own result and the model repairs it in the same loop.
- **There is a deterministic floor**: if the call fails or the grouping stays
  invalid, the packer plans alone — whole files, packed by budget. The model is
  an optimisation over the packer, never a dependency, and the packer is in the
  path either way. It is what makes the planner measurable: the floor is the
  baseline a planner has to beat.

The planner exists: `src/planner.rs` renders the tree (`input`), checks a
submission (`check`) and packs a checked grouping per group (`plan`);
`prompts/units.md` is its system prompt (the one prompt without a scope suffix —
grouping does not vary with the vocabulary), `schemas/units.schema.json` is its
submit shape, and `providers::units_contract()` frames the call.
`review::one_shot_checked` returns a refused submit as the tool's own result, so
the model repairs a grouping the check cannot use in the same call. Run it
without touching the CLI:

```sh
cargo run --quiet --example units_plan -- \
  --repo <repo> --provider openrouter --model <id> --budget 65536 --files 8
```
Against a 68-file repository it planned 27 units, dropped 8 files (a lock file,
two licence texts, two search-engine stubs, generated demo assets, a packaged
archive) and flagged three files oversized; its first submit was refused and
repaired, which is the check doing its job.

The floor exists: `src/units.rs` is `plan(files, options) -> Vec<Unit>`, a pure
partition of a file list (`path` + `bytes`) into budget-sized subsets, with no
contents and no language. It never splits a file — one larger than the budget
stands alone and is flagged `oversized`, which is the hook for the block scanner.
Try it without touching the CLI:

```sh
cargo run --quiet --example units -- --budget 65536 --files 8 <repo>
```

**State.** The plan is not written to an artefact that another run reads back.
Errwise stays stateless: a run is self-contained, and the units it used are
reported in its own `run.json`/`coverage.json`, not offered as input. Two
consequences, both accepted:

- the same commit planned twice may give two different partitions, so runs are
  not comparable unit by unit; fingerprints and baselines are revision-scoped
  already, and this adds one more reason they are;
- **the runs become independent samples** of what a repo review can find, which
  is what the multi-run union wants: different groupings see different things.

For a repo-wide run the partition therefore depends on a model call, and that is
now the **default** rather than an option — the deliberate trade: an out-of-the-box
run has to cope with a repository it was never sized for, and the alternative
(turning a large tree into one turn, or refusing it) is worse. Two ways out stay
open, and both are deterministic: `--units pack` packs by budget with no model
call, and `--units off` is the old single turn. The CI gate is the diff review,
where the diff is the partition and the planner never runs.

## Rollout

- **Step 1 — pack whole files.** *Built.* `--units pack` (or `plan`) makes a
  repo-wide run one turn per unit: the selection is planned into units, each unit
  gets its own inventory and its own turn, and the turns' findings are merged
  into the run's one report before the union, dedup and refutation pass over it.
  `--units plan` is the **default**, because a repository should not have to be
  sized by hand before it can be reviewed; `pack` and `off` are the deterministic
  choices. A diff run is untouched — the diff is already the partition — and a
  selection that already fits one unit skips the planning call, so a small
  repository costs no more than before. `--unit-bytes` and `--unit-files` size the
  units. Only the within-file split is missing.

  **A unit confines its read tools to its own files.** That is the point: a unit
  that may read anything is as wide as the single turn it replaced, and the
  compaction/thrash comes straight back. `--unit-reach repo` gives the reach back
  — useful when a unit has to cite a caller — at exactly the cost the units exist
  to remove. The confinement is the default and it is reported in the log.

  **Units run in parallel, up to five at a time** (`--unit-parallel`, default 5).
  They do not depend on each other, and a repository of many small units would
  otherwise spend the whole run on round-trips it could overlap. The merged report
  is reassembled in plan order, so it does not depend on which unit finished
  first; `--unit-parallel 1` is sequential.
- **Step 2 — block scanner.** *Built.* `src/blocks.rs` cuts a file that exceeds
  the budget at its block boundaries — bracket nesting and indentation, with
  strings and triple-quoted docstrings skipped — and the pieces become turns of
  their own, each piece its own reportable scope. The scanner is a heuristic; the
  one thing it guarantees is that the ranges **tile the file exactly**, so a bad
  guess about a language can never lose a line. A file that ends up in one piece
  is one unit, as before. The file head is not injected: the piece's files stay
  readable, so the model can look at the head itself.
- **Step 3 — the planner.** *Built.* `--units plan` asks the model for the
  grouping and the drop list, the harness checks it, and a refusal returns to the
  model to repair. A dropped file is not reviewed and is reported as skipped.
- **Step 4 — anchors and ranking, if measured need.** Dependency anchors and a
  ranked outline, added only where the numbers ask for it. A graph, a cache and a
  full index are deliberately *not* part of any step so far.

Each step is measurable against the same commit with `gym`, and the union,
dedup and refutation passes already exist as the reduce step, so the map-reduce
shape costs no new machinery.

## Sources

Consulted, via web search summaries unless fetched directly — read the patterns,
not the wording:

- Claude Code subagents: `code.claude.com/docs/en/sub-agents`.
- CodeRabbit context engineering and the review harness:
  `coderabbit.ai/guides/agentic-context-engineering`.
- Aider's repo map: `aider.chat/docs/repomap.html` and
  `aider.chat/2023/10/22/repomap.html`.
- SWE-agent's agent-computer interface: `swe-agent.com`; the paper,
  <https://arxiv.org/abs/2405.15793>.
- Cursor's codebase indexing: `cursor.com/blog/secure-codebase-indexing`.
- Graphite's full-repo-vs-diff note:
  `graphite.com/guides/ai-code-review-context-full-repo-vs-diff`.
- universal-ctags: <https://docs.ctags.io/>.
