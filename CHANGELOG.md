# Changelog

## Unreleased

### Added

- An agent skill, `skills/errwise/SKILL.md`: a coding agent runs `errwise` on the current changes,
  checks and explains the findings, and fixes them on request.

## 0.12.0 — 2026-12-23

### Changed — the gate

- **The damage pass names the ordinary trigger and judges reported failures by what the user is
  left with.** `prompts/damage.md` corrects four reasoning errors that kept block-worthy defects
  from blocking: of several triggers it names the one met first in everyday use, not a descriptor
  limit or a full disk; ordinary machine state (files, permissions, certificates, ports, settings)
  is `normal_use`, not `environment_fault`; a reported failure is `none` only when the caller can
  act on it; and the "non-zero exit is not a crash" exception covers one-job command-line programs,
  not servers, daemons or request handlers. On 18 block-worthy defects the share of blocked
  judgements rose from 57% to 78%; on 40 labelled minor or theoretical findings, 3 more were blocked
  by majority. `docs/case-study-gate-stability.md` has the measurement. The trigger classes and
  the gate rule are unchanged.

### Changed — the GitHub Action

- `unit-files` defaults to `0` (no cap), as the command line does since 0.7.0. The action still
  passed 8, so a `mode: repo` run was split into more units than the same run on the command line.
  Set `unit-files: "8"` to keep the old split.

### Added

- The action accepts `provider: anthropic` and `provider: google`; it rejected both.
- The action has an `agreement` input (`any` or `majority`) for `--agreement`.

### Fixed

- `errwise damage` keys its cache on the content of the files, not on `HEAD` alone. After an edit
  that was not committed, or any edit in a plain directory, it replayed the old answers when the
  output directory or `--damage-cache` was reused. `errwise review` was not affected.
- The answer schema of the damage pass (`schemas/damage.schema.json`) says the same as
  `prompts/damage.md`: the exit status rule, servers and request handlers under `crash`, ordinary
  machine state under `normal_use`, and small allocations under `contrived`. The model reads both.
  The effect on the answers was not measured. Existing damage caches are asked again once.
- `errwise --help` describes the gate as it is since 0.9.0: damage decides, and rule files are
  optional. It still named the removed `--default-disposition`.

## 0.11.0 — 2026-12-18

### Changed — the gate

- **A multi-run review takes the union of its runs by default** (`--agreement any`): a finding one
  run reported may block. On tinyproxy the strict majority blocked no more real defects than a
  single run, while the union blocked 70–90% more, with stability unchanged and precision 8–12
  points lower (Haiku) or 6 points higher (Terra). `docs/documentation.md` has the measurement.
  `--agreement majority` restores the strict majority quorum. `run.json` records the rule
  (`any` or `strict_majority`) and its threshold.
- A `misconfiguration` trigger now blocks by default together with `silent_failure`, `data_loss`
  or `data_corruption`: a bad setting the program accepts without a word and that leaves a wrong
  result or wrong data cannot be noticed by the operator. A crash or a hang on a bad setting shows
  itself and still does not block. The trigger classes themselves are unchanged.
- The damage pass classifies the defect, not only the trigger the finding names: when a finding
  names an unlikely trigger (a failed small allocation) but a realistic one (a read error, a short
  read, a closed peer) reaches the same faulty handling, it classifies the realistic one.

### Removed

- `errwise exploration`, deprecated since 0.9.1. Run `errwise review repo|diff` without `--rules`
  and curate its `findings.json`; `curate` still reads an older `exploration.json`.

## 0.10.0 — 2026-12-17

### Changed — the gate

- The damage pass classifies the trigger of every finding as well: `normal_use`,
  `environment_fault`, `dependency_outage`, `misconfiguration` or `contrived`. The class is a
  mandatory field of the answer. **Only damage with a `normal_use` trigger blocks by default**:
  damage set off by a full disk, an I/O error, an outage beyond the client's retries, an invalid
  setting or a contrived path is reported as non-blocking (`review.md`: `not blocking: trigger
  class`). A rule that names a damage category still blocks whatever the trigger.
- A failed allocation of a fixed or small size is a `contrived` trigger, not an
  `environment_fault`: memory running out is an environment fault only for an allocation whose
  size the input sets. A project that lets `environment_fault` block for a full disk no longer
  blocks every unchecked `malloc` with it. `builtin:c` says the same in its allocation note.
- `findings.json` carries `trigger_class` and `trigger_blocks` on `damage`; `findings.jsonl`
  `damage_trigger_class` and `damage_trigger_blocks`; SARIF `triggerClass` and `triggerBlocks`;
  `run.json` a count per trigger class and `held_by_trigger`. Findings classified by an older
  version have no class and block as before.
- In `curate`, damage that did not block for its trigger counts as no damage.
- With several runs, the gate takes the rule most runs named for a merged finding, not any rule one
  run named: a run that filed the same lines under another rule — maybe for another defect there —
  no longer decides the gate of a finding it did not describe. The merged finding's message,
  suggestion and evidence come only from runs that named its rule, or none.
- `review.md` shows the trigger on its own line, `- Trigger: <class> — <trigger>`, below the damage.
  The damage summary names the categories that did not block for their trigger class.

### Fixed

- Findings the deduplication kept apart on the same lines shared their run counts and rule claims,
  so one could block for the other's rule with the other's agreement.
- `review.md` marks a finding whose rule names damage while the damage pass finds none, and counts
  them in the damage summary.

### Added

- `blocking_triggers` in a rule file: trigger classes that may block in the files the rule file
  governs, besides `normal_use` (for example `environment_fault` for storage code). Changing it
  needs no new model call.

- `--rules` repeats: several rule files apply together, each rule to the files its own file's
  `applies_to` matches. A rule id or a damage category may appear in only one file. `run.json` lists
  every file under `rules.files`. The action's `rules` input takes one file per line.
- `damage_notes` in a rule file: facts the damage pass gets with every finding in the files the rule
  file governs. They inform the pass and never lower a rule's damage category.
- Standard rule files errwise carries, named `builtin:<name>`. The first is `builtin:c` (damage notes
  for C: `assert` and NDEBUG, allocation failure, calls that do not fail, SIGPIPE). Its text is
  `rules/c.yaml`.
- A rule file may say `scope: any`, and may carry only damage notes, damage categories or blocking
  triggers, without rules.

### Changed

- The damage prompt says that a write to a peer that has closed loses nothing, and that a log line
  or pid file lost to a full disk is not damage.

### Deprecated

- `errwise exploration` stays deprecated and still works; its removal moves to 0.11.

## 0.9.1 — 2026-12-15

### Changed

- Curation reads the damage category of each finding: `curate` sends it to the model with the
  refutation verdict, and a merged report keeps the damage any of its reports saw.
- A curated rule loses its damage category when the damage pass classified every finding it stands
  on and found damage in none of them (correction `damage_unsupported`), unless you confirmed it.
- README, documentation and website: the first step is a review without `--rules`; curate its
  `findings.json`.

### Deprecated

- `errwise exploration`. Run `errwise review repo|diff` without `--rules` and curate its
  `findings.json`: it sees the same and adds the damage each finding does. The command is hidden,
  prints a warning, still works, and is removed in 0.10. `curate` still reads `exploration.json`.

## 0.9.0 — 2026-12-15

**Breaking.** Damage decides the gate. A rule no longer says "blocking" or "advisory", and the run
no longer has a default disposition.

A finding is now decided in this order; the first that applies wins:

1. a `--verify-with-tests` test could not reproduce it → likely false positive;
2. the counter-check refuted it → likely false positive;
3. the counter-check was `unsure`, the baseline already knows it (`--baseline-aware`), or it missed
   the run quorum → non-blocking;
4. the rule it names has a damage category → blocking;
5. the damage pass found real damage (`data_corruption`, `data_loss`, `crash`, `hang`,
   `silent_failure`) → blocking;
6. otherwise → non-blocking.

### Changed

- Every review classifies the damage of every finding the counter-check did not refute. The
  category decides whether the finding blocks; it was only recorded before.
- A rule may name a damage category: `damage: data_loss` (or `data_corruption`, `crash`, `hang`,
  `silent_failure`). Every finding of such a rule blocks, whatever the damage pass says. A rule can
  only raise a finding to blocking, never lower one. A rule without `damage:` leaves each finding to
  the damage pass.
- A run without a rule file is decided by the damage pass alone. Before, every finding blocked.
- A rule file may add its own damage categories under `damage_categories` (`id`, `description`).
  The damage pass offers them before the built-in ones, a finding classified as one blocks, and a
  rule may name them under `damage:`. `errwise damage --rules <file>` offers them too.
- The damage prompt is stricter: a trigger must be reachable at that point (not a call that only
  fails on invalid arguments or just succeeded), and losing a cache, lock, time stamp or other
  state the program recreates is `none`.
- The counter-check refutes a finding whose behaviour the project documents as intended, in its
  documentation or a comment at the site.
- `review.md` and SARIF honour `--baseline-aware`: a finding the baseline knows is non-blocking there
  too, as it already was in the exit code.
- `review.md` opens with a count per damage category, and shows the rule's damage category.
- SARIF carries the rule's damage category as `ruleDamage`.
- `--refute blocking` checks every finding that could still block (it runs before the damage pass),
  and `--refute-max` checks the findings whose rule makes them block first.
- `curate` proposes `damage:` instead of `default:`. A rule learned from a single report loses its
  damage category unless you keep it. The fixed answers `blocking` and `advisory` are now
  `keep_damage` and `no_damage`; session and guidance files with the old words still read.

### Removed

- `--default-disposition`, `ERRWISE_DEFAULT_DISPOSITION` and the action input `default-disposition`.
  Setting any of them fails with a message.
- `--damage-max`: nothing stays unclassified. Setting it fails with a message.
- The rule field `default: blocking|advisory`. A rule file that still has it is refused with a
  message that says what to write instead.
- `run.json` no longer records `default_disposition`.

### Deprecated

- `--damage-category` and the action input `damage-category` do nothing; the damage pass always
  runs. The action still passes the flag on for an older `errwise-version`.

### Upgrading

- In the rule file, delete every `default: advisory` line. Replace `default: blocking` with the
  damage the rule's findings do (`damage: data_loss`, …), or delete it to let the damage pass decide.
- Drop `--default-disposition` from scripts and `default-disposition` from workflows. If you ran
  with `advisory` to keep builds green, note that findings with real damage now block.
- Drop `--damage-max`. Each review now makes one damage call per believed finding; set
  `--damage-model` to a cheaper model if that matters.
