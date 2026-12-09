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

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};

use crate::model::PatternId;

/// Largest prompt extension accepted, in bytes.
///
/// The built-in prompts are a few kilobytes. An extension is meant to add
/// review rules, not to replace the prompt, so a file past this cap is almost
/// certainly a mistake — a document, an archive, or the wrong path — and is
/// refused rather than sent and paid for.
pub const MAX_PROMPT_EXTENSION_BYTES: usize = 256 * 1024;

// The prompt of each scope and phase. `<phase>-<scope>.md`: an exploration
// records what was seen and never gates, a review applies the rules and gates.
pub const REVIEW_ERROR_HANDLING_PROMPT: &str = include_str!("../prompts/review-error-handling.md");
pub const REVIEW_RELIABILITY_PROMPT: &str = include_str!("../prompts/review-reliability.md");
pub const REVIEW_ALL_PROMPT: &str = include_str!("../prompts/review-all.md");
pub const EXPLORATION_ERROR_HANDLING_PROMPT: &str =
    include_str!("../prompts/exploration-error-handling.md");
pub const EXPLORATION_RELIABILITY_PROMPT: &str =
    include_str!("../prompts/exploration-reliability.md");
pub const EXPLORATION_ALL_PROMPT: &str = include_str!("../prompts/exploration-all.md");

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
                prompt_id: "error-handling-v3",
                prompt: REVIEW_ERROR_HANDLING_PROMPT,
                exploration_prompt_id: "exploration-error-handling-v1",
                exploration_prompt: EXPLORATION_ERROR_HANDLING_PROMPT,
                schema: ERROR_HANDLING_SCHEMA,
                policy: ERROR_HANDLING_POLICY,
                patterns: EH_PATTERNS,
            },
            Self::Reliability => ReviewProfile {
                scope: self,
                prompt_id: "reliability-v3",
                prompt: REVIEW_RELIABILITY_PROMPT,
                exploration_prompt_id: "exploration-reliability-v1",
                exploration_prompt: EXPLORATION_RELIABILITY_PROMPT,
                schema: RELIABILITY_SCHEMA,
                policy: RELIABILITY_POLICY,
                patterns: RE_PATTERNS,
            },
            Self::All => ReviewProfile {
                scope: self,
                prompt_id: "all-v3",
                prompt: REVIEW_ALL_PROMPT,
                exploration_prompt_id: "exploration-all-v1",
                exploration_prompt: EXPLORATION_ALL_PROMPT,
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

/// Which phase a run is in.
///
/// The phase selects the system prompt, and nothing else: an exploration
/// records what was seen and never gates, a review applies the rule file and
/// gates. Both phases share the scope's schema, policy and pattern set, so the
/// two prompts of a scope are the only thing that differs between them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PromptPhase {
    #[default]
    Review,
    Exploration,
}

/// The three artifacts that must move together for one scope.
#[derive(Debug, Clone, Copy)]
pub struct ReviewProfile {
    pub scope: ReviewScope,
    /// Stable identifier of the review prompt generation, recorded in run.json.
    pub prompt_id: &'static str,
    pub prompt: &'static str,
    /// Stable identifier of the exploration prompt generation.
    pub exploration_prompt_id: &'static str,
    pub exploration_prompt: &'static str,
    pub schema: &'static str,
    pub policy: &'static str,
    pub patterns: &'static [PatternId],
}

impl ReviewProfile {
    pub fn allows(self, pattern: PatternId) -> bool {
        self.patterns.contains(&pattern)
    }

    /// The `(prompt_id, prompt)` a run in `phase` sends.
    pub fn prompt_for(self, phase: PromptPhase) -> (&'static str, &'static str) {
        match phase {
            PromptPhase::Review => (self.prompt_id, self.prompt),
            PromptPhase::Exploration => (self.exploration_prompt_id, self.exploration_prompt),
        }
    }
}

/// The system prompt a run actually sends.
///
/// A run normally sends the built-in prompt of its scope verbatim. With
/// `--extend-prompt` the user's text is appended after it, so
/// language-specific or project-specific review rules can be added without
/// forking the prompt file. The extension never replaces the built-in prompt:
/// the pattern vocabulary, the evidence rules and the tool contract come first
/// and stay in force, which is what makes an extended run comparable to a
/// built-in one.
#[derive(Debug, Clone)]
pub struct ReviewPrompt {
    /// The scope this prompt belongs to; carries schema, policy and patterns.
    pub profile: ReviewProfile,
    /// Exactly what goes into the system message: the built-in prompt, then the
    /// extension when there is one. Byte-for-byte reproducible.
    pub text: String,
    /// Recorded in `run.json`. The built-in prompt id, plus `+ext` when the run
    /// was extended, so the two generations are never confused.
    pub id: String,
    /// The extension file as given on the command line, for the run record.
    pub extension_path: Option<PathBuf>,
    /// Digest of the extension text alone. Two runs that differ only in their
    /// extension share `agentic_prompt_sha256` nowhere, and this isolates the
    /// user's contribution from the built-in prompt's.
    pub extension_sha256: Option<String>,
}

impl ReviewPrompt {
    /// The unextended prompt of a scope: what a run without `--extend-prompt`
    /// sends.
    pub fn builtin(profile: ReviewProfile) -> Self {
        Self::builtin_for(profile, PromptPhase::Review)
    }

    /// The unextended prompt of one phase: what a run of that phase without
    /// `--extend-prompt` sends.
    pub fn builtin_for(profile: ReviewProfile, phase: PromptPhase) -> Self {
        let (id, text) = profile.prompt_for(phase);
        Self {
            profile,
            text: text.to_string(),
            id: id.to_string(),
            extension_path: None,
            extension_sha256: None,
        }
    }

    /// The prompt with a user extension appended, read from `path`.
    ///
    /// Fails rather than sending something surprising: a missing, unreadable,
    /// empty or oversized file is an error, because a run that silently
    /// reviewed without the rules the user asked for is worse than no run.
    pub fn load(profile: ReviewProfile, extension: Option<&Path>) -> Result<Self> {
        Self::load_for(profile, PromptPhase::Review, extension)
    }

    /// The prompt of `phase`, with a user extension appended, read from `path`.
    pub fn load_for(
        profile: ReviewProfile,
        phase: PromptPhase,
        extension: Option<&Path>,
    ) -> Result<Self> {
        let (prompt_id, builtin_text) = profile.prompt_for(phase);
        let Some(path) = extension else {
            return Ok(Self::builtin_for(profile, phase));
        };
        let bytes = std::fs::read(path)
            .with_context(|| format!("read prompt extension {}", path.display()))?;
        if bytes.len() > MAX_PROMPT_EXTENSION_BYTES {
            anyhow::bail!(
                "prompt extension {} is {} bytes; the cap is {} bytes",
                path.display(),
                bytes.len(),
                MAX_PROMPT_EXTENSION_BYTES
            );
        }
        let extension = String::from_utf8(bytes)
            .with_context(|| format!("prompt extension {} is not valid UTF-8", path.display()))?;
        if extension.trim().is_empty() {
            anyhow::bail!(
                "prompt extension {} is empty; omit --extend-prompt instead",
                path.display()
            );
        }
        // Normalised join: the built-in prompt first, then the extension, so a
        // missing or doubled trailing newline in either file cannot change the
        // bytes a run sends for the same pair of files. The digest covers the
        // normalised text for the same reason: two files that say the same
        // thing must hash the same.
        let builtin = builtin_text.trim_end();
        let extension = extension.trim_end();
        let text = format!("{builtin}\n\n{extension}\n");
        Ok(Self {
            profile,
            text,
            id: format!("{prompt_id}+ext"),
            extension_path: Some(path.to_path_buf()),
            extension_sha256: Some(format!(
                "sha256:{}",
                crate::hash::sha256_hex(extension.as_bytes())
            )),
        })
    }

    pub fn schema(&self) -> &'static str {
        self.profile.schema
    }

    pub fn allows(&self, pattern: PatternId) -> bool {
        self.profile.allows(pattern)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_scope_is_the_historical_error_handling_profile() {
        let profile = ReviewScope::default().profile();
        assert_eq!(ReviewScope::default(), ReviewScope::ErrorHandling);
        assert_eq!(profile.prompt_id, "error-handling-v3");
        assert!(profile.prompt.contains("EH01..EH12 only"));
        assert!(!profile.prompt.contains("RE13 non-idempotent"));
        assert!(profile.schema.contains("EH12"));
        assert!(!profile.schema.contains("RE13"));
        assert!(profile.policy.contains("version: 0.2.0"));
        assert!(!profile.policy.contains("RE13"));
        assert_eq!(profile.patterns.len(), 12);
    }

    #[test]
    fn each_scope_has_its_own_exploration_prompt() {
        for scope in [
            ReviewScope::ErrorHandling,
            ReviewScope::Reliability,
            ReviewScope::All,
        ] {
            let profile = scope.profile();
            // The two prompts of a scope are different documents with different
            // ids: an exploration records what was seen, a review gates.
            assert_ne!(profile.exploration_prompt, profile.prompt, "{scope:?}");
            assert!(profile.prompt.contains("reviewer"), "{scope:?}");
            assert!(profile.exploration_prompt.contains("explorer"), "{scope:?}");
            let (review_id, review_text) = profile.prompt_for(PromptPhase::Review);
            let (exploration_id, exploration_text) = profile.prompt_for(PromptPhase::Exploration);
            assert_eq!(review_id, profile.prompt_id);
            assert_eq!(review_text, profile.prompt);
            assert_eq!(exploration_id, profile.exploration_prompt_id);
            assert_eq!(exploration_text, profile.exploration_prompt);
            assert_eq!(exploration_id, format!("exploration-{}-v1", scope.as_str()));
            // Both keep the vocabulary, but only the review prompt names the
            // pattern ids: the exploration describes what to look for in prose.
            assert!(!exploration_text.contains("EH01"), "{scope:?}");
            assert!(!exploration_text.contains("RE13"), "{scope:?}");
        }
    }

    #[test]
    fn reliability_profile_has_its_own_prompt_schema_and_policy() {
        let profile = ReviewScope::Reliability.profile();
        assert_eq!(profile.prompt_id, "reliability-v3");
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
        assert_eq!(profile.prompt_id, "all-v3");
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

    fn write_temp(name: &str, text: &str) -> std::path::PathBuf {
        let dir =
            std::env::temp_dir().join(format!("errwise-scope-{}-{}", std::process::id(), name));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, text).unwrap();
        path
    }

    #[test]
    fn an_unextended_prompt_is_exactly_the_builtin_one() {
        let profile = ReviewScope::ErrorHandling.profile();
        let prompt = ReviewPrompt::builtin(profile);
        assert_eq!(prompt.text, profile.prompt);
        assert_eq!(prompt.id, profile.prompt_id);
        assert!(prompt.extension_path.is_none());
        assert!(prompt.extension_sha256.is_none());
        // A `None` path loads to the same thing as `builtin`.
        let loaded = ReviewPrompt::load(profile, None).unwrap();
        assert_eq!(loaded.text, prompt.text);
        assert_eq!(loaded.id, prompt.id);
    }

    #[test]
    fn an_extension_is_appended_after_the_builtin_prompt() {
        let profile = ReviewScope::ErrorHandling.profile();
        let path = write_temp(
            "rules.md",
            "Extra rule: Rust error enums must be exhaustive.",
        );
        let prompt = ReviewPrompt::load(profile, Some(&path)).unwrap();
        // The built-in prompt still comes first and is intact.
        assert!(prompt.text.starts_with(profile.prompt.trim_end()));
        assert!(prompt.text.contains("EH01..EH12 only"));
        // The extension is at the end, and the id marks the run as extended.
        assert!(prompt
            .text
            .ends_with("Extra rule: Rust error enums must be exhaustive.\n"));
        assert_eq!(prompt.id, "error-handling-v3+ext");
        assert_eq!(prompt.extension_path.as_deref(), Some(path.as_path()));
        assert!(prompt.extension_sha256.unwrap().starts_with("sha256:"));
        if let Some(path) = prompt.extension_path {
            let _ = std::fs::remove_file(path);
        }
    }

    #[test]
    fn the_join_is_stable_across_trailing_whitespace() {
        // A file with or without a trailing newline must produce the same bytes,
        // otherwise the same rules would hash differently run to run.
        let profile = ReviewScope::ErrorHandling.profile();
        let a = write_temp("join-a.md", "Rule A.");
        let b = write_temp("join-b.md", "Rule A.\n\n");
        let pa = ReviewPrompt::load(profile, Some(&a)).unwrap();
        let pb = ReviewPrompt::load(profile, Some(&b)).unwrap();
        assert_eq!(pa.text, pb.text);
        assert_eq!(pa.extension_sha256, pb.extension_sha256);
        for path in [a, b] {
            let _ = std::fs::remove_file(path);
        }
    }

    #[test]
    fn an_unusable_extension_is_refused_instead_of_ignored() {
        let profile = ReviewScope::ErrorHandling.profile();
        // Missing file.
        let missing = std::env::temp_dir().join("errwise-does-not-exist-rules.md");
        let _ = std::fs::remove_file(&missing);
        let error = ReviewPrompt::load(profile, Some(&missing)).unwrap_err();
        assert!(format!("{error:#}").contains("read prompt extension"));
        // Empty file: a no-op extension is a mistake, not a silent success.
        let empty = write_temp("empty.md", "   \n\n ");
        let error = ReviewPrompt::load(profile, Some(&empty)).unwrap_err();
        assert!(format!("{error:#}").contains("is empty"));
        // Not UTF-8.
        let dir = std::env::temp_dir().join(format!("errwise-scope-bin-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let binary = dir.join("binary.md");
        std::fs::write(&binary, [0xff, 0xfe, 0x00]).unwrap();
        let error = ReviewPrompt::load(profile, Some(&binary)).unwrap_err();
        assert!(format!("{error:#}").contains("not valid UTF-8"));
        // Oversized.
        let huge = write_temp("huge.md", &"x".repeat(MAX_PROMPT_EXTENSION_BYTES + 1));
        let error = ReviewPrompt::load(profile, Some(&huge)).unwrap_err();
        assert!(format!("{error:#}").contains("the cap is"));
        for path in [empty, binary, huge] {
            let _ = std::fs::remove_file(path);
        }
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
