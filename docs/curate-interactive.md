# Interactive curation — concept

Status: phases 1–4 are implemented (`src/curate/parallel.rs`, `session.rs`, `dialog.rs`,
`guidance.rs`). Rule retirement is still open. Extends `errwise curate` (see `documentation.md`).

## Why

`errwise curate` today is one model call over material capped at 64 KB. With many findings files most
observations land in `omitted` and never reach the model, and every judgement call the model makes
alone ends up in the candidate file without the user having been asked.

The goal: curate many findings and exploration files in parallel, find the patterns across them,
and ask the user for guidance where the code alone does not settle a question.

What stays as it is:

- the model proposes, the harness checks (`Curation::apply`);
- every model-proposed rule cites the observations it was learned from;
- a refuted observation never becomes a rule;
- the output is a candidate rule file until the user accepts it (`--write`).

## Flow

```
 many findings / exploration files
            │
   1. Gather    (no model)   load, merge duplicates, count recurrence
            │
   2. Map       (parallel, cheap model)  one call per batch → candidate patterns
            │
   3. Reduce    (one frontier call)      patterns + rules + guidance → proposals + questions
            │
   4. Dialogue  (user)                    accept / edit / reject / answer
            │
   5. Assemble  (no model)               Curation::apply checks → candidate file + report
```

### 1. Gather

- Load every `--from` file; `--from` takes several files and expands a quoted pattern
  (`'runs/*/findings.json'`).
- Merge observations that share path, overlapping lines and normalised quote. A merged observation
  keeps every source key and carries cross-round statistics: in how many of the loaded rounds it
  was seen, how often it was refuted.
- Pre-cluster by `rule_id`/`pattern_id`, then by directory. These clusters only shape the batches of
  step 2; they are **not** shown to the user. The user steers only through the model's questions.

### 2. Map

- Split the clusters into batches that each fit the material budget.
- One call per batch, concurrently (`--jobs N`). Each call submits candidate patterns through a tool:
  draft statement, cited observation keys, counter-examples, confidence.
- Cache per batch hash, as `review/refute.rs` does, so a rerun only pays for batches that changed.

Nothing is left out for budget any more; it is spread over calls.

### 3. Reduce

One frontier-model call sees the current rule file, all candidate patterns (not the raw
observations) and the project guidance. It submits:

- **proposals**: add, update, merge or split a rule, each citing observations;
- **questions**: structured `ask_user` entries with options, for anything the code does not settle.

Retiring rules is out of scope for now; existing rules the reduce step does not touch are kept.

### 4. Dialogue

The harness walks the proposals, largest evidence first:

```
[3/11] NEW  err-swallowed-io-result         blocking?
  "A function that returns io::Result must not discard it with .ok() or let _ ="
  Evidence: 14 observations · 6 files · 5 of 7 rounds · 1 refuted
    src/review/multi.rs:212   save_cache(...).ok();
    src/exploration.rs:88     let _ = fs::remove_file(&tmp);
  ? Is best-effort cleanup of temporary files (remove_file) an exception?
    (a) yes, carve it out as a benign twin   (b) no, it is a defect too   (c) other…

  [a]ccept  [e]dit  [r]eject  [d]amage category  [s]plit  [m]ore evidence  [l]ater
```

Question kinds:

| Kind | Example | Answer becomes |
|---|---|---|
| intent | "Is `unwrap()` in `tests/` acceptable?" | benign twin or `applies_to` exclusion |
| severity | "Would you ship this?" | `keep_damage` / `no_damage` |
| scope | "Specific to `git.rs`, or project-wide?" | statement and paths |
| conflict | "Cluster A calls X a defect; the counter-check refuted it in B" | which side wins |

A rejection asks for a one-line reason; it is recorded as guidance.

### 5. Assemble

Accepted and edited proposals go through `Curation::apply` unchanged in spirit, producing the
candidate rule file and the `CurationReport`.

## Guidance

Answers and rejections are stored project-wide (not per scope) in `errwise-guidance.yaml`, committed
and reviewed like code. (Not under `.errwise/`: that directory is git-ignored.)

```yaml
kind: errwise-guidance
version: 1
entries:
- id: g-0007
  decided: 2026-12-11
  rule_id: no-clobber-caller-supplied-input
  statement: An operation must not overwrite a caller-supplied path with generated defaults …
  question: "`no-clobber-caller-supplied-input` rests on a single report. Is it a practice …?"
  answer: a one-off bug, drop the rule
  effect: drop
```

Every curation reads it, so a question is not asked twice and a dropped rule is not proposed
again; the statement is kept because rule ids change between curations. Not yet built: a rule the
user dictates, citing `guidance/<id>` as evidence.

## Interaction is a file

Open questions and pending proposals are written to a session file (`curation-session.yaml`). The
terminal dialogue is one front end to it:

- `errwise curate --resume session.yaml` applies the answers in the file, without a terminal
  (CI, tests), and continues the session; one flag serves both, as answering and resuming turned
  out to be the same step;
- when stdin is not a terminal, the session file is written and the command exits.

Dialogue starts as line prompts, not a full-screen TUI. Before step 2 the command prints the number
of batches, the models and an estimated token count, and asks to proceed.

## Phases

1. Gather + parallel map/reduce, non-interactive. Removes the material cap on its own.
2. Session file with `--answers` / `--resume`.
3. Interactive terminal dialogue on top of the session file.
4. `guidance.yaml` read by curation (later possibly by review).

Later: rule retirement.
