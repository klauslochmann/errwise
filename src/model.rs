use std::fmt;

use clap::ValueEnum;
use serde::{Deserialize, Serialize};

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
    /// rule's damage category is what can make the finding block.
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
    /// Path and line range. The legacy `pattern_id` is not part of it: it is
    /// inert, and including it gave the same finding one fingerprint when read
    /// from an old artefact and another when a new run produced it.
    pub fn fingerprint(&self) -> String {
        format!("{}:{}-{}", self.path, self.line_start, self.line_end)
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
/// its rule alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Agreement {
    /// Completed runs that reported this finding, directly or through an
    /// adjudicated pair the dedup could not merge.
    pub runs_seen: usize,
    /// Completed runs, the denominator of the quorum.
    pub runs_total: usize,
    /// The smallest `runs_seen` that blocks: `runs_total / 2 + 1` for a
    /// strict majority, `1` with `--agreement any`.
    pub required: usize,
    /// `runs_seen >= required`.
    pub quorum: bool,
    /// The priority is in `fail_on` but the quorum is not met. The finding is
    /// reported, keeps its priority, and does not block.
    pub advisory: bool,
}

/// The adversarial counter-check of one finding.
///
/// The rule gate and the agreement gate can block a finding; this is a third,
/// evidence-bound gate that can only ever *remove* a block. A `refuted`
/// verdict is a claim about the code, made after the check read it; the quoted
/// lines it offers ride along in the record but are not held to the source.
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

/// The damage a finding does in normal use, as the damage pass classified
/// it: one of a few fixed categories, with the trigger and the consequence the
/// classification named.
///
/// A damaging category makes a finding that is still believed block (see
/// [`ScoredFinding::blocks`]); `none`, `unsure` and `error` do not. The quotes in
/// `evidence` are recorded as given and not checked against the source.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Damage {
    /// `data_loss`, `data_corruption`, `hang`, `crash`, `silent_failure`,
    /// `none`, `unsure`, or `error` when the pass produced no category at all.
    pub category: String,
    pub trigger: String,
    /// What has to happen for the defect to fire: one of
    /// [`Damage::TRIGGER_CLASSES`]. `None` in a classification written before
    /// errwise 0.10, which had no trigger classes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger_class: Option<String>,
    /// Whether the trigger class may block for this finding's file: the
    /// defaults of [`Damage::blocks_by_default`], plus what the rule files
    /// governing the file add. A damaging category with a trigger that may
    /// not block does not block. True in a classification without a class.
    #[serde(default = "yes")]
    pub trigger_blocks: bool,
    pub consequence: String,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<Evidence>,
    pub model: String,
    pub prompt_sha256: String,
    pub schema_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<serde_json::Value>,
}

impl Damage {
    /// The categories that name real damage, in the order of precedence the
    /// prompt gives. A report lists findings in this order.
    pub const DAMAGING: [&'static str; 5] = [
        "data_corruption",
        "data_loss",
        "crash",
        "hang",
        "silent_failure",
    ];

    /// The categories that name no damage: nothing happens, the call could
    /// not decide, or the call failed.
    pub const HARMLESS: [&'static str; 3] = ["none", "unsure", "error"];

    /// What has to happen for a defect to fire, as the damage pass classifies
    /// it, in the order the prompt ranks them: the most ordinary first.
    pub const TRIGGER_CLASSES: [&'static str; 5] = [
        "normal_use",
        "environment_fault",
        "dependency_outage",
        "misconfiguration",
        "contrived",
    ];

    /// The trigger classes that may block without a rule file adding more.
    pub const DEFAULT_BLOCKING_TRIGGERS: [&'static str; 1] = ["normal_use"];

    /// The categories a `misconfiguration` trigger blocks with by default:
    /// an invalid setting that leaves a wrong result or wrong data and reports
    /// nothing, so the operator cannot notice. A crash or a hang on a bad
    /// setting shows itself and does not block.
    pub const MISCONFIGURATION_BLOCKING: [&'static str; 3] =
        ["data_corruption", "data_loss", "silent_failure"];

    /// Whether `category` with trigger `class` may block without a rule file:
    /// a class of [`Self::DEFAULT_BLOCKING_TRIGGERS`], or `misconfiguration`
    /// with a category of [`Self::MISCONFIGURATION_BLOCKING`].
    pub fn blocks_by_default(category: &str, class: &str) -> bool {
        Self::DEFAULT_BLOCKING_TRIGGERS.contains(&class)
            || (class == "misconfiguration" && Self::MISCONFIGURATION_BLOCKING.contains(&category))
    }

    /// Whether the category names real damage: a built-in one of
    /// [`Self::DAMAGING`], or one a rule file added. The damage pass only
    /// accepts a category its schema offers, so anything not harmless is
    /// damage.
    pub fn damaging(&self) -> bool {
        is_damaging(&self.category)
    }

    /// Whether this classification makes the finding block: a damaging
    /// category with a trigger class that may block for the finding's file.
    pub fn blocks(&self) -> bool {
        self.damaging() && self.trigger_blocks
    }

    /// Damage that does not block only because of its trigger class.
    pub fn held_by_trigger(&self) -> bool {
        self.damaging() && !self.trigger_blocks
    }
}

fn yes() -> bool {
    true
}

/// Whether a damage category names real damage. See [`Damage::damaging`].
pub fn is_damaging(category: &str) -> bool {
    !category.trim().is_empty() && !Damage::HARMLESS.contains(&category)
}

/// The outcome of `--verify-with-tests` on one finding: the model wrote a test
/// that tries to reproduce the defect, and errwise ran its command once more
/// before it accepted the verdict.
///
/// One verdict changes the finding: `not_reproduced` — a test drove the
/// reported path and the code behaved correctly — makes it a likely false
/// positive, like a refutation, and so removes its block. `reproduced` adds
/// nothing a finding does not already have: a verification, like the
/// counter-check, can only ever remove a block. `inconclusive` and `error`
/// leave the finding as it was: no test is no evidence either way.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Verification {
    /// `reproduced`, `not_reproduced`, `inconclusive`, or `error` when the pass
    /// produced no verdict at all.
    pub verdict: String,
    pub reason: String,
    /// The scratch directory the test lives in, as errwise created it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub directory: String,
    /// The test files, relative to `directory`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub test_files: Vec<String>,
    /// The command that runs the test, from `directory`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub command: String,
    /// The exit status of errwise's own run of `command`. A test exits
    /// non-zero while the defect is present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// The tail of that run's output.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub output: String,
    /// `--integrate-tests`: the patch that adds the test to the project's
    /// suite, applicable with `git apply`.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub patch: String,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<serde_json::Value>,
}

impl Verification {
    pub fn reproduced(&self) -> bool {
        self.verdict == "reproduced"
    }

    /// A test drove the reported path and the code behaved correctly.
    pub fn not_reproduced(&self) -> bool {
        self.verdict == "not_reproduced"
    }
}

impl Refutation {
    pub fn refuted(&self) -> bool {
        self.verdict == "refuted"
    }

    /// The counter-check ran and could not settle it. A finding nobody could
    /// settle is reported, and it does not stop a build.
    pub fn unsure(&self) -> bool {
        self.verdict == "unsure"
    }
}

/// The rule side of the gate decision, when the run applied a rule file.
///
/// A rule does not say "blocking" or "advisory". It names the damage its
/// findings do, and a finding blocks when that damage is real — or when the
/// damage pass finds real damage of its own. A rule can only raise a finding to
/// blocking; it can never lower one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Gate {
    /// The rule the finding was routed to. `None` when it named none, named one
    /// the file does not contain, or sits outside the file's `applies_to`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_id: Option<String>,
    /// The damage category the rule names: one of [`Damage::DAMAGING`] or of
    /// the rule file's own. `None` when the finding was not routed, or its
    /// rule names no category: the damage pass alone then decides.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub damage: Option<String>,
}

impl Gate {
    /// Whether the rule alone makes the finding blocking. The rule file was
    /// checked when it was loaded, so any category it names is damage.
    pub fn blocks(&self) -> bool {
        self.damage.is_some()
    }
}

/// What a finding turned out to be once the gate and the counter-check have had
/// their say.
///
/// Three outcomes, not two. "The defect is not there" and "the defect is there
/// but not worth stopping a build over" are different claims, and a reader who
/// sees them folded into one "not blocking" cannot tell which one they are
/// looking at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Category {
    /// The counter-check refuted it: probably not a defect.
    LikelyFalsePositive,
    /// Reported, but not worth a gate: the counter-check could not settle it,
    /// the baseline already knows it, too few runs agreed, or neither its rule
    /// nor the damage pass named real damage.
    NonBlocking,
    /// It stops the gate.
    Blocking,
}

impl Category {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LikelyFalsePositive => "likely_false_positive",
            Self::NonBlocking => "non_blocking",
            Self::Blocking => "blocking",
        }
    }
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
    /// The rule side of the gate, when the run applied a rule file. `None` means
    /// the run had no rules, and the damage pass alone decides.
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
    /// Set only when `--verify-with-tests` ran on this finding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification: Option<Verification>,
    /// The damage the finding does in normal use. Every review classifies the
    /// findings that are still candidates to block; `None` for a finding that
    /// was already out, or a report written before the pass existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub damage: Option<Damage>,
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
            verification: None,
            damage: None,
        }
    }

    /// Whether this finding is still a candidate to block once every check
    /// that is not about damage has had its say. Damage is then what decides
    /// ([`Self::blocks`]); the damage pass classifies exactly these findings.
    ///
    /// A finding drops out when a test could not reproduce it, the
    /// counter-check refuted it or could not settle it, too few runs agreed on
    /// it, or — with `baseline_aware` — the baseline already knows it.
    pub fn may_block(&self, baseline_aware: bool) -> bool {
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
            .is_some_and(|refutation| refutation.refuted() || refutation.unsure())
        {
            return false;
        }
        if self
            .verification
            .as_ref()
            .is_some_and(Verification::not_reproduced)
        {
            return false;
        }
        self.agreement.as_ref().is_none_or(|a| a.quorum)
    }

    /// Whether the rule the finding names, or the damage pass, says the finding
    /// does real damage. `none`, `unsure` and `error` are not damage, and
    /// neither is damage whose trigger class may not block for this file. A
    /// rule's category blocks whatever the trigger: the rule only raises.
    pub fn damaging(&self) -> bool {
        self.gate.as_ref().is_some_and(Gate::blocks)
            || self.damage.as_ref().is_some_and(Damage::blocks)
    }

    /// Whether the finding's rule names damage while the damage pass, reading
    /// the finding itself, found none. The finding still blocks — a rule
    /// only raises — but the two disagree, which usually means the finding
    /// was filed under a rule it is not an instance of.
    pub fn rule_disputed(&self) -> bool {
        self.gate.as_ref().is_some_and(Gate::blocks)
            && self
                .damage
                .as_ref()
                .is_some_and(|damage| damage.category == "none")
    }

    /// Whether this single finding blocks: it is still a candidate
    /// ([`Self::may_block`]) and its rule or the damage pass names real damage.
    pub fn blocks(&self, baseline_aware: bool) -> bool {
        self.may_block(baseline_aware) && self.damaging()
    }

    /// Which of the three categories this finding falls in. In order:
    ///
    /// 1. a test could not reproduce it: likely false positive;
    /// 2. the counter-check refuted it: likely false positive;
    /// 3. the counter-check could not settle it, the baseline knows it
    ///    (`baseline_aware`), or too few runs agreed: non-blocking;
    /// 4. its rule names a damage category: blocking;
    /// 5. the damage pass found real damage with a trigger class that may
    ///    block for the file: blocking;
    /// 6. otherwise: non-blocking.
    ///
    /// Blocking is exactly [`Self::blocks`], so the report and the exit code
    /// can never disagree.
    pub fn category(&self, baseline_aware: bool) -> Category {
        if self
            .verification
            .as_ref()
            .is_some_and(Verification::not_reproduced)
            || self.refutation.as_ref().is_some_and(Refutation::refuted)
        {
            return Category::LikelyFalsePositive;
        }
        if self.blocks(baseline_aware) {
            Category::Blocking
        } else {
            Category::NonBlocking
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
    /// No longer assigned: a reworded message at a known site is `Known`. Kept
    /// so baselines and reports written by older versions still parse.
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
    Anthropic,
    Google,
}

impl ProviderKind {
    pub fn default_endpoint(self) -> &'static str {
        match self {
            Self::Openai => "https://api.openai.com/v1/chat/completions",
            Self::Openrouter => "https://openrouter.ai/api/v1/chat/completions",
            Self::Anthropic => "https://api.anthropic.com/v1/messages",
            // Thegan appends `/<model>:streamGenerateContent` to this base.
            Self::Google => "https://generativelanguage.googleapis.com/v1beta/models",
        }
    }

    pub fn api_key_env(self) -> &'static str {
        match self {
            Self::Openai => "OPENAI_API_KEY",
            Self::Openrouter => "OPENROUTER_API_KEY",
            Self::Anthropic => "ANTHROPIC_API_KEY",
            Self::Google => "GEMINI_API_KEY",
        }
    }

    /// Every variable the key may be read from, in order: the one
    /// [`Self::api_key_env`] names first. Google's own tools use either name.
    pub fn api_key_envs(self) -> &'static [&'static str] {
        match self {
            Self::Google => &["GEMINI_API_KEY", "GOOGLE_API_KEY"],
            Self::Openai => &["OPENAI_API_KEY"],
            Self::Openrouter => &["OPENROUTER_API_KEY"],
            Self::Anthropic => &["ANTHROPIC_API_KEY"],
        }
    }

    /// Endpoint override for this provider only. Takes precedence over the
    /// generic override in `providers::ENDPOINT_ENV`.
    pub fn endpoint_env(self) -> &'static str {
        match self {
            Self::Openai => "ERRWISE_ENDPOINT_OPENAI",
            Self::Openrouter => "ERRWISE_ENDPOINT_OPENROUTER",
            Self::Anthropic => "ERRWISE_ENDPOINT_ANTHROPIC",
            Self::Google => "ERRWISE_ENDPOINT_GOOGLE",
        }
    }

    /// Extra request headers for this provider only. Takes precedence over the
    /// generic variable in `providers::HEADERS_ENV` for the same header name.
    pub fn headers_env(self) -> &'static str {
        match self {
            Self::Openai => "ERRWISE_HEADERS_OPENAI",
            Self::Openrouter => "ERRWISE_HEADERS_OPENROUTER",
            Self::Anthropic => "ERRWISE_HEADERS_ANTHROPIC",
            Self::Google => "ERRWISE_HEADERS_GOOGLE",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Openai => "openai",
            Self::Openrouter => "openrouter",
            Self::Anthropic => "anthropic",
            Self::Google => "google",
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

    fn damage(category: &str) -> Damage {
        Damage {
            category: category.into(),
            trigger: String::new(),
            trigger_class: Some("normal_use".into()),
            trigger_blocks: true,
            consequence: String::new(),
            reason: String::new(),
            evidence: Vec::new(),
            model: "m".into(),
            prompt_sha256: "p".into(),
            schema_sha256: "s".into(),
            usage: None,
        }
    }

    /// A bad setting blocks by default only where nobody can notice it: a
    /// wrong result or wrong data, not a crash or a hang that shows itself.
    #[test]
    fn a_misconfiguration_blocks_by_default_only_when_it_stays_unnoticed() {
        for category in ["silent_failure", "data_loss", "data_corruption"] {
            assert!(Damage::blocks_by_default(category, "misconfiguration"));
        }
        for category in ["crash", "hang", "none"] {
            assert!(!Damage::blocks_by_default(category, "misconfiguration"));
        }
        assert!(Damage::blocks_by_default("crash", "normal_use"));
        assert!(!Damage::blocks_by_default(
            "silent_failure",
            "environment_fault"
        ));
        assert!(!Damage::blocks_by_default("silent_failure", "contrived"));
    }

    /// A finding nothing routed and nothing classified: no damage named, so it
    /// does not block. The record still carries no words a verdict would be
    /// read from.
    #[test]
    fn an_unscored_finding_does_not_block_and_carries_no_verdict() {
        let report = ScoredReport::unscored(&[finding()]);
        let scored = &report.findings[0];
        assert!(scored.gate.is_none());
        assert!(scored.may_block(false));
        assert!(!scored.blocks(false));
        assert_eq!(scored.category(false), Category::NonBlocking);
        let json = serde_json::to_string(scored).unwrap();
        for banned in ["priority", "matched_rule", "reason", "anchor", "facts"] {
            assert!(!json.contains(banned), "{banned} leaked into {json}");
        }
        assert_eq!(scored.message, "commit failure is swallowed");
        assert_eq!(scored.evidence.len(), 1);
    }

    /// A finding routed to a rule that names `data_loss`.
    fn blocking_finding() -> ScoredFinding {
        let mut scored = ScoredReport::unscored(&[finding()]).findings.remove(0);
        scored.gate = Some(Gate {
            rule_id: Some("er-r01".into()),
            damage: Some("data_loss".into()),
        });
        scored
    }

    #[test]
    fn the_damage_pass_alone_can_make_a_finding_block() {
        for category in Damage::DAMAGING {
            let mut scored = ScoredReport::unscored(&[finding()]).findings.remove(0);
            scored.damage = Some(damage(category));
            assert!(scored.blocks(false), "{category}");
            assert_eq!(scored.category(false), Category::Blocking);
        }
        for category in ["none", "unsure", "error"] {
            let mut scored = ScoredReport::unscored(&[finding()]).findings.remove(0);
            scored.damage = Some(damage(category));
            assert!(!scored.blocks(false), "{category}");
            assert_eq!(scored.category(false), Category::NonBlocking);
        }
    }

    /// Damaging categories block only with a trigger class that may block;
    /// a rule's category blocks whatever the trigger.
    #[test]
    fn a_trigger_class_that_may_not_block_holds_the_damage_back() {
        let mut scored = ScoredReport::unscored(&[finding()]).findings.remove(0);
        let mut held = damage("crash");
        held.trigger_class = Some("environment_fault".into());
        held.trigger_blocks = false;
        assert!(held.damaging());
        assert!(held.held_by_trigger());
        scored.damage = Some(held.clone());
        assert!(!scored.blocks(false));
        assert_eq!(scored.category(false), Category::NonBlocking);

        let mut ruled = blocking_finding();
        ruled.damage = Some(held);
        assert!(ruled.blocks(false));

        // `none` is not held by its trigger: there is no damage to hold.
        let mut harmless = damage("none");
        harmless.trigger_blocks = false;
        assert!(!harmless.held_by_trigger());
    }

    /// A classification written before trigger classes still reads, and its
    /// damage blocks as it did.
    #[test]
    fn an_old_classification_without_a_trigger_class_still_blocks() {
        let old: Damage = serde_json::from_value(serde_json::json!({
            "category": "data_loss", "trigger": "t", "consequence": "c", "reason": "r",
            "model": "m", "prompt_sha256": "p", "schema_sha256": "s"
        }))
        .unwrap();
        assert_eq!(old.trigger_class, None);
        assert!(old.trigger_blocks);
        assert!(old.blocks());
    }

    /// A rule only raises: its category blocks even when the damage pass says
    /// `none`, and a rule that names no category leaves it to the damage pass.
    #[test]
    fn a_rule_category_raises_and_never_lowers() {
        let mut ruled = blocking_finding();
        ruled.damage = Some(damage("none"));
        assert!(ruled.blocks(false));

        let mut open = blocking_finding();
        open.gate.as_mut().unwrap().damage = None;
        assert!(!open.blocks(false));
        open.damage = Some(damage("hang"));
        assert!(open.blocks(false));
    }

    #[test]
    fn a_finding_the_baseline_knows_is_non_blocking_in_the_report_too() {
        let mut known = blocking_finding();
        known.baseline_status = BaselineStatus::Known;
        assert!(known.blocks(false));
        assert!(!known.blocks(true));
        assert_eq!(known.category(true), Category::NonBlocking);
    }

    #[test]
    fn a_finding_below_its_quorum_does_not_block() {
        let mut lonely = blocking_finding();
        lonely.agreement = Some(Agreement {
            runs_seen: 1,
            runs_total: 3,
            required: 2,
            quorum: false,
            advisory: true,
        });
        assert!(!lonely.may_block(false));
        assert_eq!(lonely.category(false), Category::NonBlocking);
    }

    fn refutation(verdict: &str) -> Refutation {
        Refutation {
            verdict: verdict.into(),
            reason: "because".into(),
            evidence: Vec::new(),
            model: "m".into(),
            prompt_sha256: "p".into(),
            schema_sha256: "s".into(),
            usage: None,
        }
    }

    #[test]
    fn the_three_categories_follow_the_counter_check_and_the_gate() {
        // No counter-check ran, the rule blocks: it gates.
        let scored = blocking_finding();
        assert_eq!(scored.category(false), Category::Blocking);
        assert!(scored.blocks(false));

        // `stands` leaves the question to the rules, so it still gates.
        let mut stands = blocking_finding();
        stands.refutation = Some(refutation("stands"));
        assert_eq!(stands.category(false), Category::Blocking);

        // `refuted` says the defect is not there: a likely false positive,
        // whatever the rule said.
        let mut refuted = blocking_finding();
        refuted.refutation = Some(refutation("refuted"));
        assert_eq!(refuted.category(false), Category::LikelyFalsePositive);
        assert!(!refuted.blocks(false));

        // `unsure` is a finding nobody could settle: reported, not gating.
        let mut unsure = blocking_finding();
        unsure.refutation = Some(refutation("unsure"));
        assert_eq!(unsure.category(false), Category::NonBlocking);
        assert!(!unsure.blocks(false));

        // Neither the rule nor the damage pass names damage: non-blocking.
        let mut harmless = blocking_finding();
        harmless.gate.as_mut().unwrap().damage = None;
        assert_eq!(harmless.category(false), Category::NonBlocking);
    }

    fn verification(verdict: &str) -> Verification {
        Verification {
            verdict: verdict.into(),
            reason: "because".into(),
            directory: String::new(),
            test_files: Vec::new(),
            command: String::new(),
            exit_code: None,
            output: String::new(),
            patch: String::new(),
            model: "m".into(),
            usage: None,
        }
    }

    /// A test that drove the reported path and passed makes the finding a
    /// likely false positive, like a refutation; every other verdict leaves
    /// the finding's decision alone.
    #[test]
    fn a_test_that_does_not_reproduce_the_finding_downgrades_it() {
        let mut passed = blocking_finding();
        passed.verification = Some(verification("not_reproduced"));
        assert_eq!(passed.category(false), Category::LikelyFalsePositive);
        assert!(!passed.blocks(false));

        // It wins over a counter-check that let the finding stand.
        passed.refutation = Some(refutation("stands"));
        assert_eq!(passed.category(false), Category::LikelyFalsePositive);
        assert!(!passed.blocks(false));

        for verdict in ["reproduced", "inconclusive", "error"] {
            let mut other = blocking_finding();
            other.verification = Some(verification(verdict));
            assert_eq!(other.category(false), Category::Blocking, "{verdict}");
            assert!(other.blocks(false), "{verdict}");
        }

        // A reproduction never adds a block the damage did not give.
        let mut advisory = blocking_finding();
        advisory.gate.as_mut().unwrap().damage = None;
        advisory.verification = Some(verification("reproduced"));
        assert_eq!(advisory.category(false), Category::NonBlocking);
        assert!(!advisory.blocks(false));
    }

    /// Errwise review finding (amazon/ergo-1.0, 2026-12-11), src/model.rs:118.
    ///
    /// `pattern_id` is documented as inert ("Nothing decides on it"), yet it is
    /// part of the fingerprint: the same finding read from an old artefact and
    /// produced by a new run has two fingerprints.
    #[test]
    fn the_legacy_pattern_does_not_change_the_fingerprint() {
        let old = finding();
        assert!(old.pattern_id.is_some());
        let mut new = old.clone();
        new.pattern_id = None;
        assert_eq!(old.fingerprint(), new.fingerprint());
    }
}
