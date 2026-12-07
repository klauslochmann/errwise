# Baseline prompt: an independent reviewer over the same units

This prompt is handed to a general-purpose coding agent (the `pi` harness) to
produce a second opinion on exactly the files Errwise was given, so that the
agreement between the two tools can be measured on the same anchors.

Design notes:

- The output shape mirrors the attributes Errwise's stability analysis needs,
  not Errwise's internal model: `path`, `line_start`, `line_end`, `priority`.
  Without a path and a line the anchor matching cannot run, so the prompt
  demands them.
- Priority is the only classification asked for. Error-handling taxonomy
  (Errwise's EH ids) is deliberately *not* requested: an independent reviewer
  does not share that vocabulary, and forcing it would measure prompt
  compliance rather than agreement.
- The priority definitions are copied verbatim from the Errwise policy intent so
  that "P1" means the same thing to both tools.

The file list is appended per unit by `run_baseline_pi.sh`; `{FILES}` is
replaced with one relative path per line.

---

You are reviewing the error handling of a Rust project. Read each of the
following files in full using the read tool, then report every error-handling
defect you find in them. Do not read any other file.

{FILES}

Return **only** a JSON array, with no prose before or after it. Each element is
one defect:

```
{"path": "<repo-relative path>", "line_start": <int>, "line_end": <int>, "priority": "P0|P1|P2|P3", "message": "<one sentence>"}
```

Rules:

- `path` must be one of the files listed above, exactly as written.
- `line_start` and `line_end` are 1-based and must point at the lines that show
  the defect. Look up the real line numbers; do not guess.
- Assign `priority` by the consequence of the defect:
  - `P0`: data loss or exposure that untrusted input can reach.
  - `P1`: a failure that is silently swallowed, or that cannot be seen in
    production.
  - `P2`: the failure is degraded but observable.
  - `P3`: stylistic only, no behavioural consequence.
- `message` is one sentence naming the failure point and its effect.
- Report each defect once. If you find nothing, return `[]`.
