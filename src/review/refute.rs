//! Adversarial counter-check for blocking findings.
//!
//! A blocking finding is the most expensive mistake the tool can make: it stops
//! a merge although the code is correct in context, because the caller handles
//! the failure, a flag disables the path, or the language makes it impossible.
//! Only a handful of findings block per run, so a targeted second opinion is
//! cheap.
//!
//! The pass runs after scoring and baseline, on the findings that would block,
//! and only ever *removes* a block: a `refuted` finding keeps its priority but
//! is reported as not blocking, and an `unsure` one is reported without
//! blocking. The verdict is recorded as the model gave it: the turn must have
//! read something before it answers, but the quotes it offers are not checked
//! against the source — reproducing a line exactly is a transcription task
//! models fail often, and the schema tells the model so.
//!
//! A check that produced no verdict at all (transport, budget, an answer that
//! fails the schema) is recorded as `error`, not as a verdict: the finding keeps
//! blocking, and the run exits 2. A provider outage must not open the gate.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::model::{Evidence, Refutation, ScoredFinding, ScoredReport};
use crate::providers::{ReviewProvider, REFUTE_SCHEMA, REFUTE_SYSTEM_PROMPT};
use crate::scope::ReviewProfile;
use crate::validate::refutation_schema_errors;

/// Candidates checked per run unless the caller asks for a different count.
pub const DEFAULT_REFUTE_MAX: usize = 50;
/// Rounds one refutation may spend before it gives up.
///
/// Generous on purpose: a counter-check that runs out of rounds returns
/// `unsure`, which removes the block but also makes the run a technical failure
/// (exit 2). A low ceiling turns "I could not disprove it" into "I gave up", and
/// the exit code says so. The cap is a runaway guard, not a cost control;
/// `--refute-max` and the parallel fan-out are what bound the pass.
pub const DEFAULT_REFUTE_STEPS: usize = 100;
/// Counter-checks in flight at once. Each one is a bounded conversation of its
/// own and none depends on another, so a report of many findings would
/// otherwise spend the whole pass on round-trips it could overlap.
pub const DEFAULT_REFUTE_PARALLEL: usize = 5;
/// Whether the counter-check runs, and on what.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum RefuteMode {
    /// Check every finding, whatever its priority. The default for a command-line
    /// run: a verdict on the low-priority findings is as useful as one on the
    /// blockers, and an unrefuted finding is one nobody has tried to disprove.
    All,
    /// Check only the findings that could still block, leaving the rest
    /// unrefuted. The damage pass runs after the counter-check, so "could
    /// block" leaves damage out: a finding the baseline knows, or one below
    /// its quorum, is skipped; every other one is checked.
    Blocking,
    /// Do not check; the report is exactly the one scoring produced.
    #[default]
    Off,
}

#[derive(Debug, Clone)]
pub struct RefuteOptions {
    pub mode: RefuteMode,
    pub max: usize,
    pub steps: usize,
    pub parallel: usize,
    pub cache_path: Option<PathBuf>,
}

impl Default for RefuteOptions {
    fn default() -> Self {
        Self {
            mode: RefuteMode::Off,
            max: DEFAULT_REFUTE_MAX,
            steps: DEFAULT_REFUTE_STEPS,
            parallel: DEFAULT_REFUTE_PARALLEL,
            cache_path: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RefutationSummary {
    /// `all` or `blocking` when the pass ran, `off` otherwise.
    pub mode: String,
    pub model: String,
    pub candidates: usize,
    pub refuted: usize,
    pub stands: usize,
    pub unsure: usize,
    /// Counter-checks that ended without a validated verdict: a provider error,
    /// no submission, or an answer the schema rejected. The verdict is `unsure`,
    /// but it is a technical failure rather than a considered one, and the run
    /// reports exit 2 for it.
    pub errors: usize,
    pub cache_hits: usize,
    pub calls: usize,
    /// Findings the mode selected that `--refute-max` left unchecked. They
    /// keep the decision they had without a counter-check: one that would
    /// block, blocks.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub skipped: usize,
    pub usage: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

fn is_zero(value: &usize) -> bool {
    *value == 0
}

impl RefutationSummary {
    fn off(model: &str) -> Self {
        Self {
            mode: "off".into(),
            model: model.into(),
            candidates: 0,
            refuted: 0,
            stands: 0,
            unsure: 0,
            errors: 0,
            cache_hits: 0,
            calls: 0,
            skipped: 0,
            usage: Vec::new(),
            reason: None,
        }
    }

    /// True when the pass did not run. Used to omit the summary from `run.json`
    /// so `--refute off` is byte-identical to a run from before the pass.
    pub fn is_off(&self) -> bool {
        self.mode == "off"
    }
}

impl Default for RefutationSummary {
    fn default() -> Self {
        Self::off("")
    }
}

/// Run the counter-check over the findings [`RefuteMode`] selects — every one of
/// them, or only the ones that would block — and record the verdict on each.
/// Returns the summary; a failure to run the pass at all is not fatal, it just
/// leaves the findings unrefuted.
#[allow(clippy::too_many_arguments)]
pub async fn refute_findings(
    report: &mut ScoredReport,
    options: &RefuteOptions,
    _profile: &ReviewProfile,
    repo_root: &Path,
    files: &[String],
    revision: &str,
    baseline_aware: bool,
    provider: &dyn ReviewProvider,
    output: &Path,
) -> Result<RefutationSummary> {
    let model = provider.model().to_string();
    if options.mode == RefuteMode::Off {
        return Ok(RefutationSummary::off(&model));
    }

    let prompt_sha = crate::hash::sha256_hex(REFUTE_SYSTEM_PROMPT.as_bytes());
    let schema_sha = crate::hash::sha256_hex(REFUTE_SCHEMA.as_bytes());

    // `All` checks every finding; `Blocking` only the ones that could still
    // block. The mode is the only difference — the pass itself and the record
    // it writes are the same.
    //
    // `--refute-max` caps the calls. The findings that could block go first,
    // and among them the ones whose rule already makes them block: a
    // counter-check only ever removes a block, so a check spent on a finding
    // that cannot block cannot change the exit code.
    let (mut candidates, rest): (Vec<usize>, Vec<usize>) = report
        .findings
        .iter()
        .enumerate()
        .filter(|(_, finding)| match options.mode {
            RefuteMode::Blocking => finding.may_block(baseline_aware),
            _ => true,
        })
        .map(|(index, _)| index)
        .partition(|index| report.findings[*index].may_block(baseline_aware));
    // A stable sort: the rule-raised findings first, the rest in report order.
    candidates.sort_by_key(|index| !report.findings[*index].blocks(baseline_aware));
    candidates.extend(rest);
    let skipped = candidates.len().saturating_sub(options.max);
    candidates.truncate(options.max);
    // The fold below and the report follow the findings' own order.
    candidates.sort_unstable();
    if skipped > 0 {
        eprintln!(
            "errwise: warning: --refute-max {} left {skipped} finding(s) without a counter-check; \
             they keep their decision, and one that would block, blocks",
            options.max
        );
    }

    let cache_path = options
        .cache_path
        .clone()
        .unwrap_or_else(|| output.join("refute-cache.jsonl"));
    let mut cache = load_cache(&cache_path)?;
    let mode = match options.mode {
        RefuteMode::All => "all",
        _ => "blocking",
    };
    let mut summary = RefutationSummary {
        mode: mode.into(),
        model: model.clone(),
        candidates: candidates.len(),
        refuted: 0,
        stands: 0,
        unsure: 0,
        errors: 0,
        cache_hits: 0,
        calls: 0,
        skipped,
        usage: Vec::new(),
        reason: None,
    };
    // The progress log is append-only and flushed after every line, so a run
    // that is waiting on a model call is visible while it waits instead of only
    // when it ends.
    let mut log = LiveLog::create(&output.join("refutation.jsonl"))?;
    let started = Instant::now();
    log.append(&json!({
        "record": "start",
        "mode": mode,
        "model": model.clone(),
        "candidates": summary.candidates,
        "revision": revision,
        "prompt_sha256": prompt_sha.clone(),
        "schema_sha256": schema_sha.clone(),
    }))?;

    let total = summary.candidates;

    // A candidate's verdict comes either from the cache (no model call, decided
    // here and in order) or from a conversation of its own. The conversations
    // are independent of each other, so up to `parallel` of them are in flight
    // at once, the same way the units are; the fold below then runs in candidate
    // order, so the report and the log do not depend on which one answered
    // first.
    struct Candidate {
        position: usize,
        index: usize,
        finding: ScoredFinding,
        key: String,
        cached: Option<RefuteOutcome>,
    }

    let mut items: Vec<Candidate> = Vec::new();
    for (position, index) in candidates.into_iter().enumerate() {
        let finding = report.findings[index].clone();
        let finding_key = finding_key(&finding);
        let key = cache_key(&finding_key, revision, &prompt_sha, &schema_sha, &model);
        let cached = cache.get(&key).map(|hit| RefuteOutcome {
            verdict: hit.verdict.clone(),
            reason: hit.reason.clone(),
            evidence: hit.evidence.clone(),
            calls: 0,
            usage: Vec::new(),
            cacheable: true,
            from_cache: true,
            failed: false,
        });
        log.append(&json!({
            "record": "candidate",
            "phase": "start",
            "index": position + 1,
            "total": total,
            "fingerprint": finding.fingerprint.clone(),
            "path": finding.path.clone(),
            "line_start": finding.line_start,
            "line_end": finding.line_end,
            "elapsed_ms": started.elapsed().as_millis(),
        }))?;
        items.push(Candidate {
            position,
            index,
            finding,
            key,
            cached,
        });
    }

    let parallel = options.parallel.max(1);
    let mut outcomes: Vec<(usize, RefuteOutcome, u128)> =
        futures_util::stream::iter(items.iter().enumerate())
            .map(|(slot, item)| async move {
                let candidate_started = Instant::now();
                let outcome = match &item.cached {
                    Some(hit) => hit.clone(),
                    None => {
                        // The counter-check sees exactly the review's readable
                        // files — tracked files, or a plain tree without its
                        // build and vendor directories — whether or not the run
                        // is strict. The root alone would let it grep `target/`,
                        // `node_modules` or `.git` and argue from build output
                        // or a stale copy instead of the code under review.
                        refute_one(
                            &item.finding,
                            repo_root,
                            provider,
                            Some(files),
                            options.steps,
                        )
                        .await
                    }
                };
                (slot, outcome, candidate_started.elapsed().as_millis())
            })
            .buffer_unordered(parallel)
            .collect()
            .await;
    outcomes.sort_by_key(|(slot, _, _)| *slot);

    for (slot, outcome, duration_ms) in outcomes {
        let item = &items[slot];
        let position = item.position;
        let index = item.index;
        let finding = item.finding.clone();
        let key = item.key.clone();

        summary.calls += outcome.calls;
        summary.usage.extend(outcome.usage.iter().cloned());
        if outcome.from_cache {
            summary.cache_hits += 1;
        }
        match outcome.verdict.as_str() {
            "refuted" => summary.refuted += 1,
            "stands" => summary.stands += 1,
            "unsure" => summary.unsure += 1,
            // `error`: counted below, as a technical failure, not a verdict.
            _ => {}
        }
        if outcome.failed {
            summary.errors += 1;
        }

        if outcome.cacheable {
            cache.insert(
                key.clone(),
                CacheEntry {
                    key: key.clone(),
                    verdict: outcome.verdict.clone(),
                    reason: outcome.reason.clone(),
                    evidence: outcome.evidence.clone(),
                    model: model.clone(),
                    prompt_sha256: prompt_sha.clone(),
                    schema_sha256: schema_sha.clone(),
                    source_revision: revision.to_string(),
                },
            );
        }

        report.findings[index].refutation = Some(Refutation {
            verdict: outcome.verdict.clone(),
            reason: outcome.reason.clone(),
            evidence: outcome.evidence.clone(),
            model: model.clone(),
            prompt_sha256: prompt_sha.clone(),
            schema_sha256: schema_sha.clone(),
            usage: outcome.usage.last().cloned(),
        });

        log.append(&json!({
            "record": "candidate",
            "phase": "outcome",
            "index": position + 1,
            "fingerprint": finding.fingerprint,
            "path": finding.path,
            "line_start": finding.line_start,
            "line_end": finding.line_end,
            "pattern_id": finding.pattern_id,
            "verdict": outcome.verdict,
            "reason": outcome.reason,
            "evidence": outcome.evidence,
            "cache": outcome.from_cache,
            "calls": outcome.calls,
            "duration_ms": duration_ms,
            "elapsed_ms": started.elapsed().as_millis(),
            "usage": outcome.usage,
            "model": model,
            "source_revision": revision,
            "prompt_sha256": prompt_sha,
            "schema_sha256": schema_sha,
        }))?;
    }

    save_cache(&cache_path, &cache)?;
    log.append(&json!({
        "record": "summary",
        "candidates": summary.candidates,
        "refuted": summary.refuted,
        "stands": summary.stands,
        "unsure": summary.unsure,
        "errors": summary.errors,
        "cache_hits": summary.cache_hits,
        "calls": summary.calls,
        "duration_ms": started.elapsed().as_millis(),
    }))?;
    Ok(summary)
}

#[derive(Clone)]
struct RefuteOutcome {
    verdict: String,
    reason: String,
    evidence: Vec<Evidence>,
    calls: usize,
    usage: Vec<Value>,
    /// A real answer that may be stored. Failures are not.
    cacheable: bool,
    /// The verdict came from the cache; no model call was made for it.
    from_cache: bool,
    /// The turn ended without a validated verdict, so the `unsure` above is a
    /// technical failure, not a considered one.
    failed: bool,
}
impl RefuteOutcome {
    /// A check that ended without a verdict. Recorded as `error`, which is not
    /// a verdict: the finding is neither refuted nor unsure, so it keeps
    /// whatever gate it had.
    fn failure(reason: String, calls: usize, usage: Vec<Value>) -> Self {
        Self {
            verdict: "error".into(),
            reason,
            evidence: Vec::new(),
            calls,
            usage,
            cacheable: false,
            from_cache: false,
            failed: true,
        }
    }
}

/// One bounded conversation per finding, on Thegan's loop. Every exit that is
/// not a validated verdict returns `unsure`: the block is removed, and the run
/// reports the pass as a technical failure (exit 2).
///
/// The tools are Thegan's `read` and `grep` — both read-only — plus
/// `submit_refutation`; `bash`, `write` and `edit` are switched off by the
/// filter. The stall guard, the read budget and the "answer in prose" nudge of
/// the old loop are gone with it; what stays is the one check that is about the
/// answer rather than the loop: a verdict with nothing read behind it is an
/// opinion, not a check.
async fn refute_one(
    finding: &ScoredFinding,
    repo_root: &Path,
    provider: &dyn ReviewProvider,
    files: Option<&[String]>,
    steps: usize,
) -> RefuteOutcome {
    let contract = match crate::providers::refutation_contract() {
        Ok(contract) => contract,
        Err(error) => {
            return RefuteOutcome::failure(
                format!("refutation contract is unavailable: {error:#}"),
                0,
                Vec::new(),
            )
        }
    };
    let spec = json!({
        "type": "function",
        "function": {
            "name": contract.tool_name,
            "description": contract.description,
            "parameters": contract.parameters,
        }
    });

    let submit: super::agent::Submit = {
        let tool_name = contract.tool_name;
        Arc::new(move |arguments: &Value| match parse_refutation(arguments) {
            Ok(_) => Ok(
                "accepted: the verdict is recorded. Reply with one short line and stop."
                    .to_string(),
            ),
            Err(message) => Err(format!(
                "rejected: {message}. Fix it and call {tool_name} again."
            )),
        })
    };

    let turn = match super::agent::run_turn(super::agent::TurnRequest {
        provider,
        system_prompt: contract.system_prompt,
        user_prompt: &refutation_prompt(finding),
        root: Some(repo_root),
        files,
        tool_name: contract.tool_name,
        spec,
        submit,
        max_steps: steps,
        require_inspection: true,
        trace: None,
        extra_tools: Vec::new(),
    })
    .await
    {
        Ok(turn) => turn,
        Err(error) => {
            return RefuteOutcome::failure(
                format!("refutation call failed: {error}"),
                0,
                Vec::new(),
            )
        }
    };

    let calls = turn
        .usage
        .first()
        .and_then(|usage| usage["calls"].as_u64())
        .unwrap_or(0) as usize;
    match turn.accepted {
        Some(arguments) => match parse_refutation(&arguments) {
            Ok(outcome) => RefuteOutcome {
                calls,
                usage: turn.usage,
                ..outcome
            },
            Err(message) => RefuteOutcome::failure(message, calls, turn.usage),
        },
        None => RefuteOutcome::failure(
            turn.error
                .unwrap_or_else(|| format!("the model never called {}", contract.tool_name)),
            calls,
            turn.usage,
        ),
    }
}

/// Read a submitted verdict. `Err` means the answer is malformed and the model
/// gets another round; `Ok` is always a verdict.
///
/// The quoted lines are **not** held to the source. Asking a model to reproduce
/// a line exactly is a transcription task it reliably fails, and a transcription
/// slip must not turn a considered `refuted` into `unsure`. What still holds is
/// that the turn read something before it answered (`require_inspection`), so a
/// verdict is never an opinion formed without looking at the code.
fn parse_refutation(arguments: &Value) -> std::result::Result<RefuteOutcome, String> {
    let errors = refutation_schema_errors(arguments)
        .map_err(|error| format!("refutation schema is unavailable: {error:#}"))?;
    if !errors.is_empty() {
        return Err(format!(
            "verdict does not match the schema: {}",
            errors.join("; ")
        ));
    }
    let verdict = arguments
        .get("verdict")
        .and_then(Value::as_str)
        .unwrap_or("unsure")
        .to_string();
    let reason = arguments
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let evidence: Vec<Evidence> =
        serde_json::from_value(arguments.get("evidence").cloned().unwrap_or(json!([])))
            .map_err(|error| format!("evidence is malformed: {error}"))?;

    // Only a `refuted` keeps its quotes; a `stands`/`unsure` answer may mention
    // them, but they do not change the outcome, so they are dropped.
    let evidence = if verdict == "refuted" {
        evidence
    } else {
        Vec::new()
    };

    Ok(RefuteOutcome {
        verdict,
        reason,
        evidence,
        calls: 0,
        usage: Vec::new(),
        cacheable: true,
        from_cache: false,
        failed: false,
    })
}

fn refutation_prompt(finding: &ScoredFinding) -> String {
    let mut prompt = String::from("Refute this finding if the code allows it.\n\n");
    prompt.push_str(&format!(
        "  path: {}:{}-{}\n",
        finding.path, finding.line_start, finding.line_end
    ));
    if let Some(pattern) = finding.pattern_id {
        prompt.push_str(&format!("  pattern: {} ({})\n", pattern, pattern.title()));
    }
    prompt.push_str(&format!("  message: {}\n", finding.message));
    if !finding.evidence.is_empty() {
        prompt.push_str("  evidence:\n");
        for item in &finding.evidence {
            prompt.push_str(&format!("    {}:{} {}\n", item.path, item.line, item.quote));
        }
    }
    prompt.push_str(
        "\nRead the surrounding code and the callers before you decide. A refutation needs a quoted source line that shows the defect cannot happen or is already handled. If you cannot point at one, answer \"stands\".\n",
    );
    prompt
}

/// Content hash of the finding the counter-check was asked about.
fn finding_key(finding: &ScoredFinding) -> String {
    let canonical = json!({
        "pattern_id": finding.pattern_id,
        "path": finding.path,
        "line_start": finding.line_start,
        "line_end": finding.line_end,
        "message": finding.message,
        "evidence": finding.evidence,
    });
    crate::hash::sha256_hex(canonical.to_string().as_bytes())
}

/// The cache key. A verdict is reused only when the finding, the source
/// revision, the question and the answerer are all identical.
fn cache_key(
    finding_key: &str,
    revision: &str,
    prompt_sha256: &str,
    schema_sha256: &str,
    model: &str,
) -> String {
    crate::hash::sha256_hex(
        format!(
            "errwise-refute-v1\u{0}{finding_key}\u{0}{revision}\u{0}{prompt_sha256}\u{0}{schema_sha256}\u{0}{model}"
        )
        .as_bytes(),
    )
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CacheEntry {
    key: String,
    verdict: String,
    reason: String,
    evidence: Vec<Evidence>,
    model: String,
    prompt_sha256: String,
    schema_sha256: String,
    source_revision: String,
}

/// A missing cache is an empty one; a cache that exists but cannot be read is
/// an error, not a reason to pay for every verdict again.
fn load_cache(path: &Path) -> Result<BTreeMap<String, CacheEntry>> {
    let mut cache = BTreeMap::new();
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(cache),
        Err(error) => {
            return Err(error).with_context(|| format!("read {}", path.display()));
        }
    };
    for line in text.lines() {
        let Ok(entry) = serde_json::from_str::<CacheEntry>(line) else {
            continue;
        };
        cache.insert(entry.key.clone(), entry);
    }
    Ok(cache)
}

fn save_cache(path: &Path, cache: &BTreeMap<String, CacheEntry>) -> Result<()> {
    let mut out = String::new();
    for entry in cache.values() {
        out.push_str(&serde_json::to_string(entry)?);
        out.push('\n');
    }
    crate::atomic::write(path, out)
}

/// Append-only progress log for the counter-check. One JSON object per line,
/// flushed after every write, so a run that is waiting on a model call can be
/// seen while it waits.
pub(super) struct LiveLog {
    file: std::fs::File,
    path: PathBuf,
}

impl LiveLog {
    pub(super) fn create(path: &Path) -> Result<Self> {
        let file =
            std::fs::File::create(path).with_context(|| format!("create {}", path.display()))?;
        Ok(Self {
            file,
            path: path.to_path_buf(),
        })
    }

    pub(super) fn append(&mut self, value: &Value) -> Result<()> {
        use std::io::Write;
        let line = serde_json::to_string(value)?;
        writeln!(self.file, "{line}").with_context(|| format!("write {}", self.path.display()))?;
        self.file
            .flush()
            .with_context(|| format!("flush {}", self.path.display()))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::model::{Category, ReviewInput};
    use crate::providers::{Completion, ProviderError};

    pub(crate) fn refute_completion(name: &str, arguments: Value) -> Completion {
        Completion {
            payload: Value::Null,
            usage: Some(json!({"total_tokens": 3})),
            model: "test-model".into(),
            metadata: Default::default(),
            raw_response: json!({"choices": [{"message": {"tool_calls": [
                {"id": "call_test", "type": "function",
                 "function": {"name": name, "arguments": arguments.to_string()}}
            ]}}]}),
        }
    }

    /// A model with a script, behind `Arc<Mutex<_>>` so it can be cloned into
    /// the transport Thegan's loop drives.
    #[derive(Clone)]
    pub(crate) struct MockProvider {
        rounds:
            std::sync::Arc<Mutex<std::collections::VecDeque<Result<Completion, ProviderError>>>>,
        calls: std::sync::Arc<Mutex<usize>>,
        /// Every conversation the loop sent, serialized, so a test can see
        /// what the tools returned to the model.
        pub(crate) seen: std::sync::Arc<Mutex<Vec<String>>>,
    }

    impl MockProvider {
        pub(crate) fn new(rounds: Vec<Result<Completion, ProviderError>>) -> Self {
            Self {
                rounds: std::sync::Arc::new(Mutex::new(rounds.into())),
                calls: std::sync::Arc::new(Mutex::new(0)),
                seen: std::sync::Arc::new(Mutex::new(Vec::new())),
            }
        }

        /// One scripted round, in Thegan's shapes.
        fn round(
            &self,
            messages: &[thegan::agent::Message],
        ) -> std::result::Result<(thegan::agent::Message, thegan::agent::Usage), String> {
            self.seen
                .lock()
                .unwrap()
                .push(serde_json::to_string(messages).unwrap_or_default());
            let completion = self.next_round().map_err(|error| error.to_string())?;
            let mut message = completion
                .raw_response
                .pointer("/choices/0/message")
                .cloned()
                .unwrap_or_else(|| json!({ "content": "" }));
            if message.get("role").is_none() {
                message["role"] = json!("assistant");
            }
            let message: thegan::agent::Message =
                serde_json::from_value(message).map_err(|error| error.to_string())?;
            let usage = completion.usage.clone().unwrap_or_else(|| json!({}));
            Ok((
                message,
                thegan::agent::Usage {
                    prompt_tokens: usage
                        .get("prompt_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                    completion_tokens: usage
                        .get("completion_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                    total_tokens: usage
                        .get("total_tokens")
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                    cost: usage.get("cost").and_then(Value::as_f64),
                    reasoning_tokens: usage
                        .pointer("/completion_tokens_details/reasoning_tokens")
                        .and_then(Value::as_u64),
                },
            ))
        }
    }

    impl thegan::agent::Transport for MockProvider {
        fn label(&self) -> &'static str {
            "scripted"
        }

        fn model(&self) -> &str {
            "deepseek/deepseek-v4.1-flash"
        }

        fn complete<'a>(
            &'a self,
            messages: &'a [thegan::agent::Message],
            _tools: &'a [Value],
        ) -> thegan::agent::TurnFuture<'a> {
            Box::pin(async move { self.round(messages) })
        }

        fn stream<'a>(
            &'a self,
            messages: &'a [thegan::agent::Message],
            _tools: &'a [Value],
            on_text: &'a mut (dyn FnMut(&str) + Send),
        ) -> thegan::agent::TurnFuture<'a> {
            Box::pin(async move {
                let (message, usage) = self.round(messages)?;
                let text = message.text_content();
                if !text.is_empty() {
                    on_text(&text);
                }
                Ok((message, usage))
            })
        }
    }

    #[async_trait::async_trait]
    impl ReviewProvider for MockProvider {
        fn thegan_provider(&self) -> Option<thegan::agent::Provider> {
            Some(
                thegan::agent::Provider::with_transport(std::sync::Arc::new(self.clone()))
                    .with_retries(0, 0),
            )
        }

        fn name(&self) -> &'static str {
            "mock"
        }

        fn model(&self) -> &str {
            "test-model"
        }
    }

    impl MockProvider {
        /// The next scripted round, counting the call.
        fn next_round(&self) -> Result<Completion, ProviderError> {
            *self.calls.lock().unwrap() += 1;
            self.rounds
                .lock()
                .unwrap()
                .pop_front()
                .expect("scripted refutation provider ran out of rounds")
        }
    }

    fn repo_with_payment() -> tempfile::TempDir {
        let repo = tempfile::tempdir().unwrap();
        std::fs::write(
            repo.path().join("payment.py"),
            include_str!("../../tests/fixtures/source/payment.py"),
        )
        .unwrap();
        repo
    }

    fn blocking_report() -> ScoredReport {
        let input: ReviewInput = serde_json::from_value(json!({"findings": [{
            "rule_id": "er-r01",
            "path": "payment.py",
            "line_start": 17,
            "line_end": 19,
            "evidence": [{"path": "payment.py", "line": 19, "quote": "pass"}],
            "message": "commit failure is swallowed",
            "suggestion": null,
            "confidence": 0.9
        }]}))
        .unwrap();
        let mut report = ScoredReport::unscored(&input.findings);
        report.findings[0].gate = Some(crate::model::Gate {
            rule_id: Some("er-r01".into()),
            damage: Some("data_loss".into()),
        });
        assert!(report.blocks(false));
        report
    }

    fn read_round() -> Completion {
        refute_completion(
            "read",
            json!({"path": "payment.py", "offset": 1, "limit": 100000}),
        )
    }

    /// Two findings on the same file, both candidates for the counter-check.
    fn two_findings_report() -> ScoredReport {
        let input: ReviewInput = serde_json::from_value(json!({"findings": [
            {
                "rule_id": "er-r01",
                "path": "payment.py",
                "line_start": 17,
                "line_end": 19,
                "evidence": [{"path": "payment.py", "line": 19, "quote": "pass"}],
                "message": "commit failure is swallowed",
                "suggestion": null,
                "confidence": 0.9
            },
            {
                "rule_id": "er-r02",
                "path": "payment.py",
                "line_start": 18,
                "line_end": 19,
                "evidence": [{"path": "payment.py", "line": 19, "quote": "pass"}],
                "message": "the same failure is swallowed again",
                "suggestion": null,
                "confidence": 0.8
            }
        ]}))
        .unwrap();
        ScoredReport::unscored(&input.findings)
    }

    /// Two candidates with two counter-checks in flight, and every verdict
    /// recorded: the fold runs in candidate order, whatever order the two
    /// conversations happened to finish in.
    #[tokio::test]
    async fn two_candidates_are_checked_at_once() {
        let provider = MockProvider::new(vec![
            Ok(read_round()),
            Ok(verdict_round(
                "stands",
                json!([{"path": "payment.py", "line": 19, "quote": "pass"}]),
            )),
            Ok(read_round()),
            Ok(verdict_round(
                "stands",
                json!([{"path": "payment.py", "line": 19, "quote": "pass"}]),
            )),
        ]);
        let mut report = two_findings_report();
        let repo = repo_with_payment();
        let profile = crate::scope::ReviewScope::default().profile();
        let output = tempfile::tempdir().unwrap();
        let summary = refute_findings(
            &mut report,
            &RefuteOptions {
                mode: RefuteMode::All,
                parallel: 2,
                ..RefuteOptions::default()
            },
            &profile,
            repo.path(),
            &["payment.py".to_string()],
            "rev",
            false,
            &provider,
            output.path(),
        )
        .await
        .unwrap();
        assert_eq!(summary.candidates, 2);
        // Both were checked, and both verdicts landed on a finding.
        assert!(report.findings.iter().all(|f| f.refutation.is_some()));
        assert_eq!(summary.stands + summary.refuted + summary.unsure, 2);
    }

    /// The cap goes to the finding that would block, not to the first one in
    /// the report, and what it leaves out is counted.
    #[tokio::test]
    async fn the_refute_cap_checks_blocking_findings_first() {
        let provider = MockProvider::new(vec![
            Ok(read_round()),
            Ok(verdict_round(
                "stands",
                json!([{"path": "payment.py", "line": 19, "quote": "pass"}]),
            )),
        ]);
        let mut report = two_findings_report();
        // The first finding cannot block (below its quorum), the second can.
        report.findings[0].agreement = Some(crate::model::Agreement {
            runs_seen: 1,
            runs_total: 3,
            required: 2,
            quorum: false,
            advisory: true,
        });
        assert!(!report.findings[0].may_block(false));
        assert!(report.findings[1].may_block(false));
        let repo = repo_with_payment();
        let profile = crate::scope::ReviewScope::default().profile();
        let output = tempfile::tempdir().unwrap();
        let summary = refute_findings(
            &mut report,
            &RefuteOptions {
                mode: RefuteMode::All,
                parallel: 1,
                max: 1,
                ..RefuteOptions::default()
            },
            &profile,
            repo.path(),
            &["payment.py".to_string()],
            "rev",
            false,
            &provider,
            output.path(),
        )
        .await
        .unwrap();
        assert_eq!(summary.candidates, 1);
        assert_eq!(summary.skipped, 1);
        assert!(report.findings[0].refutation.is_none());
        assert!(report.findings[1].refutation.is_some());
    }

    fn verdict_round(verdict: &str, evidence: Value) -> Completion {
        refute_completion(
            "submit_refutation",
            json!({"verdict": verdict, "reason": "the caller handles it", "evidence": evidence}),
        )
    }

    async fn run(
        provider: &MockProvider,
        report: &mut ScoredReport,
        output: &Path,
        revision: &str,
        mode: RefuteMode,
    ) -> RefutationSummary {
        let repo = repo_with_payment();
        let profile = crate::scope::ReviewScope::default().profile();
        refute_findings(
            report,
            &RefuteOptions {
                mode,
                // One at a time: the scripted provider answers a fixed sequence
                // of rounds, so concurrent counter-checks would interleave them.
                parallel: 1,
                ..RefuteOptions::default()
            },
            &profile,
            repo.path(),
            &["payment.py".to_string()],
            revision,
            false,
            provider,
            output,
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn a_refuted_finding_keeps_its_priority_and_stops_blocking() {
        let provider = MockProvider::new(vec![
            Ok(read_round()),
            Ok(verdict_round(
                "refuted",
                json!([{"path": "payment.py", "line": 19, "quote": "pass"}]),
            )),
        ]);
        let mut report = blocking_report();
        let output = tempfile::tempdir().unwrap();
        let summary = run(
            &provider,
            &mut report,
            output.path(),
            "rev-1",
            RefuteMode::Blocking,
        )
        .await;

        let finding = &report.findings[0];
        // The rule still routes it; only the refutation stops the block.
        assert_eq!(finding.rule_id.as_deref(), Some("er-r01"));
        let refutation = finding.refutation.as_ref().unwrap();
        assert!(refutation.refuted());
        assert_eq!(refutation.verdict, "refuted");
        assert_eq!(refutation.evidence.len(), 1);
        assert!(!report.blocks(false));
        assert_eq!(summary.refuted, 1);
        assert_eq!(summary.calls, 2);
        assert!(output.path().join("refutation.jsonl").is_file());
    }

    #[tokio::test]
    async fn a_refutation_is_not_held_to_its_quotes() {
        // Reproducing a source line exactly is a transcription task the model
        // fails often, so the verdict is recorded as the model gave it. What
        // still holds is that the turn read something before it answered.
        let provider = MockProvider::new(vec![
            Ok(read_round()),
            Ok(verdict_round(
                "refuted",
                json!([{"path": "payment.py", "line": 19, "quote": "not the real line"}]),
            )),
        ]);
        let mut report = blocking_report();
        let output = tempfile::tempdir().unwrap();
        let summary = run(
            &provider,
            &mut report,
            output.path(),
            "rev-1",
            RefuteMode::Blocking,
        )
        .await;

        let refutation = report.findings[0].refutation.as_ref().unwrap();
        assert_eq!(refutation.verdict, "refuted");
        assert_eq!(refutation.evidence.len(), 1);
        assert!(!report.blocks(false));
        assert_eq!(summary.refuted, 1);
    }

    #[tokio::test]
    async fn a_finding_that_stands_keeps_blocking() {
        let provider = MockProvider::new(vec![
            Ok(read_round()),
            Ok(verdict_round("stands", json!([]))),
        ]);
        let mut report = blocking_report();
        let output = tempfile::tempdir().unwrap();
        let summary = run(
            &provider,
            &mut report,
            output.path(),
            "rev-1",
            RefuteMode::Blocking,
        )
        .await;

        assert_eq!(
            report.findings[0].refutation.as_ref().unwrap().verdict,
            "stands"
        );
        assert!(report.blocks(false));
        assert_eq!(summary.stands, 1);
    }

    /// A P1 finding and a mock provider ready for one read and one verdict
    /// round: enough for one counter-check.
    fn p1_report_and_provider() -> (MockProvider, ScoredReport, tempfile::TempDir) {
        let provider = MockProvider::new(vec![
            Ok(read_round()),
            Ok(verdict_round("stands", json!([]))),
        ]);
        (provider, blocking_report(), tempfile::tempdir().unwrap())
    }

    #[tokio::test]
    async fn all_mode_checks_a_finding_that_would_not_block() {
        let (provider, mut report, output) = p1_report_and_provider();
        let repo = repo_with_payment();
        let profile = crate::scope::ReviewScope::default().profile();
        let summary = refute_findings(
            &mut report,
            &RefuteOptions {
                mode: RefuteMode::All,
                parallel: 1,
                ..RefuteOptions::default()
            },
            &profile,
            repo.path(),
            &["payment.py".to_string()],
            "rev-all",
            // Only P0 gates, so the P1 finding would not block.
            false,
            &provider,
            output.path(),
        )
        .await
        .unwrap();
        assert_eq!(summary.mode, "all");
        assert_eq!(summary.candidates, 1, "the P1 finding is still checked");
        assert_eq!(summary.stands, 1);
        assert_eq!(
            report.findings[0].refutation.as_ref().unwrap().verdict,
            "stands"
        );
    }

    #[tokio::test]
    async fn blocking_mode_skips_a_finding_that_cannot_block() {
        // An empty provider would panic if the pass called the model at all.
        let provider = MockProvider::new(vec![]);
        let mut report = blocking_report();
        // Below its quorum, so it cannot block whatever its damage.
        report.findings[0].agreement = Some(crate::model::Agreement {
            runs_seen: 1,
            runs_total: 3,
            required: 2,
            quorum: false,
            advisory: true,
        });
        let output = tempfile::tempdir().unwrap();
        let repo = repo_with_payment();
        let profile = crate::scope::ReviewScope::default().profile();
        let summary = refute_findings(
            &mut report,
            &RefuteOptions {
                mode: RefuteMode::Blocking,
                parallel: 1,
                ..RefuteOptions::default()
            },
            &profile,
            repo.path(),
            &["payment.py".to_string()],
            "rev-blocking",
            false,
            &provider,
            output.path(),
        )
        .await
        .unwrap();
        assert_eq!(summary.mode, "blocking");
        assert_eq!(
            summary.candidates, 0,
            "a finding below its quorum cannot block"
        );
        assert_eq!(summary.calls, 0);
    }

    #[tokio::test]
    async fn a_provider_error_is_recorded_as_an_error_and_keeps_blocking() {
        // The harness pins the retry policy to zero, so the first failure is
        // the last one. A check that returned no verdict settled nothing: the
        // finding keeps its block, so a provider outage cannot open the gate.
        let provider = MockProvider::new(vec![
            Err(ProviderError::request("upstream gone")),
            Err(ProviderError::request("upstream gone")),
        ]);
        let mut report = blocking_report();
        let output = tempfile::tempdir().unwrap();
        let summary = run(
            &provider,
            &mut report,
            output.path(),
            "rev-1",
            RefuteMode::Blocking,
        )
        .await;

        assert_eq!(
            report.findings[0].refutation.as_ref().unwrap().verdict,
            "error"
        );
        assert_eq!(report.findings[0].category(false), Category::Blocking);
        assert!(report.blocks(false));
        assert_eq!(summary.unsure, 0);
        // A provider error is not a considered `unsure`: the pass counts it as a
        // technical failure, and the run turns that into exit 2.
        assert_eq!(summary.errors, 1);
    }

    /// The counter-check reads the files under review, not whatever sits
    /// below the root. A plain tree (no `.git`, so no `.gitignore`) with a
    /// build directory is the case that leaked: a bare `grep` walked into
    /// `target/`, and a `read` of it was allowed.
    #[tokio::test]
    async fn the_counter_check_cannot_reach_build_output() {
        let provider = MockProvider::new(vec![
            Ok(refute_completion(
                "grep",
                json!({"pattern": "STALE_BUILD_COPY"}),
            )),
            Ok(refute_completion(
                "read",
                json!({"path": "target/payment.py"}),
            )),
            Ok(refute_completion("list", json!({"path": "."}))),
            Ok(read_round()),
            Ok(verdict_round("stands", json!([]))),
        ]);
        let repo = repo_with_payment();
        std::fs::create_dir_all(repo.path().join("target")).unwrap();
        std::fs::write(
            repo.path().join("target/payment.py"),
            "STALE_BUILD_COPY = True\n",
        )
        .unwrap();
        let mut report = blocking_report();
        let output = tempfile::tempdir().unwrap();
        let profile = crate::scope::ReviewScope::default().profile();
        let summary = refute_findings(
            &mut report,
            &RefuteOptions {
                mode: RefuteMode::Blocking,
                parallel: 1,
                ..RefuteOptions::default()
            },
            &profile,
            repo.path(),
            &["payment.py".to_string()],
            "rev-1",
            false,
            &provider,
            output.path(),
        )
        .await
        .unwrap();

        assert_eq!(summary.stands, 1, "{summary:?}");
        let seen = provider.seen.lock().unwrap();
        let last = seen.last().expect("the loop called the model");
        // The grep found nothing, the read was refused, the listing shows only
        // the file under review.
        assert!(!last.contains("STALE_BUILD_COPY = True"), "{last}");
        assert!(!last.contains("payment.py\\ntarget/"), "{last}");
        assert!(last.contains("payment.py"), "{last}");
    }

    #[tokio::test]
    async fn a_verdict_with_nothing_read_is_refused() {
        // The model submits first and only reads after the refusal.
        let provider = MockProvider::new(vec![
            Ok(verdict_round(
                "refuted",
                json!([{"path": "payment.py", "line": 19, "quote": "pass"}]),
            )),
            Ok(read_round()),
            Ok(verdict_round(
                "refuted",
                json!([{"path": "payment.py", "line": 19, "quote": "pass"}]),
            )),
        ]);
        let mut report = blocking_report();
        let output = tempfile::tempdir().unwrap();
        let summary = run(
            &provider,
            &mut report,
            output.path(),
            "rev-1",
            RefuteMode::Blocking,
        )
        .await;

        assert_eq!(summary.refuted, 1);
        assert_eq!(summary.calls, 3);
    }

    #[tokio::test]
    async fn the_cache_reuses_a_verdict_for_the_same_revision() {
        let output = tempfile::tempdir().unwrap();
        let cache = output.path().join("refute-cache.jsonl");
        let provider = MockProvider::new(vec![
            Ok(read_round()),
            Ok(verdict_round(
                "refuted",
                json!([{"path": "payment.py", "line": 19, "quote": "pass"}]),
            )),
        ]);
        let mut first = blocking_report();
        let profile = crate::scope::ReviewScope::default().profile();
        let repo = repo_with_payment();
        let options = RefuteOptions {
            mode: RefuteMode::Blocking,
            parallel: 1,
            cache_path: Some(cache.clone()),
            ..RefuteOptions::default()
        };
        let summary = refute_findings(
            &mut first,
            &options,
            &profile,
            repo.path(),
            &["payment.py".to_string()],
            "rev-1",
            false,
            &provider,
            output.path(),
        )
        .await
        .unwrap();
        assert_eq!(summary.refuted, 1);
        assert_eq!(summary.cache_hits, 0);

        // The second run would panic if it called the model: the verdict is a
        // cache hit for the same revision.
        let empty = MockProvider::new(vec![]);
        let mut second = blocking_report();
        let summary = refute_findings(
            &mut second,
            &options,
            &profile,
            repo.path(),
            &["payment.py".to_string()],
            "rev-1",
            false,
            &empty,
            output.path(),
        )
        .await
        .unwrap();
        assert_eq!(summary.cache_hits, 1);
        assert_eq!(summary.calls, 0);
        assert!(second.findings[0].refutation.as_ref().unwrap().refuted());

        // A different revision is a miss: a verdict never survives a code change.
        let provider = MockProvider::new(vec![
            Ok(read_round()),
            Ok(verdict_round("stands", json!([]))),
        ]);
        let mut third = blocking_report();
        let summary = refute_findings(
            &mut third,
            &options,
            &profile,
            repo.path(),
            &["payment.py".to_string()],
            "rev-2",
            false,
            &provider,
            output.path(),
        )
        .await
        .unwrap();
        assert_eq!(summary.cache_hits, 0);
        assert_eq!(summary.stands, 1);
    }

    #[tokio::test]
    async fn refute_off_leaves_the_report_untouched() {
        let provider = MockProvider::new(vec![]);
        let mut report = blocking_report();
        let output = tempfile::tempdir().unwrap();
        let summary = run(
            &provider,
            &mut report,
            output.path(),
            "rev-1",
            RefuteMode::Off,
        )
        .await;

        assert_eq!(summary.mode, "off");
        assert!(report.findings[0].refutation.is_none());
        assert!(report.blocks(false));
        assert_eq!(*provider.calls.lock().unwrap(), 0);
    }

    #[test]
    fn the_block_gate_combines_quorum_and_refutation() {
        let mut report = blocking_report();
        let finding = &mut report.findings[0];

        // No quorum alone already unblocks, even without a refutation.
        finding.agreement = Some(crate::model::Agreement {
            runs_seen: 1,
            runs_total: 3,
            required: 2,
            quorum: false,
            advisory: true,
        });
        assert!(!finding.blocks(false));

        // A quorum with a refuted verdict unblocks too.
        finding.agreement = Some(crate::model::Agreement {
            runs_seen: 2,
            runs_total: 3,
            required: 2,
            quorum: true,
            advisory: false,
        });
        finding.refutation = Some(Refutation {
            verdict: "refuted".into(),
            reason: String::new(),
            evidence: Vec::new(),
            model: "test-model".into(),
            prompt_sha256: String::new(),
            schema_sha256: String::new(),
            usage: None,
        });
        assert!(!finding.blocks(false));

        // A quorum without a refutation blocks: neither condition dropped the
        // other when the two gates were merged.
        finding.refutation = None;
        assert!(finding.blocks(false));
    }

    #[tokio::test]
    async fn a_finding_without_a_quorum_is_not_a_refutation_candidate() {
        let provider = MockProvider::new(vec![]);
        let mut report = blocking_report();
        report.findings[0].agreement = Some(crate::model::Agreement {
            runs_seen: 1,
            runs_total: 3,
            required: 2,
            quorum: false,
            advisory: true,
        });
        let output = tempfile::tempdir().unwrap();
        let summary = run(
            &provider,
            &mut report,
            output.path(),
            "rev-1",
            RefuteMode::Blocking,
        )
        .await;
        assert_eq!(summary.candidates, 0);
        assert_eq!(*provider.calls.lock().unwrap(), 0);
        assert!(report.findings[0].refutation.is_none());
    }

    #[tokio::test]
    async fn a_stands_verdict_is_not_penalised_for_extra_evidence() {
        let provider = MockProvider::new(vec![
            Ok(read_round()),
            Ok(verdict_round(
                "stands",
                json!([{"path": "payment.py", "line": 19, "quote": "a paraphrase"}]),
            )),
        ]);
        let mut report = blocking_report();
        let output = tempfile::tempdir().unwrap();
        run(
            &provider,
            &mut report,
            output.path(),
            "rev-1",
            RefuteMode::Blocking,
        )
        .await;

        let refutation = report.findings[0].refutation.as_ref().unwrap();
        assert_eq!(refutation.verdict, "stands");
        assert!(refutation.evidence.is_empty());
        assert!(report.blocks(false));
    }

    #[tokio::test]
    async fn a_provider_error_is_not_recorded_as_a_cache_hit() {
        // The harness pins the retry policy to zero, so the first failure is
        // the last one: the outcome is `error`, not a cache hit.
        let provider = MockProvider::new(vec![
            Err(ProviderError::request("upstream gone")),
            Err(ProviderError::request("upstream gone")),
        ]);
        let mut report = blocking_report();
        let output = tempfile::tempdir().unwrap();
        run(
            &provider,
            &mut report,
            output.path(),
            "rev-1",
            RefuteMode::Blocking,
        )
        .await;

        let text = std::fs::read_to_string(output.path().join("refutation.jsonl")).unwrap();
        let record = text
            .lines()
            .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
            .find(|record| record["phase"] == "outcome")
            .expect("an outcome record");
        assert_eq!(record["cache"], false, "{record:#}");
        assert_eq!(record["verdict"], "error");
    }

    #[tokio::test]
    async fn the_progress_log_is_written_before_the_verdict() {
        let provider = MockProvider::new(vec![
            Ok(read_round()),
            Ok(verdict_round(
                "refuted",
                json!([{"path": "payment.py", "line": 19, "quote": "pass"}]),
            )),
        ]);
        let mut report = blocking_report();
        let output = tempfile::tempdir().unwrap();
        run(
            &provider,
            &mut report,
            output.path(),
            "rev-1",
            RefuteMode::Blocking,
        )
        .await;

        let text = std::fs::read_to_string(output.path().join("refutation.jsonl")).unwrap();
        let records: Vec<serde_json::Value> = text
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let shape: Vec<(String, String)> = records
            .iter()
            .map(|record| {
                (
                    record["record"].as_str().unwrap_or_default().to_string(),
                    record["phase"].as_str().unwrap_or_default().to_string(),
                )
            })
            .collect();
        assert_eq!(
            shape,
            vec![
                ("start".into(), "".into()),
                ("candidate".into(), "start".into()),
                ("candidate".into(), "outcome".into()),
                ("summary".into(), "".into()),
            ]
        );
        let start = records
            .iter()
            .find(|record| record["phase"] == "start")
            .unwrap();
        assert_eq!(start["total"], 1);
        assert_eq!(start["index"], 1);
        assert!(start["fingerprint"]
            .as_str()
            .unwrap()
            .contains("payment.py"));
        let outcome = records
            .iter()
            .find(|record| record["phase"] == "outcome")
            .unwrap();
        assert_eq!(outcome["verdict"], "refuted");
        assert_eq!(outcome["calls"], 2);
        assert!(outcome["duration_ms"].is_u64());
    }
}
