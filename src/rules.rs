//! The rule file: what `review` applies.
//!
//! A rule file is the project's own review rules, written down once and applied
//! on every run. The rules are prose — the model applies them, because a review
//! rule is a judgement about code and not a pattern to match — and each one
//! carries what the gate needs: a disposition.
//!
//! The design is in `docs/Legacy/rule-lifecycle.md`. Two properties matter here:
//!
//! - **The run sets the default, and it is blocking unless asked otherwise.**
//!   A finding takes its rule's disposition; a rule that names none, a finding
//!   that names no known rule, and a finding outside `applies_to` take the
//!   run's default disposition (`--default-disposition`). With the default
//!   `blocking`, a rule can only downgrade a finding to advisory; with
//!   `advisory`, a rule can only upgrade one to blocking. Nothing about the
//!   source lines changes the decision.
//! - **The file is the contract.** `review` refuses a rule file whose scope does
//!   not match, whose ids repeat, or whose statement is empty, because a run
//!   that silently applied the wrong rules is worse than no run.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::model::Gate;
use crate::scope::{ReviewPrompt, ReviewScope};

/// `kind` every rule file must declare.
pub const KIND: &str = "errwise-rules";

/// Whether a rule's findings block the gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum Disposition {
    /// The finding stops the gate. The default.
    #[default]
    Blocking,
    /// The finding is reported and does not stop anything.
    Advisory,
}

impl Disposition {
    pub fn as_str(self) -> &'static str {
        match self {
            Disposition::Blocking => "blocking",
            Disposition::Advisory => "advisory",
        }
    }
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
    /// `None` when the rule names no disposition: it then follows the run's
    /// default disposition.
    #[serde(rename = "default", default, skip_serializing_if = "Option::is_none")]
    pub disposition: Option<Disposition>,
    /// The taxonomy a derivation came from. Used to measure the rule against the
    /// gym answer key and to group a report; never read for a decision.
    #[serde(default)]
    pub gym_labels: Vec<String>,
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
    /// The disposition this rule's findings get when the run's default is
    /// `default`: the rule's own, if it names one.
    pub fn disposition_or(&self, default: Disposition) -> Disposition {
        self.disposition.unwrap_or(default)
    }

    /// Whether this rule's findings block under the run default `default`.
    pub fn can_block(&self, default: Disposition) -> bool {
        self.disposition_or(default) == Disposition::Blocking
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
        if let Err(error) = crate::review::build_globs(&self.applies_to) {
            bail!("rule file `applies_to` has an invalid glob: {error:#}");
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
}

/// A rule file as a run uses it: where it came from, its digest, its content,
/// and the run's default disposition it is applied with.
#[derive(Debug, Clone)]
pub struct LoadedRules {
    pub path: PathBuf,
    pub sha256: String,
    pub file: RuleFile,
    /// What a finding gets when no rule decides it. `Blocking` unless the run
    /// asked for `--default-disposition advisory`.
    pub default: Disposition,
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
            default: Disposition::Blocking,
        })
    }

    /// The same rules, applied with another default disposition.
    pub fn with_default(mut self, default: Disposition) -> Self {
        self.default = default;
        self
    }

    /// The rules as the prompt text the model applies.
    pub fn render(&self) -> String {
        let mut out = String::new();
        out.push_str("## Project review rules\n\n");
        out.push_str(
            "The rules below are this project's own. Apply them to the code under review, in \
             addition to the guidance above. A rule marked `blocking` is one this project has \
             decided must not ship; a rule marked `advisory` is reported and does not block.\n",
        );
        out.push_str(&match self.default {
            Disposition::Blocking => "\nGive every finding the `rule_id` of the rule it is an \
                 instance of. A finding blocks the build unless its rule is marked `advisory`; a \
                 finding whose `rule_id` is unknown, or which names no rule at all, blocks too. \
                 Blocking is the default.\n"
                .to_string(),
            Disposition::Advisory => "\nGive every finding the `rule_id` of the rule it is an \
                 instance of. A finding blocks the build only if its rule is marked `blocking`; a \
                 finding whose `rule_id` is unknown, or which names no rule at all, is advisory. \
                 Advisory is the default.\n"
                .to_string(),
        });
        out.push_str(&format!(
            "\nThese rules govern files matching {}. A finding in any other file is {} \
             whatever rule it names.\n",
            self.file
                .applies_to
                .iter()
                .map(|glob| format!("`{glob}`"))
                .collect::<Vec<_>>()
                .join(", "),
            self.default.as_str()
        ));
        for rule in &self.file.rules {
            let label = rule.disposition_or(self.default).as_str();
            out.push_str(&format!(
                "\n### {} ({label})\n{}\n",
                rule.id,
                rule.statement.trim()
            ));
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

    /// Whether `path` is one of the files this rule file governs.
    pub fn applies_to(&self, path: &str) -> bool {
        // The globs compiled when the file was loaded, so they cannot fail here;
        // if they somehow did, the file governs nothing and every finding
        // blocks, which is the safe side.
        crate::review::build_globs(&self.file.applies_to)
            .map(|globs| globs.is_match(path))
            .unwrap_or(false)
    }

    /// The gate decision for one finding.
    ///
    /// The run's default decides unless a rule says otherwise: a finding that
    /// names no rule, names one the file does not contain, or sits in a file
    /// outside the rule file's `applies_to`, is not routed by anything and
    /// takes the default (blocking, unless the run asked for advisory). So
    /// does a finding of a rule that names no disposition.
    pub fn gate_for(&self, claimed: Option<&str>, path: &str) -> Gate {
        let unrouted = Gate {
            rule_id: None,
            disposition: self.default,
            damage: None,
        };
        if !self.applies_to(path) {
            return unrouted;
        }
        let Some(rule) = claimed.and_then(|id| self.rule(id)) else {
            return unrouted;
        };
        Gate {
            rule_id: Some(rule.id.clone()),
            disposition: rule.disposition_or(self.default),
            damage: None,
        }
    }

    /// The gate decision for a finding several runs reported, from the rule
    /// each of them named.
    ///
    /// The model names the rule, and a single run could open the gate by
    /// naming an advisory rule for a defect that belongs to a blocking one. With
    /// several runs, an advisory decision needs every run that saw the finding
    /// to name an advisory rule: one run that names a blocking rule, an unknown
    /// one or none at all keeps the finding blocking. A disagreement never
    /// lowers the gate.
    pub fn gate_for_claims(&self, claims: &[Option<&str>], path: &str) -> Gate {
        let gates: Vec<Gate> = claims
            .iter()
            .map(|claim| self.gate_for(*claim, path))
            .collect();
        match gates.iter().find(|gate| gate.blocks()) {
            Some(blocking) => blocking.clone(),
            None => gates.into_iter().next().unwrap_or(Gate {
                rule_id: None,
                disposition: self.default,
                damage: None,
            }),
        }
    }

    /// One line for the run log: how many rules, and how many of each
    /// disposition.
    pub fn summary(&self) -> String {
        let blocking = self.blocking_rules();
        let advisory = self.file.rules.len() - blocking;
        format!(
            "{} rule(s), {blocking} blocking, {advisory} advisory; default {}",
            self.file.rules.len(),
            self.default.as_str()
        )
    }

    /// How many rules' findings block under this run's default.
    pub fn blocking_rules(&self) -> usize {
        self.file
            .rules
            .iter()
            .filter(|rule| rule.can_block(self.default))
            .count()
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
    statement: A rule this project reports but does not block on.
    default: advisory
"#
        )
    }

    fn load(text: &str) -> Result<RuleFile> {
        let parsed = RuleFile::from_yaml(text)?;
        parsed.validate(ReviewScope::ErrorHandling)?;
        Ok(parsed)
    }

    #[test]
    fn a_valid_file_loads_and_each_rule_carries_its_disposition() {
        let parsed = load(&file("error-handling")).unwrap();
        assert_eq!(parsed.rules.len(), 2);
        assert!(parsed.rules[0].can_block(Disposition::Blocking));
        assert_eq!(parsed.rules[0].disposition, Some(Disposition::Blocking));
        // An advisory rule is reported and does not block.
        assert!(!parsed.rules[1].can_block(Disposition::Blocking));
        assert_eq!(parsed.rules[1].disposition, Some(Disposition::Advisory));
        // A rule's own disposition wins over the run default either way.
        assert!(parsed.rules[0].can_block(Disposition::Advisory));
        assert!(!parsed.rules[1].can_block(Disposition::Blocking));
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
        let text = file("error-handling").replace("default:", "defualt:");
        assert!(RuleFile::from_yaml(&text).is_err());
    }

    #[test]
    fn the_rendered_block_carries_the_statement_and_the_twin() {
        let parsed = load(&file("error-handling")).unwrap();
        let loaded = LoadedRules {
            path: PathBuf::from("rules/error-handling.yaml"),
            sha256: "sha256:0".into(),
            file: parsed,
            default: Disposition::Blocking,
        };
        let block = loaded.render();
        assert!(block.contains("### R1 (blocking)"));
        assert!(block.contains("must not silently substitute a default"));
        assert!(block.contains("Known benign"));
        assert!(block.contains("src/config.rs:245-260"));
        assert!(block.contains("### R2 (advisory)"));
        assert_eq!(
            loaded.summary(),
            "2 rule(s), 1 blocking, 1 advisory; default blocking"
        );
    }

    fn loaded() -> LoadedRules {
        LoadedRules {
            path: PathBuf::from("rules/error-handling.yaml"),
            sha256: "sha256:0".into(),
            file: load(&file("error-handling")).unwrap(),
            default: Disposition::Blocking,
        }
    }

    /// A rule file whose R3 names no disposition.
    fn with_open_rule() -> LoadedRules {
        let text = format!(
            "{}  - id: R3\n    statement: A rule that leaves its disposition to the run.\n",
            file("error-handling")
        );
        LoadedRules {
            path: PathBuf::from("rules/error-handling.yaml"),
            sha256: "sha256:0".into(),
            file: load(&text).unwrap(),
            default: Disposition::Blocking,
        }
    }

    #[test]
    fn a_rule_without_a_disposition_follows_the_run_default() {
        let blocking = with_open_rule();
        assert_eq!(blocking.file.rules[2].disposition, None);
        assert!(blocking.gate_for(Some("R3"), "src/lib.rs").blocks());
        let advisory = with_open_rule().with_default(Disposition::Advisory);
        let gate = advisory.gate_for(Some("R3"), "src/lib.rs");
        assert!(!gate.blocks());
        assert_eq!(gate.rule_id.as_deref(), Some("R3"));
        assert!(advisory.render().contains("### R3 (advisory)"));
        assert_eq!(advisory.blocking_rules(), 1);
    }

    #[test]
    fn under_an_advisory_default_only_a_blocking_rule_blocks() {
        let rules = loaded().with_default(Disposition::Advisory);
        let path = "src/lib.rs";
        assert!(rules.gate_for(Some("R1"), path).blocks());
        assert!(!rules.gate_for(Some("R2"), path).blocks());
        // Unrouted findings take the default.
        assert!(!rules.gate_for(Some("R-typo"), path).blocks());
        assert!(!rules.gate_for(None, path).blocks());
        assert!(!rules.gate_for(Some("R1"), "tools/build.py").blocks());
        // One run naming the blocking rule still keeps the finding blocking.
        assert!(rules.gate_for_claims(&[None, Some("R1")], path).blocks());
        assert!(!rules.gate_for_claims(&[None, Some("R2")], path).blocks());
        assert!(!rules.gate_for_claims(&[], path).blocks());
        let prompt = rules.render();
        assert!(prompt.contains("Advisory is the default"), "{prompt}");
        assert!(!prompt.contains("Blocking is the default"), "{prompt}");
    }

    #[test]
    fn a_rule_without_a_disposition_is_written_back_without_one() {
        let rules = with_open_rule();
        let yaml = serde_yaml::to_string(&rules.file).unwrap();
        let reread = RuleFile::from_yaml(&yaml).unwrap();
        assert_eq!(reread.rules[2].disposition, None);
        assert_eq!(reread.rules[0].disposition, Some(Disposition::Blocking));
    }

    #[test]
    fn a_blocking_rule_blocks() {
        let rules = loaded();
        let gate = rules.gate_for(Some("R1"), "src/lib.rs");
        assert!(gate.blocks());
        assert_eq!(gate.rule_id.as_deref(), Some("R1"));
        assert_eq!(gate.disposition, Disposition::Blocking);
    }

    #[test]
    fn an_advisory_rule_is_reported_and_does_not_block() {
        let rules = loaded();
        let gate = rules.gate_for(Some("R2"), "src/lib.rs");
        assert!(!gate.blocks());
        assert_eq!(gate.disposition, Disposition::Advisory);
    }

    #[test]
    fn an_unknown_rule_id_blocks_by_default() {
        let rules = loaded();
        let gate = rules.gate_for(Some("R-typo"), "src/lib.rs");
        assert!(gate.rule_id.is_none());
        assert_eq!(gate.disposition, Disposition::Blocking);
        assert!(gate.blocks());
    }

    #[test]
    fn a_finding_that_names_no_rule_blocks_by_default() {
        let rules = loaded();
        let gate = rules.gate_for(None, "src/lib.rs");
        assert_eq!(gate.disposition, Disposition::Blocking);
        assert!(gate.blocks());
    }

    #[test]
    fn an_advisory_rule_does_not_reach_outside_applies_to() {
        let rules = loaded();
        // The file governs `**/*.rs`; a Python finding is not routed by it.
        let gate = rules.gate_for(Some("R2"), "tools/build.py");
        assert!(gate.blocks());
        assert!(gate.rule_id.is_none());
    }

    #[test]
    fn an_invalid_applies_to_glob_is_refused() {
        let text = file("error-handling").replace("[\"**/*.rs\"]", "[\"src/[\"]");
        let error = load(&text).unwrap_err();
        assert!(format!("{error:#}").contains("applies_to"), "{error:#}");
    }

    #[test]
    fn every_run_must_name_an_advisory_rule_to_open_the_gate() {
        let rules = loaded();
        let path = "src/lib.rs";
        assert!(!rules
            .gate_for_claims(&[Some("R2"), Some("R2")], path)
            .blocks());
        let mixed = rules.gate_for_claims(&[Some("R2"), Some("R1"), Some("R2")], path);
        assert!(mixed.blocks());
        assert_eq!(mixed.rule_id.as_deref(), Some("R1"));
        assert!(rules.gate_for_claims(&[Some("R2"), None], path).blocks());
        assert!(rules.gate_for_claims(&[], path).blocks());
    }

    #[test]
    fn applying_the_rules_appends_them_after_the_builtin_prompt() {
        let parsed = load(&file("error-handling")).unwrap();
        let loaded = LoadedRules {
            path: PathBuf::from("rules/error-handling.yaml"),
            sha256: "sha256:0".into(),
            file: parsed,
            default: Disposition::Blocking,
        };
        let profile = ReviewScope::ErrorHandling.profile();
        let prompt = loaded.apply_to(ReviewPrompt::builtin(profile));
        assert!(prompt.text.starts_with(profile.prompt.trim_end()));
        assert!(prompt.text.contains("## Project review rules"));
        assert!(prompt.text.contains("### R1 (blocking)"));
        assert_eq!(prompt.id, "error-handling-v3+rules");
    }
}
