use std::fmt;
use std::str::FromStr;

use anyhow::{bail, Result};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Priority {
    P0,
    P1,
    P2,
    P3,
}

impl Priority {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::P0 => "P0",
            Self::P1 => "P1",
            Self::P2 => "P2",
            Self::P3 => "P3",
        }
    }

    pub fn sarif_level(self) -> &'static str {
        match self {
            Self::P0 | Self::P1 => "error",
            Self::P2 => "warning",
            Self::P3 => "note",
        }
    }
}

impl fmt::Display for Priority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Priority {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Self> {
        match value.to_ascii_uppercase().as_str() {
            "P0" => Ok(Self::P0),
            "P1" => Ok(Self::P1),
            "P2" => Ok(Self::P2),
            "P3" => Ok(Self::P3),
            _ => bail!("unknown priority {value:?}; expected P0, P1, P2 or P3"),
        }
    }
}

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
#[serde(rename_all = "snake_case")]
pub enum FailurePoint {
    UntrustedInput,
    Parse,
    Network,
    Io,
    Persistence,
    Auth,
    Concurrency,
    NoneObservable,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureEffect {
    Crash,
    Hang,
    SilentWrongValue,
    SilentWrongPersisted,
    DataLoss,
    PartialWrite,
    Leak,
    AuthBypass,
    DegradedOnly,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DataClass {
    Secret,
    Pii,
    Money,
    BusinessCritical,
    None,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlastRadius {
    SingleCall,
    Request,
    Process,
    Service,
    System,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Exposure {
    ExternalUntrusted,
    InternalAuthenticated,
    OperatorOnly,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TestCoverage {
    #[serde(rename = "true")]
    True,
    #[serde(rename = "false")]
    False,
    #[serde(rename = "unknown")]
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Observability {
    Logged,
    Propagated,
    Neither,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Recoverability {
    RecoverableByRetry,
    RecoverableByFallback,
    Fatal,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Facts {
    pub failure_point: FailurePoint,
    pub failure_effect: FailureEffect,
    pub data_class: DataClass,
    pub blast_radius: BlastRadius,
    pub exposure: Exposure,
    pub test_covers_path: TestCoverage,
    pub observability: Observability,
    pub recoverability: Recoverability,
}

impl Facts {
    pub fn value(&self, name: FactName) -> String {
        match name {
            FactName::FailurePoint => enum_value(&self.failure_point),
            FactName::FailureEffect => enum_value(&self.failure_effect),
            FactName::DataClass => enum_value(&self.data_class),
            FactName::BlastRadius => enum_value(&self.blast_radius),
            FactName::Exposure => enum_value(&self.exposure),
            FactName::TestCoversPath => match self.test_covers_path {
                TestCoverage::True => "true".into(),
                TestCoverage::False => "false".into(),
                TestCoverage::Unknown => "unknown".into(),
            },
            FactName::Observability => enum_value(&self.observability),
            FactName::Recoverability => enum_value(&self.recoverability),
        }
    }
}

fn enum_value<T: Serialize>(value: &T) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|v| v.as_str().map(ToOwned::to_owned))
        .unwrap_or_else(|| "unknown".into())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FactName {
    FailurePoint,
    FailureEffect,
    DataClass,
    BlastRadius,
    Exposure,
    TestCoversPath,
    Observability,
    Recoverability,
}

impl fmt::Display for FactName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let value = serde_json::to_value(self).ok();
        f.write_str(value.as_ref().and_then(|v| v.as_str()).unwrap_or("unknown"))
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
    pub pattern_id: PatternId,
    pub path: String,
    pub line_start: usize,
    pub line_end: usize,
    pub facts: Facts,
    pub evidence: Vec<Evidence>,
    pub message: String,
    pub suggestion: Option<String>,
    pub confidence: f64,
}

impl Finding {
    pub fn fingerprint(&self) -> String {
        format!(
            "{}:{}:{}-{}",
            self.path, self.pattern_id, self.line_start, self.line_end
        )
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScoredFinding {
    pub fingerprint: String,
    pub pattern_id: PatternId,
    pub path: String,
    pub line_start: usize,
    pub line_end: usize,
    pub priority: Priority,
    #[serde(default = "default_new")]
    pub baseline_status: BaselineStatus,
    pub matched_rule: Option<String>,
    pub reason: String,
    pub unverified: bool,
    pub facts: Facts,
    pub facts_used: Vec<String>,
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
    /// Whether this single finding blocks under the given gate. A finding with
    /// no agreement record (single run, `score`, `gym`) blocks on priority and
    /// baseline alone, as before the agreement gate existed; a refuted finding
    /// keeps its priority but no longer blocks.
    pub fn blocks(&self, fail_on: &[Priority], baseline_aware: bool) -> bool {
        if !fail_on.contains(&self.priority) {
            return false;
        }
        if baseline_aware
            && !matches!(
                self.baseline_status,
                BaselineStatus::New | BaselineStatus::Changed
            )
        {
            return false;
        }
        self.agreement.as_ref().is_none_or(|a| a.quorum)
            && !self
                .refutation
                .as_ref()
                .is_some_and(|refutation| refutation.refuted())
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
    pub policy: String,
    pub policy_version: String,
    pub findings: Vec<ScoredFinding>,
}

impl ScoredReport {
    pub fn counts(&self) -> [usize; 4] {
        let mut counts = [0; 4];
        for finding in &self.findings {
            match finding.priority {
                Priority::P0 => counts[0] += 1,
                Priority::P1 => counts[1] += 1,
                Priority::P2 => counts[2] += 1,
                Priority::P3 => counts[3] += 1,
            }
        }
        counts
    }

    pub fn blocks(&self, fail_on: &[Priority], baseline_aware: bool) -> bool {
        self.findings
            .iter()
            .any(|finding| finding.blocks(fail_on, baseline_aware))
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
