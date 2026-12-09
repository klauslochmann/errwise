//! The rule file: what `review` applies.
//!
//! A rule file is the project's own review rules, written down once and applied
//! on every run. The rules are prose — the model applies them, because a review
//! rule is a judgement about code and not a pattern to match — and each one
//! carries what the gate needs: a disposition, and the idioms that can anchor a
//! blocking finding.
//!
//! The design is in `docs/rule-lifecycle.md`. Two properties matter here:
//!
//! - **A rule that names no idiom can never block.** The gate only blocks a
//!   finding when a literal anchor of its rule occurs in a reviewed file, so a rule
//!   without an anchor can advise and nothing more. Loading does not reject such
//!   a rule — a rule file derived mechanically from a policy has none yet — but
//!   it says so, and `can_block()` is the honest answer.
//! - **The file is the contract.** `review` refuses a rule file whose scope does
//!   not match, whose ids repeat, or whose statement is empty, because a run
//!   that silently applied the wrong rules is worse than no run.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::model::{Anchor, Gate};
use crate::scope::{ReviewPrompt, ReviewScope};
use crate::source::Source;

/// `kind` every rule file must declare.
pub const KIND: &str = "errwise-rules";

/// Whether a rule's findings block the gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Disposition {
    /// A finding of this rule stops the gate, if it can be anchored.
    Blocking,
    /// A finding of this rule is reported and does not stop anything.
    #[default]
    Advisory,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuleFile {
    pub kind: String,
    pub version: u32,
    pub scope: String,
    /// Globs the file governs. A rule file for Rust is not applied to another
    /// language's files.
    pub applies_to: Vec<String>,
    pub rules: Vec<Rule>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub id: String,
    /// The rule as prose. This is what the model applies.
    pub statement: String,
    /// The gate decision, authored here rather than computed per finding.
    #[serde(rename = "default", default)]
    pub disposition: Disposition,
    /// The taxonomy a derivation came from. Used to measure the rule against the
    /// gym answer key and to group a report; never read for a decision.
    #[serde(default)]
    pub gym_labels: Vec<String>,
    /// Literal text the applier searches for on the lines a finding points at.
    /// They are candidates for the model and the anchor the gate needs before a
    /// blocking finding may block. Literal, not a pattern: `.ok()` matches
    /// `.ok()` and nothing else, so what anchored a finding can be repeated by
    /// hand.
    #[serde(default)]
    pub idiom_hints: Vec<String>,
    /// Where the rule was learned. A rule without a site is a prompt sentence,
    /// so curation requires at least one.
    #[serde(default)]
    pub evidence: Vec<EvidenceRef>,
    /// Code that looks like the rule but is not a defect. This is what keeps a
    /// rule precise, and it is the reason the rule file is worth carrying.
    #[serde(default)]
    pub benign_twins: Vec<BenignTwin>,
}

impl Rule {
    /// Whether this rule can ever block.
    ///
    /// A blocking disposition without a single `idiom_hint` cannot be anchored,
    /// so it can only advise. Reported rather than rejected: a rule file derived
    /// from a policy has no idioms yet, and saying so is more useful than
    /// refusing it.
    pub fn can_block(&self) -> bool {
        self.disposition == Disposition::Blocking && !self.idiom_hints.is_empty()
    }
}

/// One site a rule was learned from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvidenceRef {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub learned_in: Option<String>,
}

/// Code that matches a rule and is not a defect.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BenignTwin {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lines: Option<String>,
    pub why: String,
}

impl RuleFile {
    pub fn from_yaml(text: &str) -> Result<Self> {
        let file: Self = serde_yaml::from_str(text).context("invalid rule file YAML")?;
        Ok(file)
    }

    pub fn validate(&self, scope: ReviewScope) -> Result<()> {
        if self.kind != KIND {
            bail!(
                "rule file kind must be `{KIND}`, found `{}`",
                self.kind.trim()
            );
        }
        if self.version == 0 {
            bail!("rule file version must be at least 1");
        }
        if self.scope != scope.as_str() {
            bail!(
                "rule file scope is `{}`, but this run reviews `{}`",
                self.scope,
                scope.as_str()
            );
        }
        if self.applies_to.is_empty() {
            bail!("rule file needs at least one `applies_to` glob");
        }
        if self.rules.is_empty() {
            bail!("rule file has no rules");
        }
        let mut ids = BTreeSet::new();
        for rule in &self.rules {
            if rule.id.trim().is_empty() {
                bail!("a rule has an empty id");
            }
            if !ids.insert(rule.id.as_str()) {
                bail!("duplicate rule id `{}`", rule.id);
            }
            if rule.statement.trim().is_empty() {
                bail!("rule `{}` has an empty statement", rule.id);
            }
        }
        Ok(())
    }

    /// The rules that want to block but cannot be anchored yet.
    pub fn unanchored_blocking(&self) -> Vec<&Rule> {
        self.rules
            .iter()
            .filter(|rule| rule.disposition == Disposition::Blocking && !rule.can_block())
            .collect()
    }
}

/// A rule file as a run uses it: where it came from, its digest, its content.
#[derive(Debug, Clone)]
pub struct LoadedRules {
    pub path: PathBuf,
    pub sha256: String,
    pub file: RuleFile,
}

impl LoadedRules {
    pub fn load(path: &Path, scope: ReviewScope) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("read rule file {}", path.display()))?;
        let file =
            RuleFile::from_yaml(&text).with_context(|| format!("rule file {}", path.display()))?;
        file.validate(scope)
            .with_context(|| format!("rule file {}", path.display()))?;
        Ok(Self {
            path: path.to_path_buf(),
            sha256: format!("sha256:{}", crate::hash::sha256_hex(text.as_bytes())),
            file,
        })
    }

    /// The rules as the prompt text the model applies.
    pub fn render(&self) -> String {
        let mut out = String::new();
        out.push_str("## Project review rules\n\n");
        out.push_str(
            "The rules below are this project's own. Apply them to the code under review, in \
             addition to the guidance above. A rule marked `blocking` is one this project has \
             decided must not ship; a rule marked `advisory` is a hint.\n",
        );
        out.push_str(
            "\nGive every finding the `rule_id` of the rule it is an instance of. A finding whose \
             rule is marked `blocking` blocks the build only when the rule's idiom appears \
             literally on the lines you cite, so cite the lines that carry the idiom. A finding \
             whose `rule_id` is unknown, or whose rule's idiom is not on those lines, is reported \
             and does not block.\n",
        );
        for rule in &self.file.rules {
            let label = match rule.disposition {
                Disposition::Blocking => "blocking",
                Disposition::Advisory => "advisory",
            };
            out.push_str(&format!(
                "\n### {} ({label})\n{}\n",
                rule.id,
                rule.statement.trim()
            ));
            if !rule.idiom_hints.is_empty() {
                out.push_str("\nIdioms this rule is about:\n");
                for hint in &rule.idiom_hints {
                    out.push_str(&format!("- `{hint}`\n"));
                }
            }
            if !rule.benign_twins.is_empty() {
                out.push_str("\nKnown benign, report nothing here:\n");
                for twin in &rule.benign_twins {
                    let at = match &twin.lines {
                        Some(lines) => format!("{}:{}", twin.path, lines),
                        None => twin.path.clone(),
                    };
                    out.push_str(&format!("- `{at}` \u{2014} {}\n", twin.why.trim()));
                }
            }
        }
        out.trim_end().to_string()
    }

    /// The prompt a run sends: the built-in text, the user's extension if any,
    /// then the rules. The order is the order of authority: the rules may add to
    /// the built-in contract, never replace it.
    pub fn apply_to(&self, prompt: ReviewPrompt) -> ReviewPrompt {
        let mut prompt = prompt;
        prompt.text = format!("{}\n\n{}\n", prompt.text.trim_end(), self.render());
        prompt.id = format!("{}+rules", prompt.id);
        prompt
    }

    /// The rule with this id, if the file has it.
    pub fn rule(&self, id: &str) -> Option<&Rule> {
        self.file.rules.iter().find(|rule| rule.id == id)
    }

    /// The gate decision for one finding.
    ///
    /// The anchor is looked for on the finding's own lines, not anywhere in the
    /// review: the model says where the defect is, and the idiom has to be there.
    /// A wider search would anchor every finding of a rule as soon as one
    /// occurrence existed anywhere in the file, which is exactly the labelling
    /// without evidence the anchor exists to prevent.
    pub fn gate_for(
        &self,
        claimed: Option<&str>,
        path: &str,
        line_start: usize,
        line_end: usize,
        source: &dyn Source,
    ) -> Gate {
        let Some(rule) = claimed.and_then(|id| self.rule(id)) else {
            return Gate {
                rule_id: None,
                disposition: Disposition::Advisory,
                anchor: Anchor {
                    hint: None,
                    line: None,
                    matched: false,
                    reason: Some(match claimed {
                        Some(id) => format!("the rule file has no rule `{id}`"),
                        None => "the finding names no rule".into(),
                    }),
                },
            };
        };
        Gate {
            rule_id: Some(rule.id.clone()),
            disposition: rule.disposition,
            anchor: anchor_for(rule, path, line_start, line_end, source),
        }
    }

    /// One line for the run log: how many rules, how many can block.
    pub fn summary(&self) -> String {
        let blocking = self.file.rules.iter().filter(|r| r.can_block()).count();
        format!(
            "{} rule(s), {blocking} able to block, {} wanting to block without an anchor",
            self.file.rules.len(),
            self.file.unanchored_blocking().len()
        )
    }
}

/// Where a rule's idiom occurs on the lines a finding points at.
fn anchor_for(
    rule: &Rule,
    path: &str,
    line_start: usize,
    line_end: usize,
    source: &dyn Source,
) -> Anchor {
    if rule.idiom_hints.is_empty() {
        return Anchor {
            hint: None,
            line: None,
            matched: false,
            reason: Some(format!(
                "rule `{}` names no idiom, so nothing can anchor it",
                rule.id
            )),
        };
    }
    let bytes = match source.read(path) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => {
            return Anchor {
                hint: None,
                line: None,
                matched: false,
                reason: Some(format!("{path} is not readable in this revision")),
            }
        }
        Err(error) => {
            return Anchor {
                hint: None,
                line: None,
                matched: false,
                reason: Some(format!("cannot read {path}: {error}")),
            }
        }
    };
    let text = String::from_utf8_lossy(&bytes);
    let lines: Vec<&str> = text.lines().collect();
    if line_start == 0 || line_start > lines.len() {
        return Anchor {
            hint: None,
            line: None,
            matched: false,
            reason: Some(format!(
                "{path}:{line_start} is outside the file ({} lines)",
                lines.len()
            )),
        };
    }
    let last = line_end.clamp(line_start, lines.len());
    let window = lines[line_start - 1..last].join("\n");
    for hint in &rule.idiom_hints {
        if let Some(offset) = window.find(hint.as_str()) {
            return Anchor {
                hint: Some(hint.clone()),
                line: Some(line_start + window[..offset].matches('\n').count()),
                matched: true,
                reason: None,
            };
        }
    }
    Anchor {
        hint: None,
        line: None,
        matched: false,
        reason: Some(format!(
            "none of the rule's idiom(s) occur on {path}:{line_start}-{last}"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(scope: &str) -> String {
        format!(
            r#"
kind: errwise-rules
version: 1
scope: {scope}
applies_to: ["**/*.rs"]
rules:
  - id: R1
    statement: A configuration accessor must not silently substitute a default.
    default: blocking
    gym_labels: [EH02, EH03]
    idiom_hints: ['.parse().ok()']
    evidence:
      - repo: thegan
        commit: 18494dd
        path: src/config.rs
        lines: 716-721
    benign_twins:
      - path: src/config.rs
        lines: 245-260
        why: reports the malformed value on a problems list
  - id: R2
    statement: A rule that wants to block but names no idiom.
    default: blocking
"#
        )
    }

    fn load(text: &str) -> Result<RuleFile> {
        let parsed = RuleFile::from_yaml(text)?;
        parsed.validate(ReviewScope::ErrorHandling)?;
        Ok(parsed)
    }

    #[test]
    fn a_valid_file_loads_and_its_anchored_rule_can_block() {
        let parsed = load(&file("error-handling")).unwrap();
        assert_eq!(parsed.rules.len(), 2);
        assert!(parsed.rules[0].can_block());
        // Blocking, but with nothing to anchor it: it may only advise.
        assert!(!parsed.rules[1].can_block());
        assert_eq!(parsed.unanchored_blocking().len(), 1);
    }

    #[test]
    fn the_wrong_scope_is_refused() {
        let error = load(&file("reliability")).unwrap_err().to_string();
        assert!(error.contains("scope"), "{error}");
    }

    #[test]
    fn a_repeated_id_is_refused() {
        let text = file("error-handling").replace("id: R2", "id: R1");
        let error = load(&text).unwrap_err().to_string();
        assert!(error.contains("duplicate"), "{error}");
    }

    #[test]
    fn the_wrong_kind_is_refused() {
        let text = file("error-handling").replace(KIND, "errwise-policy");
        let error = load(&text).unwrap_err().to_string();
        assert!(error.contains(KIND), "{error}");
    }

    #[test]
    fn a_typo_in_a_field_is_refused_rather_than_ignored() {
        let text = file("error-handling").replace("idiom_hints:", "idiom_hint:");
        assert!(RuleFile::from_yaml(&text).is_err());
    }

    #[test]
    fn the_rendered_block_carries_the_statement_the_idioms_and_the_twin() {
        let parsed = load(&file("error-handling")).unwrap();
        let loaded = LoadedRules {
            path: PathBuf::from("rules/error-handling.yaml"),
            sha256: "sha256:0".into(),
            file: parsed,
        };
        let block = loaded.render();
        assert!(block.contains("### R1 (blocking)"));
        assert!(block.contains("must not silently substitute a default"));
        assert!(block.contains("Idioms this rule is about"));
        assert!(block.contains("Known benign"));
        assert!(block.contains("src/config.rs:245-260"));
        assert!(block.contains("### R2 (blocking)"));
        assert_eq!(
            loaded.summary(),
            "2 rule(s), 1 able to block, 1 wanting to block without an anchor"
        );
    }

    struct OneFile(&'static str);

    impl Source for OneFile {
        fn read(&self, path: &str) -> anyhow::Result<Option<Vec<u8>>> {
            Ok((path == "src/config.rs").then(|| self.0.as_bytes().to_vec()))
        }
    }

    fn loaded() -> LoadedRules {
        LoadedRules {
            path: PathBuf::from("rules/error-handling.yaml"),
            sha256: "sha256:0".into(),
            file: load(&file("error-handling")).unwrap(),
        }
    }

    #[test]
    fn a_blocking_rule_blocks_only_where_its_idiom_occurs() {
        let rules = loaded();
        let source = OneFile("a\nb\n    .parse().ok()\n");
        // The idiom is on line 3, and the finding points at line 3.
        let gate = rules.gate_for(Some("R1"), "src/config.rs", 3, 3, &source);
        assert!(gate.blocks());
        assert_eq!(gate.anchor.hint.as_deref(), Some(".parse().ok()"));
        assert_eq!(gate.anchor.line, Some(3));
    }

    #[test]
    fn the_same_rule_does_not_block_on_lines_that_do_not_carry_the_idiom() {
        let rules = loaded();
        let source = OneFile("a\nb\n    .parse().ok()\n");
        let gate = rules.gate_for(Some("R1"), "src/config.rs", 1, 1, &source);
        assert!(!gate.blocks());
        assert!(gate.anchor.reason.is_some());
    }

    #[test]
    fn a_blocking_rule_without_an_idiom_cannot_block() {
        let rules = loaded();
        let source = OneFile("anything\n");
        let gate = rules.gate_for(Some("R2"), "src/config.rs", 1, 1, &source);
        assert_eq!(gate.disposition, Disposition::Blocking);
        assert!(!gate.blocks());
        assert!(gate.anchor.reason.unwrap().contains("names no idiom"));
    }

    #[test]
    fn an_unknown_rule_id_advises_rather_than_blocking() {
        let rules = loaded();
        let source = OneFile("anything\n");
        let gate = rules.gate_for(Some("R-typo"), "src/config.rs", 1, 1, &source);
        assert!(gate.rule_id.is_none());
        assert_eq!(gate.disposition, Disposition::Advisory);
        assert!(!gate.blocks());
        assert!(gate.anchor.reason.unwrap().contains("R-typo"));
    }

    #[test]
    fn a_finding_that_names_no_rule_advises() {
        let rules = loaded();
        let source = OneFile("anything\n");
        let gate = rules.gate_for(None, "src/config.rs", 1, 1, &source);
        assert!(!gate.blocks());
        assert!(gate.anchor.reason.unwrap().contains("names no rule"));
    }

    #[test]
    fn applying_the_rules_appends_them_after_the_builtin_prompt() {
        let parsed = load(&file("error-handling")).unwrap();
        let loaded = LoadedRules {
            path: PathBuf::from("rules/error-handling.yaml"),
            sha256: "sha256:0".into(),
            file: parsed,
        };
        let profile = ReviewScope::ErrorHandling.profile();
        let prompt = loaded.apply_to(ReviewPrompt::builtin(profile));
        assert!(prompt.text.starts_with(profile.prompt.trim_end()));
        assert!(prompt.text.contains("## Project review rules"));
        assert!(prompt.text.contains("### R1 (blocking)"));
        assert_eq!(prompt.id, "error-handling-v3+rules");
    }
}
