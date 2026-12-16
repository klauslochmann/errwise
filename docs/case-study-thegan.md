# Case study: errwise on thegan

The first full review of a real project of meaningful size, with **every finding checked by hand**
against the source and, where possible, reproduced by a failing test.

**Result:** 60 findings. 55 real (92 %), 1 debatable, 4 false positives. The refutation pass rejected
exactly the 4 false positives and nothing else. A damage pass run afterwards would block 8 findings
with today's gate, among them a cut-off reply returned as success and a crash on a broken pipe; two
real findings that lose data are held back because a full disk or an unreadable file sets them off.

## Subject and setup

[thegan](https://github.com/klauslochmann/thegan) is a Rust LLM agent with a CLI, a headless mode, a
Telegram service, an MCP client, a memory store and several tools. The review covered every
`src/**/*.rs` file at revision `f1e549f`: 30 files, about 22,800 lines.

```sh
errwise review repo \
  --repo ~/thegan \
  --include 'src/**/*.rs' \
  --provider openrouter \
  --model amazon/ergo-1.0 \
  --runs 1 \
  --refute-max 200 \
  --output ~/thegan-errwise-review
```

Everything else stayed at its default: `--scope error-handling`, `--units plan`, `--refute all`.
There was no rule file, so every finding blocks (`errwise` says so at startup) and the exit code was 1.

## The run

| | |
|---|---|
| Duration | 95 min (2026-12-10, 20:24–21:59 UTC) |
| Units | 20, of which 3 were parts of over-budget files (`telegram.rs`, `tools/mcp.rs`, `agent/provider/mod.rs`) |
| Review | 304 model calls, 12.1 M tokens, $6.64 |
| Refutation | 60 candidates, 331 calls, 3.3 M tokens, $1.97 |
| **Total** | **$8.61** as reported by errwise, about $0.14 per finding |
| Outcome | `status: ok`, 60 findings: 56 blocking, 4 likely false positive |

The provider was unstable during the second half of the run: 46 `429 Too Many Requests`
(`amazon/ergo-1.0 is temporarily rate-limited upstream`) and 50 streams that closed before
completion. The retry loop absorbed all of them; the worst case reached attempt 4 of 6. No unit was
lost. The model twice ended its turn without submitting and was nudged once each time.

## How the findings were checked

Each finding was read against the source, together with its callers and the refutation's reasoning,
and given a verdict:

- **real**: the defect exists as described (or worse);
- **real (theoretical)**: the code is as described, but the failing condition is practically
  unreachable (for example a mutex that can never be poisoned);
- **debatable**: the behaviour is documented as intended;
- **false positive**: the defect does not exist.

Where possible, a test was written that asserts the *correct* behaviour, so it fails while the defect
exists. 23 failing tests cover 22 findings; two further tests are a control (F48) and a passing check
that supports one refutation (F39). Several tests were checked with a control run that turns them
green, so that a broken test setup cannot pass for a bug. Some tests needed a fake model server on
localhost, a file-size limit (`RLIMIT_FSIZE`) to stand in for a full disk, or the real binary driven
end to end. The tests live on a local branch of thegan (`errwise-findings-tests`) and are not
published yet.

The first 11 findings were picked partly because they were easy to test; after that, every
remaining finding was checked in order. The numbers below cover all 60, so the selection does not
bias them.

## Results

| Verdict | Count |
|---|---|
| Real | 39 |
| Real, theoretical | 16 |
| Debatable (documented behaviour) | 1 |
| False positive | 4 |
| **Total** | **60** |

### The refutation pass

| | Real | Debatable | False positive |
|---|---|---|---|
| errwise: `stands` | 55 | 1 | 0 |
| errwise: `refuted` | 0 | 0 | 4 |

The refutation pass rejected exactly the four false positives and no real finding. Its reasons were
correct in substance each time; for example, for F39 it computed that `chunk_md` with a chunk size of
3300 produces parts of at most 3309 characters, below Telegram's 4000-character limit, which a
property test confirmed. For F1 and F2 it found the guard inside `Memory::distill` that the review had
missed.

For this run, then, `likely_false_positive` was a reliable label. One run on one project with one
model does not show that it always is.

### Damage and trigger (classified afterwards)

The run predates the damage pass, so the case study originally graded each finding by a severity of
our own. On 2026-12-16 the damage pass was run on the same `findings.json` against the same revision
(`errwise damage`, `anthropic/claude-haiku-5.5`, 150 calls, $0.13). It names what each finding does
and what sets it off, and today's gate decides from that: a finding blocks when it does real damage
and its trigger is `normal_use`. There was no rule file, so no other trigger class may block.

| Hand verdict | Blocks | Real damage, held by its trigger | No damage |
|---|---|---|---|
| Real | 7 | 11 | 21 |
| Real, theoretical | 1 | 9 | 6 |
| Debatable | 0 | 1 | 0 |

The four refuted findings are not classified. Of the 56 others, **8 block**: F11, F18 and F25 from
the table below, plus F0, F27, F34, F46 and F47. F34 is worth naming: a `--send` message is dropped
when the queue is full although the CLI was already told "OK". F46 is the one block on a finding we
judged theoretical.

**Held by the trigger (21).** The damage is real but needs a full disk, an unreadable file, a
dependency outage, a misconfiguration or a contrived input. This includes the two real findings that
lose data, F30 and F45. A rule file with `blocking_triggers: [environment_fault]` for the memory store and
the file tools would make them block, which is the intended use of that setting.

**No damage (27).** The pass judges that the failure is reported to the caller or that a feature
stops working, while no data is lost or silently wrong. That is the damage criterion, but it is also
where it is strictest: F48 (an MCP reply is lost and the call waits until its timeout) and F50 (an
MCP server that failed at startup never reconnects) are real defects that would not block.

This is one run with one model, after the fact; in a separate measurement the block decision of the
damage pass changed between two identical runs for about 1 finding in 18. The 56 classifications were
not checked by hand.

### The most important findings

The findings we judged most important when checking them by hand, with the classification of the
damage pass:

| # | Defect | Damage · trigger | Evidence |
|---|---|---|---|
| F30 | Curation reads an unreadable `core.md` (one Latin-1 byte) as an empty profile and, with `curate_auto`, overwrites it: the profile is lost and curation reports success | data_loss · environment_fault | failing test |
| F45 | `edit` rewrites the file in place; a failed write (full disk) leaves it truncated, so the original content is gone | data_loss · environment_fault | failing test (`RLIMIT_FSIZE`) |
| F48 | MCP over SSE: a reply that is already buffered behind a notification is not read, so the call hangs until timeout; at end of stream several buffered frames are glued together and the reply is lost | none · normal_use | 2 failing tests + control |
| F50 | An MCP server that fails at startup is never retried: its tools are never registered, so the documented lazy reconnect is unreachable | none · normal_use | by reading |
| F18 | `thegan … \| head -n 2` panics with "failed printing to stdout: Broken pipe", in both the REPL and `-p` mode | crash · normal_use · **blocks** | end-to-end test |
| F25 | In headless mode a second Ctrl-C does not exit, contrary to the code comment | hang · normal_use · **blocks** | end-to-end test |
| F53 | `--deny-tools 'bas?'` passes validation but denies nothing: `?` is accepted but never matched | silent_failure · misconfiguration | failing test |
| F11 | Anthropic (`max_tokens`) and Gemini (`MAX_TOKENS`) cut-offs with no output come back as an empty *successful* reply | silent_failure · normal_use · **blocks** | failing test |
| F32 | One non-UTF-8 byte makes the whole memory log read as empty | silent_failure · environment_fault | failing test |
| F43 | bash: if a detached process holds the pipe, all output already read is replaced by a warning | none · normal_use | failing test |
| F5, F9 | The "provider refused the output ceiling" recovery is broken for Anthropic (drops a required field) and for Gemini (does not drop the field) | F5: none · misconfiguration; F9: none · normal_use | failing tests |
| F17 | OpenAI/OpenRouter mid-stream `{"error": …}` deserializes as an empty chunk; the error branch written for it never runs | silent_failure · dependency_outage | failing test |

In two cases the defect was worse than reported: F32 (the whole log disappears, not single lines)
and F18 (headless mode is affected as well as the REPL).

### What the noise looks like

There were few false positives. The noise is elsewhere: 16 of the 55 real findings are correct but
practically unreachable. Typical patterns:

- a swallowed error on a path that cannot fail (`kill(-pgid)` on a group that contains our own child;
  a mutex that is only held for an assignment; reading back a file the program just wrote);
- a public function that can panic on an argument no caller passes (`chunk_md(_, 0)`);
- a diagnostic that loses detail (a log line says "3 attempts" after 1).

These are error-handling defects by the letter of the patterns, and a human reviewer would file most
of them as nits. In the original run, without a rule file, all of them blocked. The damage pass
classified afterwards (above) lets only one of the 16 theoretical findings block.

### What this does not measure

Recall. Nobody listed thegan's defects independently, so what errwise missed is unknown. One miss
turned up during the checks: `tools/write.rs` overwrites files in place exactly like `edit` (F45), so a
failed overwrite destroys the old content as well, but it was not reported.

## Observations about errwise itself

- **Progress output.** The log is silent during unit planning (about a minute); after that the
  per-tool-call lines are informative.
- **Unit count.** The planner logs `16 unit(s)` while 20 units start, because over-budget files are
  split later. Anyone estimating the remaining time from the first number gets it wrong.
- **Cost is uneven.** One unit (`tools/mcp.rs`) took 3.7 M tokens and $2.20, a third of the review
  cost. Early estimates from the first units were off by a factor of three.
- **Provider resilience.** 96 transient failures were retried without losing work.
- **Artefacts.** The unit directories carry `findings.raw.partial.json` while the run is still going,
  so findings can be read early. `review.md` was the most useful artefact for checking findings.

## Appendix: all findings

Numbers are indexes in `findings.json` of the run.

| # | Location | errwise refutation | Verdict | Damage · trigger | Test |
|---|---|---|---|---|---|
| F0 | `src/agent/compact.rs:183-184` | stands | real | silent_failure · normal_use · **blocks** | yes |
| F1 | `src/agent/mod.rs:444-445` | refuted | false positive | – | – |
| F2 | `src/agent/mod.rs:505-513` | refuted | false positive | – | – |
| F3 | `src/agent/mod.rs:968-977` | stands | real | crash · contrived | – |
| F4 | `src/agent/provider/anthropic.rs:161-161` | stands | real (theoretical) | none · contrived | – |
| F5 | `src/agent/provider/anthropic.rs:228-233` | stands | real | none · misconfiguration | yes |
| F6 | `src/agent/provider/google.rs:218-221` | stands | real | none · normal_use | yes |
| F7 | `src/agent/provider/google.rs:286-288` | stands | real | none · normal_use | yes |
| F8 | `src/agent/provider/mod.rs:104-104` | refuted | false positive | – | – |
| F9 | `src/agent/provider/mod.rs:241-246` | stands | real | none · normal_use | yes |
| F10 | `src/agent/provider/mod.rs:350-359` | stands | real | none · normal_use | yes |
| F11 | `src/agent/provider/mod.rs:750-750` | stands | real | silent_failure · normal_use · **blocks** | yes |
| F12 | `src/agent/provider/mod.rs:1052-1052` | stands | real | none · misconfiguration | yes |
| F13 | `src/agent/provider/mod.rs:1128-1150` | stands | real | none · normal_use | yes |
| F14 | `src/agent/provider/mod.rs:1159-1168` | stands | real | none · misconfiguration | – |
| F15 | `src/agent/provider/mod.rs:1219-1222` | stands | real | none · normal_use | yes |
| F16 | `src/agent/provider/mod.rs:1697-1700` | stands | real | none · contrived | – |
| F17 | `src/agent/provider/openai.rs:210-225` | stands | real | silent_failure · dependency_outage | yes |
| F18 | `src/cli.rs:263-264` | stands | real | crash · normal_use · **blocks** | yes |
| F19 | `src/commands.rs:30-30` | stands | real (theoretical) | silent_failure · contrived | – |
| F20 | `src/config.rs:633-637` | stands | real | silent_failure · environment_fault | – |
| F21 | `src/cost.rs:112-123` | stands | real (theoretical) | none · environment_fault | – |
| F22 | `src/cost.rs:141-148` | stands | real | data_corruption · environment_fault | yes |
| F23 | `src/cost.rs:183-186` | stands | debatable (documented) | silent_failure · environment_fault | – |
| F24 | `src/headless.rs:41-67` | stands | real (theoretical) | none · normal_use | – |
| F25 | `src/headless.rs:43-47` | stands | real | hang · normal_use · **blocks** | yes |
| F26 | `src/headless.rs:115-140` | stands | real | none · normal_use | – |
| F27 | `src/main.rs:195-200` | stands | real | silent_failure · normal_use · **blocks** | – |
| F28 | `src/memory/mod.rs:202-206` | stands | real | data_corruption · environment_fault | yes |
| F29 | `src/memory/mod.rs:341-344` | stands | real (theoretical) | data_corruption · environment_fault | – |
| F30 | `src/memory/mod.rs:363-363` | stands | real | data_loss · environment_fault | yes |
| F31 | `src/memory/store.rs:140-142` | stands | real (theoretical) | data_loss · environment_fault | – |
| F32 | `src/memory/store.rs:279-282` | stands | real | silent_failure · environment_fault | yes |
| F33 | `src/telegram.rs:159-165` | stands | real | none · normal_use | – |
| F34 | `src/telegram.rs:1030-1039` | stands | real | data_loss · normal_use · **blocks** | – |
| F35 | `src/telegram.rs:1918-1920` | stands | real (theoretical) | none · environment_fault | – |
| F36 | `src/telegram.rs:2034-2037` | stands | real | data_corruption · environment_fault | – |
| F37 | `src/telegram.rs:2051-2051` | stands | real | silent_failure · dependency_outage | – |
| F38 | `src/telegram.rs:2242-2245` | stands | real | none · normal_use | – |
| F39 | `src/telegram.rs:2308-2311` | refuted | false positive | – | supports refutation |
| F40 | `src/telegram.rs:2605-2605` | stands | real | none · normal_use | – |
| F41 | `src/tgmd.rs:219-219` | stands | real (theoretical) | crash · contrived | yes |
| F42 | `src/tools/bash.rs:87-97` | stands | real (theoretical) | hang · contrived | – |
| F43 | `src/tools/bash.rs:145-154` | stands | real | none · normal_use | yes |
| F44 | `src/tools/bash.rs:205-221` | stands | real (theoretical) | silent_failure · environment_fault | – |
| F45 | `src/tools/edit.rs:29-31` | stands | real | data_loss · environment_fault | yes |
| F46 | `src/tools/list.rs:59-59` | stands | real (theoretical) | silent_failure · normal_use · **blocks** | – |
| F47 | `src/tools/mcp.rs:980-986` | stands | real | silent_failure · normal_use · **blocks** | – |
| F48 | `src/tools/mcp.rs:1117-1145` | stands | real | none · normal_use | yes |
| F49 | `src/tools/mcp.rs:1491-1491` | stands | real | none · dependency_outage | – |
| F50 | `src/tools/mcp.rs:1776-1793` | stands | real | none · normal_use | – |
| F51 | `src/tools/mcp.rs:1898-1908` | stands | real | none · normal_use | – |
| F52 | `src/tools/mcp.rs:1948-1955` | stands | real | none · dependency_outage | – |
| F53 | `src/tools/mod.rs:83-108` | stands | real | silent_failure · misconfiguration | yes |
| F54 | `src/tools/spawn.rs:79-80` | stands | real (theoretical) | silent_failure · environment_fault | – |
| F55 | `src/tools/spawn.rs:334-335` | stands | real (theoretical) | hang · environment_fault | – |
| F56 | `src/tools/spawn.rs:1058-1064` | stands | real (theoretical) | none · environment_fault | – |
| F57 | `src/tools/web.rs:107-107` | stands | real (theoretical) | crash · environment_fault | – |
| F58 | `src/tools/web.rs:280-280` | stands | real | none · normal_use | – |
| F59 | `src/tools/write.rs:9-13` | stands | real (theoretical) | none · environment_fault | – |
