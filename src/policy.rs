use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::model::{
    BaselineStatus, FactName, Finding, PatternId, Priority, ScoredFinding, ScoredReport,
};
use crate::scope::ReviewProfile;

/// Default policy of the default `error-handling` scope.
pub const BUILTIN_POLICY: &str = include_str!("../policies/default.yaml");
pub const RELIABILITY_POLICY: &str = include_str!("../policies/reliability.yaml");
pub const ALL_POLICY: &str = include_str!("../policies/all.yaml");

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub policy: String,
    pub version: String,
    #[serde(default)]
    pub priorities: Vec<Priority>,
    #[serde(default = "default_unknown_rule")]
    pub unknown_rule: String,
    pub rules: Vec<Rule>,
}

fn default_unknown_rule() -> String {
    "P2-unverified".into()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub id: String,
    pub when: Condition,
    pub then: Priority,
    pub because: String,
    #[serde(default)]
    pub decisive_facts: Vec<FactName>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum Condition {
    All { all: Vec<Condition> },
    Any { any: Vec<Condition> },
    Pattern { pattern_id: PatternClause },
    Fact(FactCondition),
    AnyOther { any_other: bool },
}

impl<'de> Deserialize<'de> for Condition {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        ConditionDef::deserialize(deserializer)?
            .try_into()
            .map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ConditionDef {
    all: Option<Vec<Condition>>,
    any: Option<Vec<Condition>>,
    pattern_id: Option<PatternClause>,
    fact: Option<FactName>,
    eq: Option<Scalar>,
    #[serde(rename = "in")]
    in_values: Option<Vec<Scalar>>,
    not_in: Option<Vec<Scalar>>,
    any_other: Option<bool>,
}

impl TryFrom<ConditionDef> for Condition {
    type Error = String;

    fn try_from(def: ConditionDef) -> Result<Self, Self::Error> {
        let ConditionDef {
            all,
            any,
            pattern_id,
            fact,
            eq,
            in_values,
            not_in,
            any_other,
        } = def;
        let compound = [
            all.is_some(),
            any.is_some(),
            pattern_id.is_some(),
            any_other.is_some(),
        ]
        .into_iter()
        .filter(|present| *present)
        .count();
        if compound > 1 || (compound == 1 && fact.is_some()) {
            return Err(
                "condition must contain exactly one of all, any, pattern_id, fact or any_other"
                    .into(),
            );
        }
        if let Some(all) = all {
            return Ok(Self::All { all });
        }
        if let Some(any) = any {
            return Ok(Self::Any { any });
        }
        if let Some(pattern_id) = pattern_id {
            return Ok(Self::Pattern { pattern_id });
        }
        if let Some(any_other) = any_other {
            return Ok(Self::AnyOther { any_other });
        }
        let Some(fact) = fact else {
            return Err(
                "condition must contain exactly one of all, any, pattern_id, fact or any_other"
                    .into(),
            );
        };
        let ops = [
            eq.as_ref().map(|_| "eq"),
            in_values.as_ref().map(|_| "in"),
            not_in.as_ref().map(|_| "not_in"),
        ]
        .into_iter()
        .flatten()
        .count();
        if ops != 1 {
            return Err(format!(
                "fact condition for {fact} needs exactly one of eq, in or not_in"
            ));
        }
        let op = if let Some(eq) = eq {
            FactOp::Eq { eq }
        } else if let Some(values) = in_values {
            FactOp::In { values }
        } else {
            FactOp::NotIn {
                values: not_in.expect("operator count includes not_in"),
            }
        };
        Ok(Self::Fact(FactCondition { fact, op }))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PatternClause {
    One(PatternId),
    Many(Vec<PatternId>),
}

impl PatternClause {
    fn contains(&self, pattern: PatternId) -> bool {
        match self {
            Self::One(value) => *value == pattern,
            Self::Many(values) => values.contains(&pattern),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FactCondition {
    pub fact: FactName,
    #[serde(flatten)]
    pub op: FactOp,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum FactOp {
    Eq {
        eq: Scalar,
    },
    In {
        #[serde(rename = "in")]
        values: Vec<Scalar>,
    },
    NotIn {
        #[serde(rename = "not_in")]
        values: Vec<Scalar>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Scalar {
    String(String),
    Bool(bool),
}

impl Scalar {
    fn as_fact_value(&self) -> String {
        match self {
            Self::String(value) => value.clone(),
            Self::Bool(value) => value.to_string(),
        }
    }
}

impl Condition {
    fn matches(&self, finding: &Finding) -> bool {
        match self {
            Self::All { all } => all.iter().all(|condition| condition.matches(finding)),
            Self::Any { any } => any.iter().any(|condition| condition.matches(finding)),
            Self::Pattern { pattern_id } => match finding.pattern_id {
                Some(pattern) => pattern_id.contains(pattern),
                // A submission no longer names a pattern. A rule that gated on
                // one is then decided by its remaining, factual conditions,
                // rather than never matching at all.
                None => true,
            },
            Self::Fact(condition) => condition.matches(finding),
            Self::AnyOther { any_other } => *any_other,
        }
    }
}

impl Condition {
    fn validate(&self, rule_id: &str) -> Result<()> {
        match self {
            Self::All { all } => {
                if all.is_empty() {
                    bail!("rule {rule_id:?}: all must not be empty");
                }
                for condition in all {
                    condition.validate(rule_id)?;
                }
            }
            Self::Any { any } => {
                if any.is_empty() {
                    bail!("rule {rule_id:?}: any must not be empty");
                }
                for condition in any {
                    condition.validate(rule_id)?;
                }
            }
            Self::Pattern { .. } => {}
            Self::Fact(condition) => match &condition.op {
                FactOp::In { values } if values.is_empty() => {
                    bail!("rule {rule_id:?}: `in` must not be empty")
                }
                FactOp::NotIn { values } if values.is_empty() => {
                    bail!("rule {rule_id:?}: `not_in` must not be empty")
                }
                _ => {}
            },
            Self::AnyOther { any_other } => {
                if !any_other {
                    bail!("rule {rule_id:?}: any_other must be true");
                }
            }
        }
        Ok(())
    }
}

impl FactCondition {
    fn matches(&self, finding: &Finding) -> bool {
        let actual = finding.facts.value(self.fact);
        match &self.op {
            FactOp::Eq { eq } => actual == eq.as_fact_value(),
            FactOp::In { values } => values.iter().any(|value| actual == value.as_fact_value()),
            FactOp::NotIn { values } => values.iter().all(|value| actual != value.as_fact_value()),
        }
    }
}

impl Policy {
    pub fn from_yaml(text: &str) -> Result<Self> {
        let policy: Self = serde_yaml::from_str(text).context("invalid policy YAML")?;
        policy.validate()?;
        Ok(policy)
    }

    pub fn load(path: Option<&Path>) -> Result<Self> {
        Self::load_profile(path, &crate::scope::ReviewScope::default().profile())
    }

    /// Load the policy of a review profile. An explicit path always wins; the
    /// profile only decides which built-in policy is the default.
    pub fn load_profile(path: Option<&Path>, profile: &ReviewProfile) -> Result<Self> {
        match path {
            Some(path) => {
                let text = std::fs::read_to_string(path)
                    .with_context(|| format!("read policy {}", path.display()))?;
                Self::from_yaml(&text)
            }
            None => Self::from_yaml(profile.policy),
        }
    }

    fn validate(&self) -> Result<()> {
        if self.policy.trim().is_empty() {
            bail!("policy name must not be empty");
        }
        if self.version.trim().is_empty() {
            bail!("policy version must not be empty");
        }
        if self.rules.is_empty() {
            bail!("policy must contain at least one rule");
        }
        let mut ids = std::collections::BTreeSet::new();
        if !self.priorities.is_empty()
            && self.priorities != [Priority::P0, Priority::P1, Priority::P2, Priority::P3]
        {
            bail!("priorities must be [P0, P1, P2, P3] when present");
        }
        if self.unknown_rule.trim().is_empty() {
            bail!("unknown_rule must not be empty");
        }
        for rule in &self.rules {
            if rule.id.trim().is_empty() {
                bail!("rule id must not be empty");
            }
            if !ids.insert(&rule.id) {
                bail!("duplicate rule id {:?}", rule.id);
            }
            if rule.because.trim().is_empty() {
                bail!("rule {:?} needs a non-empty because", rule.id);
            }
            rule.when.validate(&rule.id)?;
        }
        Ok(())
    }

    pub fn score(&self, input: &crate::model::ReviewInput) -> ScoredReport {
        let mut findings: Vec<ScoredFinding> = input
            .findings
            .iter()
            .map(|finding| self.score_finding(finding))
            .collect();
        findings.sort_by(|a, b| {
            (a.priority, &a.path, a.line_start, a.pattern_id).cmp(&(
                b.priority,
                &b.path,
                b.line_start,
                b.pattern_id,
            ))
        });
        ScoredReport {
            policy: self.policy.clone(),
            policy_version: self.version.clone(),
            findings,
        }
    }

    fn score_finding(&self, finding: &Finding) -> ScoredFinding {
        for rule in &self.rules {
            if rule.when.matches(finding) {
                let mut priority = rule.then;
                let mut unverified = false;
                if matches!(priority, Priority::P0 | Priority::P1) {
                    let unknown: Vec<String> = rule
                        .decisive_facts
                        .iter()
                        .filter(|name| finding.facts.value(**name) == "unknown")
                        .map(ToString::to_string)
                        .collect();
                    if !unknown.is_empty() {
                        priority = Priority::P2;
                        unverified = true;
                        return ScoredFinding {
                            fingerprint: finding.fingerprint(),
                            rule_id: finding.rule_id.clone(),
                            gate: None,
                            pattern_id: finding.pattern_id,
                            path: finding.path.clone(),
                            line_start: finding.line_start,
                            line_end: finding.line_end,
                            priority: Some(priority),
                            baseline_status: BaselineStatus::New,
                            matched_rule: Some(rule.id.clone()),
                            reason: format!(
                                "{} — {} ({})",
                                rule.because,
                                self.unknown_rule,
                                unknown.join(", ")
                            ),
                            unverified,
                            facts: finding.facts.clone(),
                            facts_used: rule
                                .decisive_facts
                                .iter()
                                .map(|name| format!("{name}={}", finding.facts.value(*name)))
                                .collect(),
                            message: finding.message.clone(),
                            suggestion: finding.suggestion.clone(),
                            evidence: finding.evidence.clone(),
                            confidence: finding.confidence,
                            agreement: None,
                            refutation: None,
                        };
                    }
                }
                return ScoredFinding {
                    fingerprint: finding.fingerprint(),
                    rule_id: finding.rule_id.clone(),
                    gate: None,
                    pattern_id: finding.pattern_id,
                    path: finding.path.clone(),
                    line_start: finding.line_start,
                    line_end: finding.line_end,
                    priority: Some(priority),
                    baseline_status: BaselineStatus::New,
                    matched_rule: Some(rule.id.clone()),
                    reason: rule.because.clone(),
                    unverified,
                    facts: finding.facts.clone(),
                    facts_used: rule
                        .decisive_facts
                        .iter()
                        .map(|name| format!("{name}={}", finding.facts.value(*name)))
                        .collect(),
                    message: finding.message.clone(),
                    suggestion: finding.suggestion.clone(),
                    evidence: finding.evidence.clone(),
                    confidence: finding.confidence,
                    agreement: None,
                    refutation: None,
                };
            }
        }
        ScoredFinding {
            fingerprint: finding.fingerprint(),
            rule_id: finding.rule_id.clone(),
            gate: None,
            pattern_id: finding.pattern_id,
            path: finding.path.clone(),
            line_start: finding.line_start,
            line_end: finding.line_end,
            priority: Some(Priority::P2),
            baseline_status: BaselineStatus::New,
            matched_rule: None,
            reason: "No rule matched; default P2".into(),
            unverified: true,
            facts: finding.facts.clone(),
            facts_used: Vec::new(),
            message: finding.message.clone(),
            suggestion: finding.suggestion.clone(),
            evidence: finding.evidence.clone(),
            confidence: finding.confidence,
            agreement: None,
            refutation: None,
        }
    }
}

pub fn load_json_value(path: &Path) -> Result<Value> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("read findings {}", path.display()))?;
    serde_json::from_str(&text).with_context(|| format!("parse JSON {}", path.display()))
}

pub fn normalize_scores(report: &ScoredReport) -> BTreeMap<String, Priority> {
    report
        .findings
        .iter()
        .filter_map(|finding| {
            finding
                .priority
                .map(|priority| (finding.fingerprint.clone(), priority))
        })
        .collect()
}
