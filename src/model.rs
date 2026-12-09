use std::fmt;

use clap::ValueEnum;
use serde::{Deserialize, Serialize};

use crate::rules::Disposition;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum PatternId {
    EH01,
    EH02,
    EH03,
    EH04,
    EH05,
    EH06,
    EH07,
    EH08,
    EH09,
    EH10,
    EH11,
    EH12,
    RE13,
    RE14,
    RE15,
    RE16,
}

impl PatternId {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::EH01 => "EH01",
            Self::EH02 => "EH02",
            Self::EH03 => "EH03",
            Self::EH04 => "EH04",
            Self::EH05 => "EH05",
            Self::EH06 => "EH06",
            Self::EH07 => "EH07",
            Self::EH08 => "EH08",
            Self::EH09 => "EH09",
            Self::EH10 => "EH10",
            Self::EH11 => "EH11",
            Self::EH12 => "EH12",
            Self::RE13 => "RE13",
            Self::RE14 => "RE14",
            Self::RE15 => "RE15",
            Self::RE16 => "RE16",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::EH01 => "Ignored error result",
            Self::EH02 => "Swallowed error",
            Self::EH03 => "Silent wrong default",
            Self::EH04 => "Destructive wrapping",
            Self::EH05 => "Generic catch or overbroad type",
            Self::EH06 => "Missing expected handler",
            Self::EH07 => "Panic on recoverable path",
            Self::EH08 => "Partial write",
            Self::EH09 => "Retry misuse",
            Self::EH10 => "Log-and-continue",
            Self::EH11 => "Missing cleanup",
            Self::EH12 => "Error erasure or lost context",
            Self::RE13 => "Non-idempotent retry",
            Self::RE14 => "Missing timeout or I/O bound",
            Self::RE15 => "Unbounded retry or resource growth",
            Self::RE16 => "Uncoordinated concurrent access",
        }
    }
}

impl fmt::Display for PatternId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Evidence {
    pub path: String,
    pub line: usize,
    pub quote: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Finding {
    /// The legacy pattern this finding used to be classified as.
    ///
    /// `pattern_id` is no longer part of the submission, so a run has one only
    /// when the finding was re-read from an older artefact. Nothing decides on
    /// it: it is kept so old files still parse, and it never reaches a new run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pattern_id: Option<PatternId>,
    /// The rule this finding belongs to, when the run applies a rule file.
    ///
    /// The model picks the id from the file. It is not a priority and not a
    /// severity: it names which rule the finding is an instance of, and that
    /// rule's own disposition is what decides whether the finding blocks.
    ///
    /// Always serialized, as `null` when there is none: the submission schema is
    /// sent to the model as a strict tool contract, which requires every
    /// property to be present, so a payload that omitted it would be rejected by
    /// the provider before this code ever saw it.
    #[serde(default)]
    pub rule_id: Option<String>,
    pub path: String,
    pub line_start: usize,
    pub line_end: usize,
    pub evidence: Vec<Evidence>,
    pub message: String,
    pub suggestion: Option<String>,
    pub confidence: f64,
}

impl Finding {
    pub fn fingerprint(&self) -> String {
        match self.pattern_id {
            Some(pattern) => format!(
                "{}:{}:{}-{}",
                self.path, pattern, self.line_start, self.line_end
            ),
            None => format!("{}:{}-{}", self.path, self.line_start, self.line_end),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewInput {
    pub findings: Vec<Finding>,
}

/// How many of the independent runs reported a finding, and whether that is
/// enough to let it block.
///
/// Set only in multi-run reviews. `None` means a single run or a re-scoring
/// pass, where the agreement question does not arise and a finding blocks on
/// its priority alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Agreement {
    /// Completed runs that reported this finding, directly or through an
    /// adjudicated pair the dedup could not merge.
    pub runs_seen: usize,
    /// Completed runs, the denominator of the quorum.
    pub runs_total: usize,
    /// `runs_total / 2 + 1`: the smallest `runs_seen` that blocks.
    pub required: usize,
    /// `runs_seen * 2 > runs_total`, a strict majority.
    pub quorum: bool,
    /// The priority is in `fail_on` but the quorum is not met. The finding is
    /// reported, keeps its priority, and does not block.
    pub advisory: bool,
}

/// The adversarial counter-check of one blocking finding.
///
/// The priority gate and the agreement gate can block a finding; this is a
/// third, evidence-bound gate that can only ever *remove* a block. A `refuted`
/// verdict is a claim about the code, so it carries the evidence it rests on and
/// is validated against the source before it is accepted.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Refutation {
    /// `refuted`, `stands` or `unsure`.
    pub verdict: String,
    pub reason: String,
    /// The source lines the refutation rests on. Empty for `stands`/`unsure`.
    pub evidence: Vec<Evidence>,
    pub model: String,
    pub prompt_sha256: String,
    pub schema_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<serde_json::Value>,
}

impl Refutation {
    pub fn refuted(&self) -> bool {
        self.verdict == "refuted"
    }
}

/// The gate decision of one finding, when the run applied a rule file.
///
/// Two things decide it, and both are written down: the rule's own disposition,
/// authored in the file, and whether the rule's literal idiom occurs on the
/// lines the finding points at. A finding the rules did not route decides
/// nothing — it is reported and it does not block.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Gate {
    /// The rule the finding was routed to. `None` when it named none, or named
    /// one the file does not contain.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_id: Option<String>,
    pub disposition: Disposition,
    pub anchor: Anchor,
}

impl Gate {
    /// Whether this finding stops the gate. The literal anchor is not optional:
    /// a blocking rule whose idiom is not on those lines does not block, because
    /// nothing but the model's own labelling would support it.
    pub fn blocks(&self) -> bool {
        self.disposition == Disposition::Blocking && self.anchor.matched
    }
}

/// Where a rule's idiom occurs on the lines a finding points at.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Anchor {
    /// The hint that matched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    /// The line it was found on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<usize>,
    pub matched: bool,
    /// Why it did not match. Recorded because "does not block" is a decision a
    /// reader has to be able to check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScoredFinding {
    pub fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pattern_id: Option<PatternId>,
    pub path: String,
    pub line_start: usize,
    pub line_end: usize,
    #[serde(default = "default_new")]
    pub baseline_status: BaselineStatus,
    /// The rule the finding claimed, when the run applied a rule file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_id: Option<String>,
    /// The gate decision, when the run applied a rule file. `None` means the run
    /// had no rules, so nothing it found can block.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gate: Option<Gate>,
    pub message: String,
    pub suggestion: Option<String>,
    pub evidence: Vec<Evidence>,
    pub confidence: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agreement: Option<Agreement>,
    /// Set only when the refutation pass ran on this finding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refutation: Option<Refutation>,
}

impl ScoredFinding {
    /// A finding as it was reported. The facts ride along because the model
    /// supplied them; the gate is attached later by a run that applies rules.
    pub fn unscored(finding: &Finding) -> Self {
        Self {
            fingerprint: finding.fingerprint(),
            pattern_id: finding.pattern_id,
            path: finding.path.clone(),
            line_start: finding.line_start,
            line_end: finding.line_end,
            baseline_status: BaselineStatus::New,
            rule_id: finding.rule_id.clone(),
            gate: None,
            message: finding.message.clone(),
            suggestion: finding.suggestion.clone(),
            evidence: finding.evidence.clone(),
            confidence: finding.confidence,
            agreement: None,
            refutation: None,
        }
    }

    /// Whether this single finding blocks. Only a rule decides: a finding the
    /// rules did not route — no rule file, or no rule claimed — does not block.
    /// A refuted finding, or one below its agreement quorum, does not block
    /// either. `baseline_aware` keeps a finding the baseline already knows from
    /// blocking.
    pub fn blocks(&self, baseline_aware: bool) -> bool {
        if baseline_aware
            && !matches!(
                self.baseline_status,
                BaselineStatus::New | BaselineStatus::Changed
            )
        {
            return false;
        }
        if self
            .refutation
            .as_ref()
            .is_some_and(|refutation| refutation.refuted())
        {
            return false;
        }
        if !self.agreement.as_ref().is_none_or(|a| a.quorum) {
            return false;
        }
        match &self.gate {
            // The run applies a rule file, so the rules decide: the disposition
            // authored in the file and the literal anchor.
            Some(gate) => gate.blocks(),
            // No rule file: nothing routes the finding, so nothing blocks.
            None => false,
        }
    }
}

fn default_new() -> BaselineStatus {
    BaselineStatus::New
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BaselineStatus {
    New,
    Known,
    Changed,
    Accepted,
    FalsePositive,
}

impl BaselineStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::New => "new",
            Self::Known => "known",
            Self::Changed => "changed",
            Self::Accepted => "accepted",
            Self::FalsePositive => "false_positive",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScoredReport {
    pub findings: Vec<ScoredFinding>,
}

impl ScoredReport {
    /// A report carrying the findings as they were reported. Findings are
    /// ordered by position, the way a reader expects.
    pub fn unscored(findings: &[Finding]) -> Self {
        let mut findings: Vec<ScoredFinding> =
            findings.iter().map(ScoredFinding::unscored).collect();
        findings.sort_by(|a, b| {
            (&a.path, a.line_start, a.line_end).cmp(&(&b.path, b.line_start, b.line_end))
        });
        Self { findings }
    }

    pub fn blocks(&self, baseline_aware: bool) -> bool {
        self.findings
            .iter()
            .any(|finding| finding.blocks(baseline_aware))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ProviderKind {
    Openai,
    Openrouter,
}

impl ProviderKind {
    pub fn default_endpoint(self) -> &'static str {
        match self {
            Self::Openai => "https://api.openai.com/v1/chat/completions",
            Self::Openrouter => "https://openrouter.ai/api/v1/chat/completions",
        }
    }

    pub fn api_key_env(self) -> &'static str {
        match self {
            Self::Openai => "OPENAI_API_KEY",
            Self::Openrouter => "OPENROUTER_API_KEY",
        }
    }

    /// Endpoint override for this provider only. Takes precedence over the
    /// generic override in `providers::ENDPOINT_ENV`.
    pub fn endpoint_env(self) -> &'static str {
        match self {
            Self::Openai => "ERRWISE_ENDPOINT_OPENAI",
            Self::Openrouter => "ERRWISE_ENDPOINT_OPENROUTER",
        }
    }

    /// Extra request headers for this provider only. Takes precedence over the
    /// generic variable in `providers::HEADERS_ENV` for the same header name.
    pub fn headers_env(self) -> &'static str {
        match self {
            Self::Openai => "ERRWISE_HEADERS_OPENAI",
            Self::Openrouter => "ERRWISE_HEADERS_OPENROUTER",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Openai => "openai",
            Self::Openrouter => "openrouter",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn finding() -> Finding {
        serde_json::from_value(serde_json::json!({
            "pattern_id": "EH02",
            "rule_id": null,
            "path": "payment.py",
            "line_start": 17,
            "line_end": 19,
                        "evidence": [{"path": "payment.py", "line": 19, "quote": "pass"}],
            "message": "commit failure is swallowed",
            "suggestion": null,
            "confidence": 0.9
        }))
        .unwrap()
    }

    /// The exploration's finding: carried as reported, with nothing that could
    /// later be read as a verdict.
    #[test]
    fn an_unscored_finding_carries_no_verdict() {
        let report = ScoredReport::unscored(&[finding()]);
        let scored = &report.findings[0];
        // No rule routes it, so it can never gate.
        assert!(scored.gate.is_none());
        assert!(!scored.blocks(false));
        // And the record is free of the words a verdict would be read from.
        let json = serde_json::to_string(scored).unwrap();
        for banned in ["priority", "matched_rule", "reason", "facts"] {
            assert!(!json.contains(banned), "{banned} leaked into {json}");
        }
        // What was reported rides along untouched.
        assert_eq!(scored.message, "commit failure is swallowed");
        assert_eq!(scored.evidence.len(), 1);
    }
}
