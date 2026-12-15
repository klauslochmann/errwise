//! Damage classification: what harm a finding does in normal use.
//!
//! `--damage-category` asks one bounded agentic call per finding which of a few
//! fixed kinds of harm the defect does: `data_loss`, `data_corruption`,
//! `hang`, `crash`, `silent_failure` — or `none`, or `unsure`. The call names
//! the trigger and the consequence it rests on, so a category is a claim about
//! the code that a reader (or a test) can check, not a severity score.
//!
//! By default the pass only records. The category is written to the
//! findings, the reports and `run.json`; it does not change the gate. It runs
//! after the counter-check, on the findings the counter-check did not refute,
//! and the findings that would block go first when `--damage-max` cuts the
//! list.
//!
//! `--damage-gate` lets the category decide the gate instead of the rules and
//! the run's default disposition: a damaging category (`data_loss`,
//! `data_corruption`, `crash`, `hang`, `silent_failure`) makes the finding
//! blocking, `none` makes it advisory. `unsure`, `error` and an unclassified
//! finding keep the gate the rules gave them. The passes that remove a block
//! still come first: a finding the counter-check refuted or left `unsure`, a
//! test did not reproduce, below its quorum or known to the baseline does not
//! block, whatever its category.
//!
//! A call that produced no category at all (transport, budget, an answer that
//! fails the schema) is recorded as `error`, the run's status is `partial`
//! and it exits 2, the same as a counter-check without a verdict.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::refute::LiveLog;
use crate::model::{Damage, Evidence, Gate, ScoredFinding, ScoredReport};
use crate::providers::{ReviewProvider, DAMAGE_SCHEMA, DAMAGE_SYSTEM_PROMPT};
use crate::rules::Disposition;
use crate::validate::damage_schema_errors;

/// Findings classified per run unless the caller asks for a different count.
pub const DEFAULT_DAMAGE_MAX: usize = 50;
/// Rounds one classification may spend before it gives up. A runaway guard,
/// not a cost control, like the counter-check's.
pub const DEFAULT_DAMAGE_STEPS: usize = 100;
/// Classifications in flight at once.
pub const DEFAULT_DAMAGE_PARALLEL: usize = 5;

#[derive(Debug, Clone)]
pub struct DamageOptions {
    pub enabled: bool,
    /// `--damage-gate`: let the category decide the gate.
    pub gate: bool,
    pub max: usize,
    pub steps: usize,
    pub parallel: usize,
    pub cache_path: Option<PathBuf>,
}

impl Default for DamageOptions {
    fn default() -> Self {
        Self {
            enabled: false,
            gate: false,
            max: DEFAULT_DAMAGE_MAX,
            steps: DEFAULT_DAMAGE_STEPS,
            parallel: DEFAULT_DAMAGE_PARALLEL,
            cache_path: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DamageSummary {
    /// `on` when the pass ran, `off` otherwise.
    pub mode: String,
    pub model: String,
    pub candidates: usize,
    /// How many findings got each category, `error` included.
    pub categories: BTreeMap<String, usize>,
    /// Calls that ended without a validated category.
    pub errors: usize,
    pub cache_hits: usize,
    pub calls: usize,
    /// Findings `--damage-max` left unclassified.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub skipped: usize,
    /// `--damage-gate`: findings whose category made them blocking.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub gated_blocking: usize,
    /// `--damage-gate`: findings whose category made them advisory.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub gated_advisory: usize,
    pub usage: Vec<Value>,
}

fn is_zero(value: &usize) -> bool {
    *value == 0
}

impl DamageSummary {
    fn off(model: &str) -> Self {
        Self {
            mode: "off".into(),
            model: model.into(),
            candidates: 0,
            categories: BTreeMap::new(),
            errors: 0,
            cache_hits: 0,
            calls: 0,
            skipped: 0,
            gated_blocking: 0,
            gated_advisory: 0,
            usage: Vec::new(),
        }
    }

    /// True when the pass did not run; the summary is then left out of
    /// `run.json`, so a run without `--damage-category` is unchanged.
    pub fn is_off(&self) -> bool {
        self.mode == "off"
    }
}

impl Default for DamageSummary {
    fn default() -> Self {
        Self::off("")
    }
}

/// Whether a finding is worth classifying: one the counter-check refuted, or a
/// test did not reproduce, is a likely false positive, and its damage is moot.
fn is_candidate(finding: &ScoredFinding) -> bool {
    let refuted = finding
        .refutation
        .as_ref()
        .is_some_and(|refutation| refutation.refuted());
    let not_reproduced = finding
        .verification
        .as_ref()
        .is_some_and(|verification| verification.not_reproduced());
    !refuted && !not_reproduced
}

/// Classify the damage of every finding that is still believed, and record the
/// category on each. Returns the summary.
#[allow(clippy::too_many_arguments)]
pub async fn classify_findings(
    report: &mut ScoredReport,
    options: &DamageOptions,
    repo_root: &Path,
    files: &[String],
    revision: &str,
    baseline_aware: bool,
    provider: &dyn ReviewProvider,
    output: &Path,
) -> Result<DamageSummary> {
    let model = provider.model().to_string();
    if !options.enabled {
        return Ok(DamageSummary::off(&model));
    }

    let prompt_sha = crate::hash::sha256_hex(DAMAGE_SYSTEM_PROMPT.as_bytes());
    let schema_sha = crate::hash::sha256_hex(DAMAGE_SCHEMA.as_bytes());

    // The findings that would block go first, so `--damage-max` leaves the
    // ones that matter least unclassified.
    let (mut candidates, rest): (Vec<usize>, Vec<usize>) = report
        .findings
        .iter()
        .enumerate()
        .filter(|(_, finding)| is_candidate(finding))
        .map(|(index, _)| index)
        .partition(|index| report.findings[*index].blocks(baseline_aware));
    candidates.extend(rest);
    let skipped = candidates.len().saturating_sub(options.max);
    candidates.truncate(options.max);
    candidates.sort_unstable();
    if skipped > 0 {
        eprintln!(
            "errwise: warning: --damage-max {} left {skipped} finding(s) without a damage category",
            options.max
        );
    }

    let cache_path = options
        .cache_path
        .clone()
        .unwrap_or_else(|| output.join("damage-cache.jsonl"));
    let mut cache = load_cache(&cache_path)?;
    let mut summary = DamageSummary {
        mode: "on".into(),
        model: model.clone(),
        candidates: candidates.len(),
        categories: BTreeMap::new(),
        errors: 0,
        cache_hits: 0,
        calls: 0,
        skipped,
        gated_blocking: 0,
        gated_advisory: 0,
        usage: Vec::new(),
    };
    let mut log = LiveLog::create(&output.join("damage.jsonl"))?;
    let started = Instant::now();
    log.append(&json!({
        "record": "start",
        "model": model.clone(),
        "candidates": summary.candidates,
        "revision": revision,
        "prompt_sha256": prompt_sha.clone(),
        "schema_sha256": schema_sha.clone(),
    }))?;

    struct Candidate {
        index: usize,
        finding: ScoredFinding,
        key: String,
        cached: Option<DamageOutcome>,
    }

    let items: Vec<Candidate> = candidates
        .into_iter()
        .map(|index| {
            let finding = report.findings[index].clone();
            let key = cache_key(
                &finding_key(&finding),
                revision,
                &prompt_sha,
                &schema_sha,
                &model,
            );
            let cached = cache.get(&key).map(|hit| DamageOutcome {
                answer: hit.answer.clone(),
                calls: 0,
                usage: Vec::new(),
                from_cache: true,
                failed: false,
            });
            Candidate {
                index,
                finding,
                key,
                cached,
            }
        })
        .collect();

    let parallel = options.parallel.max(1);
    let mut outcomes: Vec<(usize, DamageOutcome, u128)> =
        futures_util::stream::iter(items.iter().enumerate())
            .map(|(slot, item)| async move {
                let candidate_started = Instant::now();
                let outcome = match &item.cached {
                    Some(hit) => hit.clone(),
                    None => {
                        classify_one(&item.finding, repo_root, provider, files, options.steps).await
                    }
                };
                (slot, outcome, candidate_started.elapsed().as_millis())
            })
            .buffer_unordered(parallel)
            .collect()
            .await;
    outcomes.sort_by_key(|(slot, _, _)| *slot);

    for (position, (slot, outcome, duration_ms)) in outcomes.into_iter().enumerate() {
        let item = &items[slot];
        summary.calls += outcome.calls;
        summary.usage.extend(outcome.usage.iter().cloned());
        if outcome.from_cache {
            summary.cache_hits += 1;
        }
        if outcome.failed {
            summary.errors += 1;
        }
        *summary
            .categories
            .entry(outcome.answer.category.clone())
            .or_insert(0) += 1;
        if !outcome.failed {
            cache.insert(
                item.key.clone(),
                CacheEntry {
                    key: item.key.clone(),
                    answer: outcome.answer.clone(),
                    model: model.clone(),
                    prompt_sha256: prompt_sha.clone(),
                    schema_sha256: schema_sha.clone(),
                    source_revision: revision.to_string(),
                },
            );
        }

        let answer = &outcome.answer;
        report.findings[item.index].damage = Some(Damage {
            category: answer.category.clone(),
            trigger: answer.trigger.clone(),
            consequence: answer.consequence.clone(),
            reason: answer.reason.clone(),
            evidence: answer.evidence.clone(),
            model: model.clone(),
            prompt_sha256: prompt_sha.clone(),
            schema_sha256: schema_sha.clone(),
            usage: outcome.usage.last().cloned(),
        });

        log.append(&json!({
            "record": "candidate",
            "index": position + 1,
            "fingerprint": item.finding.fingerprint,
            "path": item.finding.path,
            "line_start": item.finding.line_start,
            "line_end": item.finding.line_end,
            "category": answer.category,
            "trigger": answer.trigger,
            "consequence": answer.consequence,
            "reason": answer.reason,
            "evidence": answer.evidence,
            "cache": outcome.from_cache,
            "calls": outcome.calls,
            "duration_ms": duration_ms,
            "elapsed_ms": started.elapsed().as_millis(),
            "usage": outcome.usage,
        }))?;
    }

    save_cache(&cache_path, &cache)?;
    log.append(&json!({
        "record": "summary",
        "candidates": summary.candidates,
        "categories": summary.categories,
        "errors": summary.errors,
        "cache_hits": summary.cache_hits,
        "calls": summary.calls,
        "duration_ms": started.elapsed().as_millis(),
    }))?;
    if options.gate {
        (summary.gated_blocking, summary.gated_advisory) = apply_damage_gate(report);
    }
    Ok(summary)
}

/// `--damage-gate`: let each finding's damage category decide its gate. A
/// damaging category makes the finding blocking and `none` makes it advisory,
/// keeping the rule it was routed to; `unsure`, `error` and an unclassified
/// finding keep the gate they had. Returns how many findings it made blocking
/// and how many advisory.
///
/// Only the gate changes. The passes that remove a block — the baseline, the
/// counter-check, the test verification and the quorum — are checked before
/// the gate in [`ScoredFinding::blocks`], so a category never brings back a
/// finding one of them removed.
pub fn apply_damage_gate(report: &mut ScoredReport) -> (usize, usize) {
    let (mut blocking, mut advisory) = (0, 0);
    for finding in &mut report.findings {
        let Some(damage) = &finding.damage else {
            continue;
        };
        let disposition = if damage.damaging() {
            blocking += 1;
            Disposition::Blocking
        } else if damage.category == "none" {
            advisory += 1;
            Disposition::Advisory
        } else {
            continue;
        };
        finding.gate = Some(Gate {
            rule_id: finding.gate.take().and_then(|gate| gate.rule_id),
            disposition,
            damage: Some(damage.category.clone()),
        });
    }
    (blocking, advisory)
}

/// What the model answered, as the schema has it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct DamageAnswer {
    category: String,
    trigger: String,
    consequence: String,
    reason: String,
    #[serde(default)]
    evidence: Vec<Evidence>,
}

#[derive(Clone)]
struct DamageOutcome {
    answer: DamageAnswer,
    calls: usize,
    usage: Vec<Value>,
    from_cache: bool,
    /// No validated category: `answer.category` is `error`.
    failed: bool,
}

impl DamageOutcome {
    fn failure(reason: String, calls: usize, usage: Vec<Value>) -> Self {
        Self {
            answer: DamageAnswer {
                category: "error".into(),
                trigger: String::new(),
                consequence: String::new(),
                reason,
                evidence: Vec::new(),
            },
            calls,
            usage,
            from_cache: false,
            failed: true,
        }
    }
}

/// One bounded conversation per finding, on Thegan's loop, with the read-only
/// tools and `submit_damage`.
async fn classify_one(
    finding: &ScoredFinding,
    repo_root: &Path,
    provider: &dyn ReviewProvider,
    files: &[String],
    steps: usize,
) -> DamageOutcome {
    let contract = match crate::providers::damage_contract() {
        Ok(contract) => contract,
        Err(error) => {
            return DamageOutcome::failure(
                format!("damage contract is unavailable: {error:#}"),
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
        Arc::new(move |arguments: &Value| match parse_damage(arguments) {
            Ok(_) => Ok(
                "accepted: the category is recorded. Reply with one short line and stop."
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
        user_prompt: &damage_prompt(finding),
        root: Some(repo_root),
        files: Some(files),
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
            return DamageOutcome::failure(format!("damage call failed: {error}"), 0, Vec::new())
        }
    };

    let calls = turn
        .usage
        .first()
        .and_then(|usage| usage["calls"].as_u64())
        .unwrap_or(0) as usize;
    match turn.accepted {
        Some(arguments) => match parse_damage(&arguments) {
            Ok(answer) => DamageOutcome {
                answer,
                calls,
                usage: turn.usage,
                from_cache: false,
                failed: false,
            },
            Err(message) => DamageOutcome::failure(message, calls, turn.usage),
        },
        None => DamageOutcome::failure(
            turn.error
                .unwrap_or_else(|| format!("the model never called {}", contract.tool_name)),
            calls,
            turn.usage,
        ),
    }
}

/// Read a submitted category. `Err` means the answer is malformed and the
/// model gets another round. The quotes are not held to the source.
fn parse_damage(arguments: &Value) -> std::result::Result<DamageAnswer, String> {
    let errors = damage_schema_errors(arguments)
        .map_err(|error| format!("damage schema is unavailable: {error:#}"))?;
    if !errors.is_empty() {
        return Err(format!(
            "category does not match the schema: {}",
            errors.join("; ")
        ));
    }
    let answer: DamageAnswer = serde_json::from_value(arguments.clone())
        .map_err(|error| format!("answer is malformed: {error}"))?;
    if Damage::DAMAGING.contains(&answer.category.as_str())
        && (answer.trigger.trim().is_empty() || answer.consequence.trim().is_empty())
    {
        return Err(format!(
            "{} needs a trigger and a consequence, one sentence each",
            answer.category
        ));
    }
    Ok(answer)
}

fn damage_prompt(finding: &ScoredFinding) -> String {
    let mut prompt = String::from("Classify the damage of this finding.\n\n");
    prompt.push_str(&format!(
        "  path: {}:{}-{}\n",
        finding.path, finding.line_start, finding.line_end
    ));
    prompt.push_str(&format!("  message: {}\n", finding.message));
    if !finding.evidence.is_empty() {
        prompt.push_str("  evidence:\n");
        for item in &finding.evidence {
            prompt.push_str(&format!("    {}:{} {}\n", item.path, item.line, item.quote));
        }
    }
    prompt.push_str(
        "\nFollow the failure to where it ends before you decide: the caller, the exit status, \
         the file on disk, the loop. Name the trigger and the consequence in one sentence each.\n",
    );
    prompt
}

/// Content hash of the finding the classification was asked about.
fn finding_key(finding: &ScoredFinding) -> String {
    let canonical = json!({
        "path": finding.path,
        "line_start": finding.line_start,
        "line_end": finding.line_end,
        "message": finding.message,
        "evidence": finding.evidence,
    });
    crate::hash::sha256_hex(canonical.to_string().as_bytes())
}

fn cache_key(
    finding_key: &str,
    revision: &str,
    prompt_sha256: &str,
    schema_sha256: &str,
    model: &str,
) -> String {
    crate::hash::sha256_hex(
        format!(
            "errwise-damage-v1\u{0}{finding_key}\u{0}{revision}\u{0}{prompt_sha256}\u{0}{schema_sha256}\u{0}{model}"
        )
        .as_bytes(),
    )
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CacheEntry {
    key: String,
    answer: DamageAnswer,
    model: String,
    prompt_sha256: String,
    schema_sha256: String,
    source_revision: String,
}

/// A missing cache is an empty one; one that exists but cannot be read is an
/// error, not a reason to pay for every category again.
fn load_cache(path: &Path) -> Result<BTreeMap<String, CacheEntry>> {
    let mut cache = BTreeMap::new();
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(cache),
        Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ReviewInput;
    use crate::review::refute::tests::{refute_completion as completion, MockProvider};

    fn answer(category: &str) -> Value {
        json!({
            "category": category,
            "trigger": "fsync returns EIO",
            "consequence": "the original file is truncated",
            "reason": "the result of fsync is ignored before the rename",
            "evidence": [{"path": "payment.py", "line": 19, "quote": "pass"}]
        })
    }

    #[test]
    fn a_valid_answer_is_read() {
        let parsed = parse_damage(&answer("data_loss")).unwrap();
        assert_eq!(parsed.category, "data_loss");
        assert_eq!(parsed.evidence.len(), 1);
    }

    #[test]
    fn an_unknown_category_is_rejected() {
        let error = parse_damage(&answer("severe")).unwrap_err();
        assert!(error.contains("schema"), "{error}");
    }

    #[test]
    fn a_damaging_category_needs_a_trigger() {
        let mut value = answer("hang");
        value["trigger"] = json!("  ");
        let error = parse_damage(&value).unwrap_err();
        assert!(error.contains("trigger"), "{error}");
        // `none` may leave it empty: there is no trigger to name.
        let mut value = answer("none");
        value["trigger"] = json!("");
        assert!(parse_damage(&value).is_ok());
    }

    #[test]
    fn a_missing_field_is_rejected() {
        let mut value = answer("crash");
        value.as_object_mut().unwrap().remove("consequence");
        assert!(parse_damage(&value).is_err());
    }

    fn report() -> ScoredReport {
        let input: ReviewInput = serde_json::from_value(json!({"findings": [
            {
                "path": "payment.py", "line_start": 17, "line_end": 19,
                "evidence": [{"path": "payment.py", "line": 19, "quote": "pass"}],
                "message": "commit failure is swallowed", "suggestion": null, "confidence": 0.9
            },
            {
                "path": "payment.py", "line_start": 3, "line_end": 4,
                "evidence": [{"path": "payment.py", "line": 4, "quote": "pass"}],
                "message": "refuted already", "suggestion": null, "confidence": 0.5
            }
        ]}))
        .unwrap();
        let mut report = ScoredReport::unscored(&input.findings);
        report.findings[1].refutation = Some(crate::model::Refutation {
            verdict: "refuted".into(),
            reason: "handled by the caller".into(),
            evidence: Vec::new(),
            model: "m".into(),
            prompt_sha256: String::new(),
            schema_sha256: String::new(),
            usage: None,
        });
        report
    }

    fn repo() -> tempfile::TempDir {
        let repo = tempfile::tempdir().unwrap();
        std::fs::write(
            repo.path().join("payment.py"),
            include_str!("../../tests/fixtures/source/payment.py"),
        )
        .unwrap();
        repo
    }

    fn read_round() -> crate::providers::Completion {
        completion(
            "read",
            json!({"path": "payment.py", "offset": 1, "limit": 100000}),
        )
    }

    #[tokio::test]
    async fn off_leaves_the_findings_alone() {
        let provider = MockProvider::new(Vec::new());
        let mut report = report();
        let output = tempfile::tempdir().unwrap();
        let summary = classify_findings(
            &mut report,
            &DamageOptions::default(),
            repo().path(),
            &["payment.py".to_string()],
            "rev",
            false,
            &provider,
            output.path(),
        )
        .await
        .unwrap();
        assert!(summary.is_off());
        assert!(report
            .findings
            .iter()
            .all(|finding| finding.damage.is_none()));
    }

    /// The refuted finding is skipped, the other one gets its category, and a
    /// second run takes it from the cache without a model call.
    #[tokio::test]
    async fn a_category_is_recorded_and_cached() {
        let provider = MockProvider::new(vec![
            Ok(read_round()),
            Ok(completion("submit_damage", answer("silent_failure"))),
        ]);
        let mut report = report();
        let repo = repo();
        let output = tempfile::tempdir().unwrap();
        let options = DamageOptions {
            enabled: true,
            parallel: 1,
            ..DamageOptions::default()
        };
        let files = ["payment.py".to_string()];
        let summary = classify_findings(
            &mut report,
            &options,
            repo.path(),
            &files,
            "rev",
            false,
            &provider,
            output.path(),
        )
        .await
        .unwrap();
        assert_eq!(summary.candidates, 1);
        assert_eq!(summary.categories.get("silent_failure"), Some(&1));
        assert_eq!(summary.errors, 0);
        let damage = report.findings[0].damage.as_ref().unwrap();
        assert_eq!(damage.category, "silent_failure");
        assert_eq!(damage.trigger, "fsync returns EIO");
        assert!(report.findings[1].damage.is_none());
        // Recorded, never gating: the decision is the one the finding had.
        assert!(report.findings[0].blocks(false));

        let mut again = self::report();
        let cached = classify_findings(
            &mut again,
            &options,
            repo.path(),
            &files,
            "rev",
            false,
            &MockProvider::new(Vec::new()),
            output.path(),
        )
        .await
        .unwrap();
        assert_eq!(cached.cache_hits, 1);
        assert_eq!(cached.calls, 0);
        // The cached answer is the same; only the usage of the call is gone,
        // because no call was made.
        let cached_damage = again.findings[0].damage.as_ref().unwrap();
        let first = report.findings[0].damage.as_ref().unwrap();
        assert_eq!(cached_damage.category, first.category);
        assert_eq!(cached_damage.trigger, first.trigger);
        assert_eq!(cached_damage.consequence, first.consequence);
        assert!(cached_damage.usage.is_none());
    }

    #[tokio::test]
    async fn a_call_without_a_category_is_an_error() {
        let provider = MockProvider::new(vec![
            Err(crate::providers::ProviderError::request("upstream gone")),
            Err(crate::providers::ProviderError::request("upstream gone")),
        ]);
        let mut report = report();
        let output = tempfile::tempdir().unwrap();
        let summary = classify_findings(
            &mut report,
            &DamageOptions {
                enabled: true,
                ..DamageOptions::default()
            },
            repo().path(),
            &["payment.py".to_string()],
            "rev",
            false,
            &provider,
            output.path(),
        )
        .await
        .unwrap();
        assert_eq!(summary.errors, 1);
        assert_eq!(summary.categories.get("error"), Some(&1));
        assert_eq!(
            report.findings[0].damage.as_ref().unwrap().category,
            "error"
        );
    }

    /// One finding with the given damage category and gate.
    fn gated(category: Option<&str>, gate: Option<Gate>) -> ScoredReport {
        let input: ReviewInput = serde_json::from_value(json!({"findings": [{
            "path": "payment.py", "line_start": 17, "line_end": 19,
            "evidence": [{"path": "payment.py", "line": 19, "quote": "pass"}],
            "message": "commit failure is swallowed", "suggestion": null, "confidence": 0.9
        }]}))
        .unwrap();
        let mut report = ScoredReport::unscored(&input.findings);
        report.findings[0].gate = gate;
        report.findings[0].damage = category.map(|category| Damage {
            category: category.into(),
            trigger: "disk full".into(),
            consequence: "the payment is lost".into(),
            reason: "the commit error is swallowed".into(),
            evidence: Vec::new(),
            model: "m".into(),
            prompt_sha256: String::new(),
            schema_sha256: String::new(),
            usage: None,
        });
        report
    }

    fn rule_gate(rule: Option<&str>, disposition: Disposition) -> Option<Gate> {
        Some(Gate {
            rule_id: rule.map(Into::into),
            disposition,
            damage: None,
        })
    }

    #[test]
    fn a_damaging_category_blocks_under_the_advisory_default() {
        for category in Damage::DAMAGING {
            let mut report = gated(Some(category), Gate::without_rules(Disposition::Advisory));
            assert!(
                !report.blocks(false),
                "{category}: advisory before the gate"
            );
            assert_eq!(apply_damage_gate(&mut report), (1, 0));
            assert!(report.blocks(false), "{category}");
            let gate = report.findings[0].gate.as_ref().unwrap();
            assert_eq!(gate.damage.as_deref(), Some(category));
        }
    }

    #[test]
    fn a_damaging_category_overrides_an_advisory_rule_and_keeps_its_id() {
        let mut report = gated(
            Some("data_loss"),
            rule_gate(Some("R2"), Disposition::Advisory),
        );
        apply_damage_gate(&mut report);
        let gate = report.findings[0].gate.as_ref().unwrap();
        assert_eq!(gate.disposition, Disposition::Blocking);
        assert_eq!(gate.rule_id.as_deref(), Some("R2"));
        assert!(report.blocks(false));
    }

    #[test]
    fn no_damage_makes_a_finding_advisory_under_the_blocking_default() {
        // No rule file and the blocking default: no gate, and the finding blocks.
        let mut report = gated(Some("none"), None);
        assert!(report.blocks(false));
        assert_eq!(apply_damage_gate(&mut report), (0, 1));
        assert!(!report.blocks(false));
        // A blocking rule is overridden too.
        let mut report = gated(Some("none"), rule_gate(Some("R1"), Disposition::Blocking));
        apply_damage_gate(&mut report);
        assert!(!report.blocks(false));
        assert_eq!(
            report.findings[0].gate.as_ref().unwrap().damage.as_deref(),
            Some("none")
        );
    }

    #[test]
    fn an_undecided_or_missing_category_keeps_its_gate() {
        for category in [Some("unsure"), Some("error"), None] {
            for gate in [
                None,
                Gate::without_rules(Disposition::Advisory),
                rule_gate(Some("R1"), Disposition::Blocking),
            ] {
                let mut report = gated(category, gate.clone());
                assert_eq!(apply_damage_gate(&mut report), (0, 0));
                assert_eq!(report.findings[0].gate, gate, "{category:?}");
            }
        }
    }

    #[test]
    fn a_damaging_category_never_brings_back_a_removed_block() {
        let refutation = |verdict: &str| crate::model::Refutation {
            verdict: verdict.into(),
            reason: "r".into(),
            evidence: Vec::new(),
            model: "m".into(),
            prompt_sha256: String::new(),
            schema_sha256: String::new(),
            usage: None,
        };
        for verdict in ["refuted", "unsure"] {
            let mut report = gated(
                Some("data_loss"),
                Gate::without_rules(Disposition::Advisory),
            );
            report.findings[0].refutation = Some(refutation(verdict));
            apply_damage_gate(&mut report);
            assert!(!report.blocks(false), "{verdict}");
        }
        // Below its quorum.
        let mut report = gated(Some("crash"), None);
        report.findings[0].agreement = Some(crate::model::Agreement {
            runs_seen: 1,
            runs_total: 3,
            required: 2,
            quorum: false,
            advisory: true,
        });
        apply_damage_gate(&mut report);
        assert!(!report.blocks(false));
        // Known to the baseline, in a baseline-aware run.
        let mut report = gated(Some("hang"), None);
        report.findings[0].baseline_status = crate::model::BaselineStatus::Known;
        apply_damage_gate(&mut report);
        assert!(!report.blocks(true));
        assert!(report.blocks(false));
    }

    /// The pass applies the gate when the run asks for it: the classified
    /// finding of an advisory run blocks, and the summary counts it.
    #[tokio::test]
    async fn the_pass_applies_the_gate_when_asked() {
        let provider = MockProvider::new(vec![
            Ok(read_round()),
            Ok(completion("submit_damage", answer("silent_failure"))),
        ]);
        let mut report = report();
        for finding in &mut report.findings {
            finding.gate = Gate::without_rules(Disposition::Advisory);
        }
        assert!(!report.blocks(false));
        let output = tempfile::tempdir().unwrap();
        let summary = classify_findings(
            &mut report,
            &DamageOptions {
                enabled: true,
                gate: true,
                parallel: 1,
                ..DamageOptions::default()
            },
            repo().path(),
            &["payment.py".to_string()],
            "rev",
            false,
            &provider,
            output.path(),
        )
        .await
        .unwrap();
        assert_eq!((summary.gated_blocking, summary.gated_advisory), (1, 0));
        assert!(report.findings[0].blocks(false));
        // The refuted finding was not classified and stays as it was.
        assert!(report.findings[1].damage.is_none());
        assert!(!report.findings[1].blocks(false));
        assert!(report.blocks(false));
    }
}
