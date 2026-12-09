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
//! is reported as not blocking. A refutation without evidence that validates
//! against the source is refused, and every failure mode (transport, budget,
//! unparseable answer) leaves the finding blocking.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::model::{Evidence, Priority, Refutation, ScoredFinding, ScoredReport};
use crate::providers::{
    extract_any_tool_call, refutation_contract, refutation_tools_for, ReviewProvider,
    LIST_FILES_TOOL_NAME, READ_FILE_TOOL_NAME, REFUTE_SCHEMA, REFUTE_SYSTEM_PROMPT,
    REFUTE_TOOL_NAME, SEARCH_TOOL_NAME,
};
use crate::scope::ReviewProfile;
use crate::source::Source;
use crate::validate::{evidence_errors, refutation_schema_errors};

use super::tools::{list_files, push_tool_result, read_file, search};
use super::Unit;

/// Candidates checked per run unless the caller asks for a different count.
pub const DEFAULT_REFUTE_MAX: usize = 10;
/// Rounds one refutation may spend before it gives up and keeps the block.
pub const DEFAULT_REFUTE_STEPS: usize = 8;
/// Total bytes one refutation may pull out of the source. Smaller than the
/// review loop's context budget: a counter-check reads the finding's file and a
/// caller, not the whole repository. A hard stop, not a hint.
const REFUTE_READ_BYTES: usize = 256 * 1024;
/// How often the identical read/list/search call may be repeated before the
/// counter-check gives up. One repeat is tolerated; a third is a stall.
const REFUTE_MAX_IDENTICAL_CALLS: usize = 2;

/// Whether the counter-check runs, and on what.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum RefuteMode {
    /// Check every finding that would block.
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
    pub cache_path: Option<PathBuf>,
}

impl Default for RefuteOptions {
    fn default() -> Self {
        Self {
            mode: RefuteMode::Off,
            max: DEFAULT_REFUTE_MAX,
            steps: DEFAULT_REFUTE_STEPS,
            cache_path: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RefutationSummary {
    /// `blocking` when the pass ran, `off` otherwise.
    pub mode: String,
    pub model: String,
    pub candidates: usize,
    pub refuted: usize,
    pub stands: usize,
    pub unsure: usize,
    /// Candidates whose quoted evidence did not validate against the source.
    pub invalid_evidence: usize,
    pub cache_hits: usize,
    pub calls: usize,
    pub usage: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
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
            invalid_evidence: 0,
            cache_hits: 0,
            calls: 0,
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

/// Run the counter-check over every finding of `report` that would block, and
/// record the verdict on the finding. Returns the summary; a failure to run the
/// pass at all is not fatal, it just leaves the findings blocking.
#[allow(clippy::too_many_arguments)]
pub async fn refute_blocking(
    report: &mut ScoredReport,
    options: &RefuteOptions,
    profile: &ReviewProfile,
    source: &dyn Source,
    files: &[String],
    revision: &str,
    fail_on: &[Priority],
    baseline_aware: bool,
    provider: &dyn ReviewProvider,
    output: &Path,
) -> Result<RefutationSummary> {
    let model = provider.model().to_string();
    if options.mode == RefuteMode::Off {
        return Ok(RefutationSummary::off(&model));
    }

    let contract = refutation_contract()?;
    let tools = refutation_tools_for(profile)?;
    let prompt_sha = crate::hash::sha256_hex(REFUTE_SYSTEM_PROMPT.as_bytes());
    let schema_sha = crate::hash::sha256_hex(REFUTE_SCHEMA.as_bytes());

    // The whole readable set is one synthetic unit: the counter-check is not
    // confined to the file of the finding, it has to reach the callers.
    let unit = Unit {
        id: 0,
        files: files.to_vec(),
        context: Arc::from(files),
        inventory: String::new(),
    };

    let candidates: Vec<usize> = report
        .findings
        .iter()
        .enumerate()
        .filter(|(_, finding)| finding.blocks(fail_on, baseline_aware))
        .map(|(index, _)| index)
        .take(options.max)
        .collect();

    let cache_path = options
        .cache_path
        .clone()
        .unwrap_or_else(|| output.join("refute-cache.jsonl"));
    let mut cache = load_cache(&cache_path);
    let mut summary = RefutationSummary {
        mode: "blocking".into(),
        model: model.clone(),
        candidates: candidates.len(),
        refuted: 0,
        stands: 0,
        unsure: 0,
        invalid_evidence: 0,
        cache_hits: 0,
        calls: 0,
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
        "mode": "blocking",
        "model": model.clone(),
        "candidates": summary.candidates,
        "revision": revision,
        "prompt_sha256": prompt_sha.clone(),
        "schema_sha256": schema_sha.clone(),
    }))?;

    let total = summary.candidates;
    for (position, index) in candidates.into_iter().enumerate() {
        let finding = report.findings[index].clone();
        let finding_key = finding_key(&finding);
        let key = cache_key(&finding_key, revision, &prompt_sha, &schema_sha, &model);
        log.append(&json!({
            "record": "candidate",
            "phase": "start",
            "index": position + 1,
            "total": total,
            "fingerprint": finding.fingerprint.clone(),
            "path": finding.path.clone(),
            "line_start": finding.line_start,
            "line_end": finding.line_end,
            "priority": finding.priority,
            "elapsed_ms": started.elapsed().as_millis(),
        }))?;
        let candidate_started = Instant::now();
        let outcome = if let Some(hit) = cache.get(&key) {
            summary.cache_hits += 1;
            RefuteOutcome {
                verdict: hit.verdict.clone(),
                reason: hit.reason.clone(),
                evidence: hit.evidence.clone(),
                calls: 0,
                usage: Vec::new(),
                cacheable: true,
                invalid_evidence: false,
                from_cache: true,
            }
        } else {
            refute_one(
                &finding,
                &contract,
                &tools,
                &unit,
                source,
                provider,
                options.steps,
            )
            .await
        };

        summary.calls += outcome.calls;
        summary.usage.extend(outcome.usage.iter().cloned());
        if outcome.invalid_evidence {
            summary.invalid_evidence += 1;
        }
        match outcome.verdict.as_str() {
            "refuted" => summary.refuted += 1,
            "stands" => summary.stands += 1,
            _ => summary.unsure += 1,
        }

        if outcome.cacheable && !outcome.invalid_evidence {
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
            "invalid_evidence": outcome.invalid_evidence,
            "cache": outcome.from_cache,
            "calls": outcome.calls,
            "duration_ms": candidate_started.elapsed().as_millis(),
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
        "invalid_evidence": summary.invalid_evidence,
        "cache_hits": summary.cache_hits,
        "calls": summary.calls,
        "duration_ms": started.elapsed().as_millis(),
    }))?;
    Ok(summary)
}

struct RefuteOutcome {
    verdict: String,
    reason: String,
    evidence: Vec<Evidence>,
    calls: usize,
    usage: Vec<Value>,
    /// A real answer that may be stored. Failures and invalid evidence are not.
    cacheable: bool,
    invalid_evidence: bool,
    /// The verdict came from the cache; no model call was made for it.
    from_cache: bool,
}

impl RefuteOutcome {
    fn unsure(reason: String, calls: usize, usage: Vec<Value>) -> Self {
        Self {
            verdict: "unsure".into(),
            reason,
            evidence: Vec::new(),
            calls,
            usage,
            cacheable: false,
            invalid_evidence: false,
            from_cache: false,
        }
    }
}

/// One bounded conversation per finding. Every exit that is not a validated
/// verdict returns `unsure`, which keeps the finding blocking.
async fn refute_one(
    finding: &ScoredFinding,
    contract: &crate::providers::ToolContract,
    tools: &Value,
    unit: &Unit,
    source: &dyn Source,
    provider: &dyn ReviewProvider,
    steps: usize,
) -> RefuteOutcome {
    let mut messages: Vec<Value> = vec![json!({
        "role": "user",
        "content": refutation_prompt(finding),
    })];
    let mut read_bytes = 0usize;
    let mut context_bytes = 0usize;
    let mut calls = 0usize;
    let mut usage: Vec<Value> = Vec::new();
    let mut inspections = 0usize;
    let mut nudged = false;
    let mut seen_calls: BTreeMap<(String, String), usize> = BTreeMap::new();

    for _ in 0..steps.max(1) {
        let completion = match provider
            .agentic_round(contract.system_prompt, tools, &messages)
            .await
        {
            Ok(completion) => completion,
            Err(error) => {
                return RefuteOutcome::unsure(
                    format!("refutation call failed: {error}"),
                    calls,
                    usage,
                )
            }
        };
        calls += 1;
        if let Some(value) = completion.usage.clone() {
            usage.push(value);
        }

        let call = match extract_any_tool_call(&completion.raw_response) {
            Ok(call) => call,
            Err(_) => {
                if nudged {
                    return RefuteOutcome::unsure(
                        "the model kept answering without a tool call".into(),
                        calls,
                        usage,
                    );
                }
                nudged = true;
                messages.push(json!({
                    "role": "user",
                    "content": format!(
                        "Do not answer in prose. Inspect the code with {READ_FILE_TOOL_NAME}, {LIST_FILES_TOOL_NAME} or {SEARCH_TOOL_NAME}, then call {REFUTE_TOOL_NAME} with one verdict."
                    )
                }));
                continue;
            }
        };

        let arguments: Value = match serde_json::from_str(&call.arguments) {
            Ok(value) => value,
            Err(error) => {
                let note = format!("arguments are not valid JSON: {error}");
                push_tool_result(&mut messages, &call.name, &call.arguments, &note);
                continue;
            }
        };

        // A stall guard: repeating the identical read/list/search call means the
        // model is not making progress, and retrying only burns the budget.
        if matches!(
            call.name.as_str(),
            READ_FILE_TOOL_NAME | LIST_FILES_TOOL_NAME | SEARCH_TOOL_NAME
        ) {
            let count = seen_calls
                .entry((call.name.clone(), call.arguments.clone()))
                .or_insert(0);
            *count += 1;
            if *count > REFUTE_MAX_IDENTICAL_CALLS {
                return RefuteOutcome::unsure(
                    format!(
                        "the model repeated the identical {} call {} times",
                        call.name, *count
                    ),
                    calls,
                    usage,
                );
            }
        }

        match call.name.as_str() {
            READ_FILE_TOOL_NAME => {
                match read_file(
                    unit,
                    source,
                    &arguments,
                    &mut read_bytes,
                    &mut context_bytes,
                ) {
                    Ok(text) => {
                        inspections += 1;
                        push_tool_result(&mut messages, &call.name, &call.arguments, &text);
                    }
                    Err(message) => push_tool_result(
                        &mut messages,
                        &call.name,
                        &call.arguments,
                        &format!("error: {message}"),
                    ),
                }
            }
            LIST_FILES_TOOL_NAME => match list_files(unit, &arguments) {
                Ok(text) => {
                    inspections += 1;
                    push_tool_result(&mut messages, &call.name, &call.arguments, &text);
                }
                Err(message) => push_tool_result(
                    &mut messages,
                    &call.name,
                    &call.arguments,
                    &format!("error: {message}"),
                ),
            },
            SEARCH_TOOL_NAME => {
                match search(
                    unit,
                    source,
                    &arguments,
                    &mut read_bytes,
                    &mut context_bytes,
                ) {
                    Ok(text) => {
                        inspections += 1;
                        push_tool_result(&mut messages, &call.name, &call.arguments, &text);
                    }
                    Err(message) => push_tool_result(
                        &mut messages,
                        &call.name,
                        &call.arguments,
                        &format!("error: {message}"),
                    ),
                }
            }
            REFUTE_TOOL_NAME => {
                // A verdict with nothing read behind it is an opinion, not a
                // check. Refuse it once and ask for the read.
                if inspections == 0 {
                    let note = format!(
                        "error: nothing has been read yet. Call {READ_FILE_TOOL_NAME} for the code you are judging, then call {REFUTE_TOOL_NAME}."
                    );
                    push_tool_result(&mut messages, &call.name, &call.arguments, &note);
                    continue;
                }
                return match parse_refutation(&arguments, source) {
                    Ok(outcome) => RefuteOutcome {
                        calls,
                        usage,
                        ..outcome
                    },
                    Err(message) => {
                        let note = format!("error: {message}");
                        push_tool_result(&mut messages, &call.name, &call.arguments, &note);
                        continue;
                    }
                };
            }
            other => {
                // A tool outside the refutation set means the provider offered
                // the wrong tools or the model hallucinated one. Retrying would
                // only repeat the same call, so this is a hard unsure.
                return RefuteOutcome::unsure(
                    format!(
                        "the model called {other}, which is not one of {READ_FILE_TOOL_NAME}, {LIST_FILES_TOOL_NAME}, {SEARCH_TOOL_NAME}, {REFUTE_TOOL_NAME}"
                    ),
                    calls,
                    usage,
                );
            }
        }
        if read_bytes + context_bytes > REFUTE_READ_BYTES {
            return RefuteOutcome::unsure(
                format!("refutation read more than {REFUTE_READ_BYTES} bytes of source"),
                calls,
                usage,
            );
        }
    }

    RefuteOutcome::unsure(
        format!("refutation used all {steps} round(s) without a verdict"),
        calls,
        usage,
    )
}

/// Validate a submitted verdict. `Err` means the answer is malformed and the
/// model gets another round; `Ok` is always a verdict, possibly `unsure` when
/// the quoted evidence did not validate.
fn parse_refutation(
    arguments: &Value,
    source: &dyn Source,
) -> std::result::Result<RefuteOutcome, String> {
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

    // Only a `refuted` verdict rests on the quoted lines, so only it is held to
    // them. A `stands`/`unsure` answer may mention evidence, but it does not
    // change the outcome and is not validated: a paraphrase must not turn a
    // blocking `stands` into an `unsure` with a rewritten reason.
    if verdict != "refuted" {
        return Ok(RefuteOutcome {
            verdict,
            reason,
            evidence: Vec::new(),
            calls: 0,
            usage: Vec::new(),
            cacheable: true,
            invalid_evidence: false,
            from_cache: false,
        });
    }

    let evidence_problems = evidence_errors(source, &evidence);
    if !evidence_problems.is_empty() {
        return Ok(RefuteOutcome {
            verdict: "unsure".into(),
            reason: format!(
                "the quoted evidence did not validate: {}",
                evidence_problems.join("; ")
            ),
            evidence: Vec::new(),
            calls: 0,
            usage: Vec::new(),
            cacheable: false,
            invalid_evidence: true,
            from_cache: false,
        });
    }

    Ok(RefuteOutcome {
        verdict,
        reason,
        evidence,
        calls: 0,
        usage: Vec::new(),
        cacheable: true,
        invalid_evidence: false,
        from_cache: false,
    })
}

fn refutation_prompt(finding: &ScoredFinding) -> String {
    let mut prompt = String::from("Refute this finding if the code allows it.\n\n");
    prompt.push_str(&format!(
        "  path: {}:{}-{}\n",
        finding.path, finding.line_start, finding.line_end
    ));
    prompt.push_str(&format!(
        "  pattern: {} ({})\n",
        finding.pattern_id,
        finding.pattern_id.title()
    ));
    prompt.push_str(&format!("  message: {}\n", finding.message));
    prompt.push_str(&format!(
        "  facts: {}\n",
        serde_json::to_string(&finding.facts).unwrap_or_else(|_| "{}".into())
    ));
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
        "facts": finding.facts,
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

fn load_cache(path: &Path) -> BTreeMap<String, CacheEntry> {
    let mut cache = BTreeMap::new();
    let Ok(text) = std::fs::read_to_string(path) else {
        return cache;
    };
    for line in text.lines() {
        let Ok(entry) = serde_json::from_str::<CacheEntry>(line) else {
            continue;
        };
        cache.insert(entry.key.clone(), entry);
    }
    cache
}

fn save_cache(path: &Path, cache: &BTreeMap<String, CacheEntry>) -> Result<()> {
    let mut out = String::new();
    for entry in cache.values() {
        out.push_str(&serde_json::to_string(entry)?);
        out.push('\n');
    }
    std::fs::write(path, out).with_context(|| format!("write {}", path.display()))
}

/// Append-only progress log for the counter-check. One JSON object per line,
/// flushed after every write, so a run that is waiting on a model call can be
/// seen while it waits.
struct LiveLog {
    file: std::fs::File,
    path: PathBuf,
}

impl LiveLog {
    fn create(path: &Path) -> Result<Self> {
        let file =
            std::fs::File::create(path).with_context(|| format!("create {}", path.display()))?;
        Ok(Self {
            file,
            path: path.to_path_buf(),
        })
    }

    fn append(&mut self, value: &Value) -> Result<()> {
        use std::io::Write;
        let line = serde_json::to_string(value)?;
        writeln!(self.file, "{line}").with_context(|| format!("write {}", self.path.display()))?;
        self.file
            .flush()
            .with_context(|| format!("flush {}", self.path.display()))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::model::ReviewInput;
    use crate::providers::{Completion, ProviderError};

    fn refute_completion(name: &str, arguments: Value) -> Completion {
        Completion {
            payload: Value::Null,
            usage: Some(json!({"total_tokens": 3})),
            model: "test-model".into(),
            metadata: Default::default(),
            raw_response: json!({"choices": [{"message": {"tool_calls": [
                {"function": {"name": name, "arguments": arguments.to_string()}}
            ]}}]}),
        }
    }

    struct MockProvider {
        rounds: Mutex<std::collections::VecDeque<Result<Completion, ProviderError>>>,
        calls: Mutex<usize>,
    }

    impl MockProvider {
        fn new(rounds: Vec<Result<Completion, ProviderError>>) -> Self {
            Self {
                rounds: Mutex::new(rounds.into()),
                calls: Mutex::new(0),
            }
        }
    }

    #[async_trait::async_trait]
    impl ReviewProvider for MockProvider {
        async fn review_round(&self, _messages: &[Value]) -> Result<Completion, ProviderError> {
            unreachable!("refutation tests never run a review round")
        }

        async fn agentic_round(
            &self,
            _system_prompt: &str,
            _tools: &Value,
            _messages: &[Value],
        ) -> Result<Completion, ProviderError> {
            *self.calls.lock().unwrap() += 1;
            self.rounds
                .lock()
                .unwrap()
                .pop_front()
                .expect("scripted refutation provider ran out of rounds")
        }

        fn name(&self) -> &'static str {
            "mock"
        }

        fn model(&self) -> &str {
            "test-model"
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

    fn p1_report() -> ScoredReport {
        let input: ReviewInput = serde_json::from_value(json!({"findings": [{
            "pattern_id": "EH02",
            "rule_id": null,
            "path": "payment.py",
            "line_start": 17,
            "line_end": 19,
            "facts": {
                "failure_point": "persistence",
                "failure_effect": "silent_wrong_persisted",
                "data_class": "money",
                "blast_radius": "request",
                "exposure": "unknown",
                "test_covers_path": "unknown",
                "observability": "neither",
                "recoverability": "unknown"
            },
            "evidence": [{"path": "payment.py", "line": 19, "quote": "pass"}],
            "message": "commit failure is swallowed",
            "suggestion": null,
            "confidence": 0.9
        }]}))
        .unwrap();
        let policy = crate::policy::Policy::from_yaml(crate::policy::BUILTIN_POLICY).unwrap();
        let report = policy.score(&input);
        assert_eq!(report.findings[0].priority, Priority::P1);
        report
    }

    fn read_round() -> Completion {
        refute_completion(
            READ_FILE_TOOL_NAME,
            json!({"path": "payment.py", "line_start": 1, "line_end": 100000}),
        )
    }

    fn verdict_round(verdict: &str, evidence: Value) -> Completion {
        refute_completion(
            REFUTE_TOOL_NAME,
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
        let source = crate::source::WorktreeSource::new(repo.path());
        let profile = crate::scope::ReviewScope::default().profile();
        refute_blocking(
            report,
            &RefuteOptions {
                mode,
                ..RefuteOptions::default()
            },
            &profile,
            &source,
            &["payment.py".to_string()],
            revision,
            &[Priority::P0, Priority::P1],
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
        let mut report = p1_report();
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
        assert_eq!(finding.priority, Priority::P1, "priority must not change");
        let refutation = finding.refutation.as_ref().unwrap();
        assert!(refutation.refuted());
        assert_eq!(refutation.verdict, "refuted");
        assert_eq!(refutation.evidence.len(), 1);
        assert!(!report.blocks(&[Priority::P0, Priority::P1], false));
        assert_eq!(summary.refuted, 1);
        assert_eq!(summary.calls, 2);
        assert!(output.path().join("refutation.jsonl").is_file());
    }

    #[tokio::test]
    async fn a_refutation_with_invalid_evidence_is_unsure_and_keeps_blocking() {
        let provider = MockProvider::new(vec![
            Ok(read_round()),
            Ok(verdict_round(
                "refuted",
                json!([{"path": "payment.py", "line": 19, "quote": "not the real line"}]),
            )),
        ]);
        let mut report = p1_report();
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
            "unsure"
        );
        assert!(report.blocks(&[Priority::P0, Priority::P1], false));
        assert_eq!(summary.invalid_evidence, 1);
        assert_eq!(summary.unsure, 1);
    }

    #[tokio::test]
    async fn a_finding_that_stands_keeps_blocking() {
        let provider = MockProvider::new(vec![
            Ok(read_round()),
            Ok(verdict_round("stands", json!([]))),
        ]);
        let mut report = p1_report();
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
        assert!(report.blocks(&[Priority::P0, Priority::P1], false));
        assert_eq!(summary.stands, 1);
    }

    #[tokio::test]
    async fn a_provider_error_keeps_the_finding_blocking() {
        let provider = MockProvider::new(vec![Err(ProviderError::request("upstream gone"))]);
        let mut report = p1_report();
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
            "unsure"
        );
        assert!(report.blocks(&[Priority::P0, Priority::P1], false));
        assert_eq!(summary.unsure, 1);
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
        let mut report = p1_report();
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
        let mut first = p1_report();
        let profile = crate::scope::ReviewScope::default().profile();
        let repo = repo_with_payment();
        let source = crate::source::WorktreeSource::new(repo.path());
        let options = RefuteOptions {
            mode: RefuteMode::Blocking,
            cache_path: Some(cache.clone()),
            ..RefuteOptions::default()
        };
        let summary = refute_blocking(
            &mut first,
            &options,
            &profile,
            &source,
            &["payment.py".to_string()],
            "rev-1",
            &[Priority::P0, Priority::P1],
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
        let mut second = p1_report();
        let summary = refute_blocking(
            &mut second,
            &options,
            &profile,
            &source,
            &["payment.py".to_string()],
            "rev-1",
            &[Priority::P0, Priority::P1],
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
        let mut third = p1_report();
        let summary = refute_blocking(
            &mut third,
            &options,
            &profile,
            &source,
            &["payment.py".to_string()],
            "rev-2",
            &[Priority::P0, Priority::P1],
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
        let mut report = p1_report();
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
        assert!(report.blocks(&[Priority::P0, Priority::P1], false));
        assert_eq!(*provider.calls.lock().unwrap(), 0);
    }

    #[test]
    fn the_block_gate_combines_quorum_and_refutation() {
        let mut report = p1_report();
        let finding = &mut report.findings[0];

        // No quorum alone already unblocks, even without a refutation.
        finding.agreement = Some(crate::model::Agreement {
            runs_seen: 1,
            runs_total: 3,
            required: 2,
            quorum: false,
            advisory: true,
        });
        assert!(!finding.blocks(&[Priority::P0, Priority::P1], false));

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
        assert!(!finding.blocks(&[Priority::P0, Priority::P1], false));

        // A quorum without a refutation blocks: neither condition dropped the
        // other when the two gates were merged.
        finding.refutation = None;
        assert!(finding.blocks(&[Priority::P0, Priority::P1], false));
    }

    #[tokio::test]
    async fn a_finding_without_a_quorum_is_not_a_refutation_candidate() {
        let provider = MockProvider::new(vec![]);
        let mut report = p1_report();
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
        let mut report = p1_report();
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
        assert_eq!(refutation.verdict, "stands");
        assert!(refutation.evidence.is_empty());
        assert_eq!(summary.invalid_evidence, 0);
        assert!(report.blocks(&[Priority::P0, Priority::P1], false));
    }

    #[tokio::test]
    async fn repeating_the_identical_read_is_a_stall_and_keeps_blocking() {
        let provider =
            MockProvider::new(vec![Ok(read_round()), Ok(read_round()), Ok(read_round())]);
        let mut report = p1_report();
        let output = tempfile::tempdir().unwrap();
        let summary = run(
            &provider,
            &mut report,
            output.path(),
            "rev-1",
            RefuteMode::Blocking,
        )
        .await;

        assert_eq!(summary.unsure, 1);
        assert!(report.blocks(&[Priority::P0, Priority::P1], false));
    }

    #[tokio::test]
    async fn a_provider_error_is_not_recorded_as_a_cache_hit() {
        let provider = MockProvider::new(vec![Err(ProviderError::request("upstream gone"))]);
        let mut report = p1_report();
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
        assert_eq!(record["verdict"], "unsure");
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
        let mut report = p1_report();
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

    #[tokio::test]
    async fn the_read_budget_is_a_hard_stop() {
        let repo = tempfile::tempdir().unwrap();
        // ~400 KB across 4000 lines, so a 400-line read is capped at 32 KB.
        let mut source_text = String::new();
        for index in 0..4000 {
            source_text.push_str(&format!("line_{index} {}\n", "x".repeat(90)));
        }
        std::fs::write(repo.path().join("big.py"), &source_text).unwrap();
        let source = crate::source::WorktreeSource::new(repo.path());
        let profile = crate::scope::ReviewScope::default().profile();

        let rounds: Vec<_> = (0..12)
            .map(|index| {
                let start = index * 400 + 1;
                Ok(refute_completion(
                    READ_FILE_TOOL_NAME,
                    json!({"path": "big.py", "line_start": start, "line_end": start + 399}),
                ))
            })
            .collect();
        let provider = MockProvider::new(rounds);
        let mut report = p1_report();
        let output = tempfile::tempdir().unwrap();
        let summary = refute_blocking(
            &mut report,
            &RefuteOptions {
                mode: RefuteMode::Blocking,
                steps: 12,
                ..RefuteOptions::default()
            },
            &profile,
            &source,
            &["big.py".to_string()],
            "rev-1",
            &[Priority::P0, Priority::P1],
            false,
            &provider,
            output.path(),
        )
        .await
        .unwrap();

        assert_eq!(summary.unsure, 1);
        assert!(report.blocks(&[Priority::P0, Priority::P1], false));
        let reason = &report.findings[0].refutation.as_ref().unwrap().reason;
        assert!(reason.contains("read more than"), "{reason}");
    }
}
