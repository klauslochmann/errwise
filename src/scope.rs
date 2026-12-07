//! Review scopes: which defects a run looks for and which contracts it uses.
//!
//! A scope is not an output filter. It selects the system prompt, the JSON
//! schema of the submission tool and the deterministic policy together, so a
//! run cannot accidentally ask for reliability findings and then validate or
//! score them with the error-handling contract.
//!
//! `error-handling` is the default and keeps the historical EH01-EH12 prompt
//! and policy. `reliability` is the independent RE13-RE16 profile. `all` keeps
//! the combined experiment available, but is not the default.

use clap::ValueEnum;
use serde::{Deserialize, Serialize};

use crate::model::PatternId;

pub const ERROR_HANDLING_PROMPT: &str = include_str!("../prompts/review.md");
pub const RELIABILITY_PROMPT: &str = include_str!("../prompts/review-reliability.md");
pub const ALL_PROMPT: &str = include_str!("../prompts/review-all.md");

pub const ERROR_HANDLING_SCHEMA: &str = include_str!("../schemas/findings.schema.json");
pub const RELIABILITY_SCHEMA: &str = include_str!("../schemas/findings-reliability.schema.json");
pub const ALL_SCHEMA: &str = include_str!("../schemas/findings-all.schema.json");

pub const ERROR_HANDLING_POLICY: &str = include_str!("../policies/default.yaml");
pub const RELIABILITY_POLICY: &str = include_str!("../policies/reliability.yaml");
pub const ALL_POLICY: &str = include_str!("../policies/all.yaml");

const EH_PATTERNS: &[PatternId] = &[
    PatternId::EH01,
    PatternId::EH02,
    PatternId::EH03,
    PatternId::EH04,
    PatternId::EH05,
    PatternId::EH06,
    PatternId::EH07,
    PatternId::EH08,
    PatternId::EH09,
    PatternId::EH10,
    PatternId::EH11,
    PatternId::EH12,
];

const RE_PATTERNS: &[PatternId] = &[
    PatternId::RE13,
    PatternId::RE14,
    PatternId::RE15,
    PatternId::RE16,
];

const ALL_PATTERNS: &[PatternId] = &[
    PatternId::EH01,
    PatternId::EH02,
    PatternId::EH03,
    PatternId::EH04,
    PatternId::EH05,
    PatternId::EH06,
    PatternId::EH07,
    PatternId::EH08,
    PatternId::EH09,
    PatternId::EH10,
    PatternId::EH11,
    PatternId::EH12,
    PatternId::RE13,
    PatternId::RE14,
    PatternId::RE15,
    PatternId::RE16,
];

/// The user-selectable review scope.
#[derive(
    Debug,
    Default,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    ValueEnum,
)]
#[serde(rename_all = "kebab-case")]
pub enum ReviewScope {
    /// EH01-EH12 only. This is the stable default.
    #[default]
    ErrorHandling,
    /// RE13-RE16 only.
    Reliability,
    /// EH01-EH12 plus RE13-RE16. Experimental combined profile.
    All,
}

impl ReviewScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ErrorHandling => "error-handling",
            Self::Reliability => "reliability",
            Self::All => "all",
        }
    }

    pub fn profile(self) -> ReviewProfile {
        match self {
            Self::ErrorHandling => ReviewProfile {
                scope: self,
                prompt_id: "error-handling-v1",
                prompt: ERROR_HANDLING_PROMPT,
                schema: ERROR_HANDLING_SCHEMA,
                policy: ERROR_HANDLING_POLICY,
                patterns: EH_PATTERNS,
            },
            Self::Reliability => ReviewProfile {
                scope: self,
                prompt_id: "reliability-v1",
                prompt: RELIABILITY_PROMPT,
                schema: RELIABILITY_SCHEMA,
                policy: RELIABILITY_POLICY,
                patterns: RE_PATTERNS,
            },
            Self::All => ReviewProfile {
                scope: self,
                prompt_id: "all-v1",
                prompt: ALL_PROMPT,
                schema: ALL_SCHEMA,
                policy: ALL_POLICY,
                patterns: ALL_PATTERNS,
            },
        }
    }

    pub fn includes(self, pattern: PatternId) -> bool {
        self.profile().patterns.contains(&pattern)
    }
}

/// The three artifacts that must move together for one scope.
#[derive(Debug, Clone, Copy)]
pub struct ReviewProfile {
    pub scope: ReviewScope,
    /// Stable identifier of the prompt generation, recorded in run.json.
    pub prompt_id: &'static str,
    pub prompt: &'static str,
    pub schema: &'static str,
    pub policy: &'static str,
    pub patterns: &'static [PatternId],
}

impl ReviewProfile {
    pub fn allows(self, pattern: PatternId) -> bool {
        self.patterns.contains(&pattern)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_scope_is_the_historical_error_handling_profile() {
        let profile = ReviewScope::default().profile();
        assert_eq!(ReviewScope::default(), ReviewScope::ErrorHandling);
        assert_eq!(profile.prompt_id, "error-handling-v1");
        assert!(profile.prompt.contains("EH01..EH12 only"));
        assert!(!profile.prompt.contains("RE13 non-idempotent"));
        assert!(profile.schema.contains("EH12"));
        assert!(!profile.schema.contains("RE13"));
        assert!(profile.policy.contains("version: 0.1.0"));
        assert!(!profile.policy.contains("RE13"));
        assert_eq!(profile.patterns.len(), 12);
    }

    #[test]
    fn reliability_profile_has_its_own_prompt_schema_and_policy() {
        let profile = ReviewScope::Reliability.profile();
        assert_eq!(profile.prompt_id, "reliability-v1");
        assert!(profile.prompt.contains("RE13..RE16 only"));
        assert!(!profile.prompt.contains("EH01..EH12 only"));
        assert!(profile.schema.contains("RE13"));
        assert!(!profile.schema.contains("EH01"));
        assert!(profile.policy.contains("policy: reliability"));
        assert!(!profile.policy.contains("pattern_id: [EH"));
        assert_eq!(profile.patterns.len(), 4);
    }

    #[test]
    fn all_profile_is_combined_and_experimental() {
        let profile = ReviewScope::All.profile();
        assert_eq!(profile.prompt_id, "all-v1");
        for pattern in ["EH01", "EH12", "RE13", "RE16"] {
            assert!(profile.prompt.contains(pattern), "prompt lacks {pattern}");
            assert!(profile.schema.contains(pattern), "schema lacks {pattern}");
        }
        assert!(profile
            .policy
            .contains("policy: error-handling-and-reliability"));
        assert_eq!(profile.patterns.len(), 16);
    }

    #[test]
    fn scope_membership_is_exact() {
        assert!(ReviewScope::ErrorHandling.includes(PatternId::EH01));
        assert!(!ReviewScope::ErrorHandling.includes(PatternId::RE13));
        assert!(ReviewScope::Reliability.includes(PatternId::RE16));
        assert!(!ReviewScope::Reliability.includes(PatternId::EH12));
        assert!(ReviewScope::All.includes(PatternId::EH07));
        assert!(ReviewScope::All.includes(PatternId::RE14));
    }

    #[test]
    fn scope_names_are_stable_for_cli_and_json() {
        assert_eq!(ReviewScope::ErrorHandling.as_str(), "error-handling");
        assert_eq!(ReviewScope::Reliability.as_str(), "reliability");
        assert_eq!(ReviewScope::All.as_str(), "all");
        assert_eq!(
            serde_json::to_string(&ReviewScope::ErrorHandling).unwrap(),
            "\"error-handling\""
        );
    }
}
