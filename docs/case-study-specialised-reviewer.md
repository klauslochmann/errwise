# Is a reviewer specialised on error handling more stable than a general one?

An engineering report on 5 projects in 4 languages, run with errwise 0.11.0 and Haiku on 2026-12-19.
It cost $11.11 in model calls.

errwise reviews only error handling, on the assumption that a narrow reviewer is more stable than a
general one. This report checks that assumption. It is an internal measurement, not a scientific
study:
- it covers five projects;
- hand labels from earlier work exist for one of them only;
- the other labels come from a single labeller, the AI assistant that ran the measurement.

## Summary

- **On error-handling defects, the specialised reviewer is more stable on four of five projects:**

  | | Specialised | General |
  |---|---|---|
  | tinyproxy | 0.42 | 0.18 |
  | borg | 0.57 | 0.27 |
  | video-on-demand-on-aws | 0.59 | 0.49 |
  | proxydetox | 0.59 | 0.45 |
  | axios | 0.32 | 0.70 |

  The figures are Jaccard over pairs of runs. On axios the general reviewer looks more stable only
  because it reports one or two error-handling findings per run, nearly always the same two.
- **The stronger result is how many defects it finds.** Count the distinct error-handling defects a
  reviewer reports in at least 3 of 5 runs, the part a user can rely on:

  | | Specialised | General |
  |---|---|---|
  | tinyproxy | 27 | 3 |
  | borg | 13 | 1 |
  | axios | 5 | 2 |
  | video-on-demand-on-aws | 18 | 9 |
  | proxydetox | 32 | 6 |

  On every project, the general reviewer's reliable error-handling findings are a subset of the
  specialised reviewer's.
- **More defects found on the project with prior labels:** on tinyproxy, five specialised runs found
  21 of the 31 labelled defects, five general runs 9.
- **Block-worthy defects:** among the five projects, only proxydetox has enough of them to compare.
  It has 7 among the defects either reviewer finds reliably.
  - The specialised reviewer finds 6 of them reliably, the general one 4.
  - 3 are found only by the specialised reviewer, all of them error handling.
  - 1 is found only by the general reviewer, and it is not error handling.
- **Most of what the specialised reviewer adds is real but small.** On borg, axios and
  video-on-demand-on-aws, none of the reliable defects of either reviewer would deserve a block.
- **The general reviewer finds real defects of other kinds, which the specialised one does not look
  for.** Examples:
  - an assertion that a client can trigger with a port in the Host header (tinyproxy);
  - a command-line option that makes the program panic at startup (proxydetox).
- **Blocking decisions are unstable under both reviewers.** Jaccard of the blocked findings ranges
  from 0.17 to 0.87 with no consistent winner. This matches the gate stability report: the gate adds
  its own noise.

In one sentence: *a general reviewer finds only a small part of the error-handling defects that the
specialised reviewer finds reliably, and what it does find, the specialised reviewer finds too; most
of the extra defects are real but minor, and on the one project with several severe defects, the
specialised reviewer found more of them.*

## Method

### Two reviewers, one pipeline

Both reviewers run in errwise 0.11.0 and share everything except the review prompt:
- the tools, limits and evidence rules;
- the counter-check, the damage pass and the gate;
- the model, `anthropic/claude-haiku-5.5` via OpenRouter, with no rule files.

- **Specialised:** errwise's `prompts/review-error-handling.md`.
- **General:** the same prompt with the error-handling focus replaced by defects of any kind (full
  text of the changes in the appendix). Error handling stays on its list as one item among many. The
  tool description, the working steps, the evidence rules and "Be conservative" are word for word
  the same.

So the comparison measures the effect of the focus, not of different tools.

The steps after the review still lean towards errwise's purpose:
- the gate blocks only real damage (data loss, data corruption, crash, hang, silent failure);
- the dedup prompt mentions the error-handling vocabulary.

A pure logic defect without such damage therefore does not block under either reviewer.

### Projects and runs

| Project | Language | Kind | Commit | Files |
|---|---|---|---|---|
| tinyproxy | C | service | 0e45a4f | `src/*.c` |
| borgbackup 1.4.5 | Python | tool | 1b7d3271d2 | archive, repository, cache, locking, helpers/fs, platform/base |
| axios | JavaScript | library | 26fd9fd43a | `lib/**/*.js` |
| video-on-demand-on-aws | JavaScript | serverless (Lambdas), sample solution | 0e3f77f1ee | `source/**/*.js` without the CDK and custom-resource code (43 files) |
| proxydetox | Rust | service | 15ad81125b | `*/src/**/*.rs` without tests (38 files) |

- borg and axios are mature, widely used projects.
- video-on-demand-on-aws and proxydetox were added as less mature code: a sample solution meant to
  be copied, and a small proxy with one main developer.
- Five runs per reviewer and project, each into a fresh output directory.
- Refuted findings are left out.

### Measures

- **Error-handling findings:** one Haiku call per finding sorts it into error handling or not, with
  the same instructions for both reviewers. These calls were not checked by hand.
- **Matching across runs:** two findings are the same defect when they are in the same file and their
  line ranges overlap after widening each by 3 lines.
- **Jaccard:** the share of defects two runs have in common, averaged over the 10 pairs of runs of a
  reviewer.
- **Reliable defects:** defects a reviewer reports in at least 3 of its 5 runs. Jaccard alone favours
  a reviewer that reports little: two runs that each report the same single finding agree perfectly.
- **Recall on tinyproxy:** findings are matched to the hand-checked tinyproxy defects used in earlier
  stability work (31 real defects).

## Results

### Findings per run

| Project | Specialised: findings / error handling | General: findings / error handling |
|---|---|---|
| tinyproxy | 32.2 / 31.6 | 10.4 / 6.2 |
| borg | 13.4 / 13.4 | 3.4 / 1.8 |
| axios | 6.0 / 5.8 | 4.4 / 1.6 |
| video-on-demand-on-aws | 26.0 / 23.6 | 16.0 / 11.0 |
| proxydetox | 33.2 / 32.8 | 14.6 / 6.6 |

### Stability

| Project | Reviewer | Jaccard all | Jaccard error handling | Jaccard blocked |
|---|---|---|---|---|
| tinyproxy | specialised | 0.42 | 0.42 | 0.17 |
| tinyproxy | general | 0.35 | 0.18 | 0.33 |
| borg | specialised | 0.57 | 0.57 | 0.42 |
| borg | general | 0.30 | 0.27 | 0.27 |
| axios | specialised | 0.30 | 0.32 | 0.20 |
| axios | general | 0.51 | 0.70 | 0.44 |
| video-on-demand-on-aws | specialised | 0.60 | 0.59 | 0.87 |
| video-on-demand-on-aws | general | 0.51 | 0.49 | 0.53 |
| proxydetox | specialised | 0.61 | 0.59 | 0.46 |
| proxydetox | general | 0.46 | 0.45 | 0.44 |

### Reliable error-handling defects

| Project | Distinct defects, specialised / general | Found in ≥ 3 of 5 runs, specialised / general | General's reliable defects also found by specialised |
|---|---|---|---|
| tinyproxy | 59 / 15 | 27 / 3 | 3 of 3 |
| borg | 22 / 6 | 13 / 1 | 1 of 1 |
| axios | 13 / 2 | 5 / 2 | 2 of 2 |
| video-on-demand-on-aws | 33 / 20 | 18 / 9 | 9 of 9 |
| proxydetox | 50 / 14 | 32 / 6 | 6 of 6 |

### Recall on tinyproxy

| Reviewer | Labelled defects found, per run | Union over 5 runs | Found in all 5 runs |
|---|---|---|---|
| specialised | 10.4 | 21 of 31 | 1 |
| general | 5.0 | 9 of 31 | 2 |

The labels come from earlier runs of the specialised reviewer. That can favour it here: a real
defect only the general reviewer finds would be missing from the label set.

### Labels of the reliable defects

**How the labelling worked**
- **What was labelled:**
  - borg and axios: the specialised reviewer's reliable error-handling defects (18);
  - video-on-demand-on-aws and proxydetox: every defect that either reviewer reports reliably,
    error handling or not (61).
- **Blind:** the labeller saw message, code and evidence, shuffled, without the gate, the damage
  answers or which reviewer reported the defect. Which reviewer found what was looked up only after
  all labels were set.
- **Criterion:** errwise's own.
  - block: real damage in normal use;
  - minor: a real defect with limited effect, or one that needs an I/O error or corruption;
  - theoretical: practically unreachable;
  - false: not a defect.
- **Code checked:** where the decision depended on it, the labeller looked up callers and versions in
  the code. For example, two defects in proxydetox sit in functions that only tests call; they were
  labelled theoretical.

| Project | Defects | block | minor | theoretical | false |
|---|---|---|---|---|---|
| borg (specialised only) | 13 | 0 | 11 | 1 | 1 |
| axios (specialised only) | 5 | 0 | 4 | 1 | 0 |
| video-on-demand-on-aws (both) | 23 | 0 | 23 | 0 | 0 |
| proxydetox (both) | 38 | 7 | 20 | 11 | 0 |

**Typical minor defects**
- a callback called twice when the success callback throws (axios);
- a temporary file left behind when `close` fails (borg);
- in nearly every Lambda of video-on-demand-on-aws, a failure to call the error handler replaces the
  original error;
- tests that assert only inside a `.catch` callback, so they pass when no error occurs
  (video-on-demand-on-aws).

The false one: borg ignores a failed `chown` on purpose, so that a user without root can extract,
as tar does.

**The 7 block-worthy defects in proxydetox:**

| Defect | Reliably found by specialised | Reliably found by general |
|---|---|---|
| A root certificate that the OS store holds but rustls rejects makes startup panic | yes | no |
| The same cause panics every DNS-over-HTTPS request | yes | yes |
| A server failure ends the process with exit status 0 | yes | no |
| An unreadable configuration file is skipped silently, and the proxy runs with other settings | yes | no |
| A failed reload of the PAC file on SIGHUP terminates the proxy | yes | yes |
| A client that resets between `accept` and `peer_addr` makes the accept loop panic | yes | yes |
| `--my-ip-address` always panics at startup, because the value is stored as a string and read as an IP address | no | yes |

The six found by the specialised reviewer are error handling. The one found only by the general
reviewer is a misuse of the argument parser, outside the specialised reviewer's scope.

### What the general reviewer finds instead

On tinyproxy, 21 of the general reviewer's 52 findings were not about error handling. They were not
labelled. Read by hand, several are real:
- **a client can crash the process:** a port taken from the client's Host header reaches an
  `assert(port > 0 && port < 32768)` (2 of 5 runs);
- **missing authorisation:** an IPv6 target skips the branch that adds `Proxy-Authorization` for an
  upstream proxy (3 of 5 runs);
- **a client value collides with a sentinel:** a `Content-Length` of -2 matches the internal value
  for chunked encoding (1 run);
- **a configuration value wraps:** a port value above 2^32 wraps to a valid one and passes the
  range check (4 of 5 runs);
- **smaller defects:** an unsynchronised read of statistics counters, an unreachable branch, and
  numbers with a leading zero read as octal.

On proxydetox, the general reviewer's reliable defects outside error handling were 1 block-worthy
(the startup panic above), 4 minor and 1 theoretical. On video-on-demand-on-aws they were 3, all
minor. The non-error-handling findings on borg and axios were not reviewed.

## Conclusions

1. **The assumption holds, with one exception.** The specialised reviewer is more stable per finding
   on four of five projects. The exception, axios, is the project with the fewest findings.
2. **The larger effect is coverage.** A general reviewer, in the same pipeline and at a similar cost,
   reliably reports only a part of the error-handling defects the specialised reviewer reports,
   between a thirteenth and a half depending on the project. It reports nothing in error handling that
   the specialised reviewer misses.
3. **Most extra defects are real but minor.** On borg, axios and video-on-demand-on-aws, none of the
   reliable defects of either reviewer would block. Severe error-handling defects are rare even in
   code that is not mature.
4. **Where severe defects exist, the specialised reviewer found more of them.** On proxydetox it
   reliably found 6 of 7 block-worthy defects against 4, and 3 that the general reviewer missed.
   This rests on one project.
5. **A general reviewer is not replaced by errwise.** It finds defects of other kinds, some of them
   severe.
6. **Blocking stability is limited by the gate, not by the reviewer.**

## Limitations

- **Coverage:** five projects, five runs per reviewer, one model.
- **Labels:**
  - Prior hand labels exist for tinyproxy only, and they come from runs of the specialised reviewer.
  - All other labels come from one AI labeller, against errwise's own criterion.
  - On borg and axios only the specialised reviewer's reliable defects were labelled.
  - On tinyproxy the general reviewer's non-error-handling findings were read but not labelled.
- **Consistency of labels:** the certificate panic was labelled minor in the gate stability report
  and block here. Here the labeller checked the library version, which panics on any error while
  loading the certificate store.
- **Classification:** whether a finding is about error handling was decided by Haiku and not checked
  by hand.
- **Matching:** defects are matched by file and line overlap. Two different defects close together
  count as one, and one defect reported at different lines counts as two.
- **The general prompt:** it is one wording. A better general prompt could find more.
- **Small projects:** axios gives few findings per run, so its Jaccard values are unstable.

## Cost

All model calls went through OpenRouter.

| Step | Cost |
|---|---|
| tinyproxy, 5 + 5 runs | $4.16 |
| borg, 5 + 5 runs | $1.72 |
| axios, 5 + 5 runs | $1.66 |
| video-on-demand-on-aws, 5 + 5 runs | $1.35 |
| proxydetox, 5 + 5 runs | $2.15 |
| Sorting findings into error handling or not | $0.07 |
| **Total** | **$11.11** |

Per run:

| Project | Specialised | General |
|---|---|---|
| tinyproxy | $0.48 | $0.34 |
| borg | $0.18 | $0.17 |
| axios | $0.14 | $0.19 |
| video-on-demand-on-aws | $0.14 | $0.13 |
| proxydetox | $0.26 | $0.17 |

## Reproduction

- **Specialised:** `errwise review repo --repo <checkout> --provider openrouter --model
  anthropic/claude-haiku-5.5 --scope error-handling --include <files> --runs 1 --output <fresh dir>`
  with errwise 0.11.0.
- **General:** the same command with a build of errwise 0.11.0 in which
  `prompts/review-error-handling.md` carries the changes in the appendix.
- **Analysis:**
  - leave out refuted findings;
  - match findings across runs by file and line ranges overlapping after widening by 3 lines;
  - compute the measures above.

## Appendix: changes in the general prompt

Compared with `prompts/review-error-handling.md` of 0.11.0:

- **First line:** "You are a code reviewer looking for defects of any kind." replaces "You are an
  error-handling reviewer."
- **`grep` tool:** it finds "the callers of a function and the other sites that use the same data".
- **Working step 1:** `grep` finds "the sites in the unit that need a closer look" instead of the
  error-handling sites.
- **Working step 3** reads:

  > Caller analysis is part of the review, not a detour. When whether a defect is real depends on how
  > the code is used (what callers pass in, what they do with a result or an error, which state they
  > share), use grep to find the callers or the other users of the same data, then read the deciding
  > site with read. The answer decides what you report: a value the callers always check is not an
  > unchecked value, and an input the callers never pass is not a defect.

- **Working step 4:** you may read "the callers and the types that decide whether a defect is real".
- **The vocabulary:** "Report any defect that the code shows", and:

  > What to look for: a wrong condition or comparison; an off-by-one or a wrong bound; a null,
  > undefined or out-of-range access; a wrong calculation, unit or conversion; an integer overflow or
  > truncation; a race or unsynchronised shared state; a resource that is leaked; a misuse of an API
  > or library contract; state left inconsistent; input that is not validated where it must be; a
  > security defect such as injection, path traversal or a missing permission check; wrong handling
  > of an error or a failure; behaviour that contradicts the code's own documentation or name.
