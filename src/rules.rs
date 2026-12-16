//! The rule file: what `review` applies.
//!
//! A rule file is the project's own review rules, written down once and applied
//! on every run. The rules are prose — the model applies them, because a review
//! rule is a judgement about code and not a pattern to match — and each one may
//! carry what the gate needs: the damage its findings do.
//!
//! The design is in `docs/Legacy/rule-lifecycle.md`. Two properties matter here:
//!
//! - **A rule can only raise.** A rule that names a damage category
//!   (`damage: data_loss`, …) makes its findings blocking, whatever the damage
//!   pass says. A rule without one, a finding that names no known rule, and a
//!   finding outside `applies_to` leave the decision to the damage pass. No
//!   rule can lower a finding the damage pass found damaging.
//! - **The file is the contract.** `review` refuses a rule file whose scope does
//!   not match, whose ids repeat, or whose statement is empty, because a run
//!   that silently applied the wrong rules is worse than no run.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::model::{Damage, Gate};
use crate::scope::{ReviewPrompt, ReviewScope};

/// `kind` every rule file must declare.
pub const KIND: &str = "errwise-rules";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RuleFile {
    pub kind: String,
    pub version: u32,
    pub scope: String,
    /// Globs the file governs. A rule file for Rust is not applied to another
    /// language's files.
    pub applies_to: Vec<String>,
    /// Damage categories this project adds to the built-in ones
    /// ([`Damage::DAMAGING`]). The damage pass offers them, before the
    /// built-in ones, and a rule may name them under `damage:`. Every one of
    /// them is damage, so a finding classified as one blocks.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub damage_categories: Vec<DamageCategory>,
    /// What the damage pass should know about code this file governs: facts of
    /// the language, the build or the project that decide whether a failure
    /// happens in normal use ("an `assert` is compiled out with `NDEBUG`").
    /// The damage pass reads them for a finding in a file matching
    /// `applies_to`; it still decides itself. Notes never lower a rule's damage.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub damage_notes: Vec<String>,
    /// Trigger classes that may block in the files this rule file governs, in
    /// addition to [`Damage::DEFAULT_BLOCKING_TRIGGERS`]: `environment_fault`
    /// for a backup tool, where a full disk is everyday. They can only widen
    /// the gate, like every other part of a rule file.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocking_triggers: Vec<String>,
    #[serde(default)]
    pub rules: Vec<Rule>,
}

/// `scope` of a rule file that holds for every review scope, like a
/// language's standard rule file.
pub const ANY_SCOPE: &str = "any";

/// The standard rule files errwise carries, by name: `--rules builtin:<name>`.
pub const BUILTIN: &[(&str, &str)] = &[("c", include_str!("../rules/c.yaml"))];

/// The prefix that names a standard rule file instead of a path.
pub const BUILTIN_PREFIX: &str = "builtin:";

/// A damage category a rule file adds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DamageCategory {
    /// Lower snake case, like the built-in ones: `privilege_escalation`.
    pub id: String,
    /// What the damage is, as the damage pass is told it: what the user or
    /// the caller finds afterwards.
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub id: String,
    /// The rule as prose. This is what the model applies.
    pub statement: String,
    /// The damage this rule's findings do: one of [`Damage::DAMAGING`] or of
    /// the file's own `damage_categories`. A rule that names one makes its
    /// findings blocking; `None` leaves the decision to the damage pass.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub damage: Option<String>,
    /// `default: blocking|advisory`, which errwise 0.9 removed. Read only so the
    /// file can be refused with a message that says what to write instead.
    #[serde(rename = "default", default, skip_serializing)]
    pub legacy_default: Option<serde_yaml::Value>,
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
    /// Whether the rule alone makes its findings blocking. The category was
    /// checked when the file was loaded, so any category is damage.
    pub fn blocks(&self) -> bool {
        self.damage.is_some()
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
        for rule in &file.rules {
            if rule.legacy_default.is_some() {
                bail!(
                    "rule `{}` uses `default:`, which errwise 0.9 removed: a rule no \
                     longer says blocking or advisory. Write `damage: <category>` \
                     (one of {}) to make its findings blocking, or drop the line to let \
                     the damage pass decide",
                    rule.id,
                    Damage::DAMAGING.join(", ")
                );
            }
        }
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
        if self.scope != scope.as_str() && self.scope != ANY_SCOPE {
            bail!(
                "rule file scope is `{}`, but this run reviews `{}`",
                self.scope,
                scope.as_str()
            );
        }
        if self.applies_to.is_empty() {
            bail!("rule file needs at least one `applies_to` glob");
        }
        if self.rules.is_empty()
            && self.damage_notes.is_empty()
            && self.damage_categories.is_empty()
            && self.blocking_triggers.is_empty()
        {
            bail!(
                "rule file has no rules, no damage notes, no damage categories and no \
                 blocking triggers"
            );
        }
        if self.damage_notes.iter().any(|note| note.trim().is_empty()) {
            bail!("rule file has an empty damage note");
        }
        let mut triggers = BTreeSet::new();
        for class in &self.blocking_triggers {
            if !Damage::TRIGGER_CLASSES.contains(&class.as_str()) {
                bail!(
                    "blocking trigger `{class}` is not a trigger class; it must be one of {}",
                    Damage::TRIGGER_CLASSES.join(", ")
                );
            }
            if !triggers.insert(class.as_str()) {
                bail!("duplicate blocking trigger `{class}`");
            }
        }
        let mut categories = BTreeSet::new();
        for category in &self.damage_categories {
            let id = category.id.as_str();
            let well_formed = id.starts_with(|c: char| c.is_ascii_lowercase())
                && id
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
            if !well_formed {
                bail!(
                    "damage category `{id}` must be lower snake case, like `privilege_escalation`"
                );
            }
            if Damage::DAMAGING.contains(&id) || matches!(id, "none" | "unsure" | "error") {
                bail!("damage category `{id}` is built in; give the project's own category another id");
            }
            if !categories.insert(id) {
                bail!("duplicate damage category `{id}`");
            }
            if category.description.trim().is_empty() {
                bail!("damage category `{id}` has an empty description");
            }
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
            if let Some(category) = &rule.damage {
                if !self.is_damage_category(category) {
                    bail!(
                        "rule `{}` names damage `{category}`; it must be one of {}, or \
                         left out to let the damage pass decide",
                        rule.id,
                        self.damage_category_ids().join(", ")
                    );
                }
            }
        }
        Ok(())
    }

    /// Every damage category a finding of this file can block for: the
    /// file's own first, in its order, then the built-in ones.
    pub fn damage_category_ids(&self) -> Vec<&str> {
        self.damage_categories
            .iter()
            .map(|category| category.id.as_str())
            .chain(Damage::DAMAGING)
            .collect()
    }

    /// Whether `category` is one of [`Self::damage_category_ids`].
    pub fn is_damage_category(&self, category: &str) -> bool {
        self.damage_category_ids().contains(&category)
    }
}

/// One rule file as a run uses it: where it came from, its digest and its
/// content.
#[derive(Debug, Clone)]
pub struct RuleSource {
    /// The path, or `builtin:<name>` for a standard rule file.
    pub path: PathBuf,
    pub sha256: String,
    pub file: RuleFile,
}

impl RuleSource {
    /// Read a rule file, or a standard one named `builtin:<name>`, for a run
    /// of `scope`; `None` takes the scope the file declares.
    pub fn load(path: &Path, scope: Option<ReviewScope>) -> Result<Self> {
        let name = path.to_string_lossy();
        let text = match name.strip_prefix(BUILTIN_PREFIX) {
            Some(builtin) => BUILTIN
                .iter()
                .find(|(id, _)| *id == builtin)
                .map(|(_, text)| text.to_string())
                .with_context(|| {
                    format!(
                        "no standard rule file `{name}`; errwise carries {}",
                        BUILTIN
                            .iter()
                            .map(|(id, _)| format!("`{BUILTIN_PREFIX}{id}`"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                })?,
            None => std::fs::read_to_string(path)
                .with_context(|| format!("read rule file {}", path.display()))?,
        };
        let file =
            RuleFile::from_yaml(&text).with_context(|| format!("rule file {}", path.display()))?;
        let scope = match scope {
            Some(scope) => scope,
            None if file.scope == ANY_SCOPE => ReviewScope::default(),
            None => serde_yaml::from_str(&file.scope).with_context(|| {
                format!(
                    "rule file {}: unknown scope `{}`",
                    path.display(),
                    file.scope
                )
            })?,
        };
        file.validate(scope)
            .with_context(|| format!("rule file {}", path.display()))?;
        Ok(Self {
            path: path.to_path_buf(),
            sha256: format!("sha256:{}", crate::hash::sha256_hex(text.as_bytes())),
            file,
        })
    }

    /// Whether `path` is one of the files this rule file governs.
    pub fn applies_to(&self, path: &str) -> bool {
        // The globs compiled when the file was loaded, so they cannot fail here;
        // if they somehow did, the file governs nothing and the damage pass
        // alone decides, which is the safe side.
        crate::review::build_globs(&self.file.applies_to)
            .map(|globs| globs.is_match(path))
            .unwrap_or(false)
    }
}

/// The rule files a run applies, in the order `--rules` named them: a
/// language's standard file and the project's own, for example.
#[derive(Debug, Clone)]
pub struct LoadedRules {
    pub sources: Vec<RuleSource>,
}

impl LoadedRules {
    /// One rule file.
    pub fn load(path: &Path, scope: ReviewScope) -> Result<Self> {
        Self::load_all(&[path.to_path_buf()], Some(scope))
    }

    /// Several rule files, applied together. A rule id or a damage category
    /// may appear in only one of them: a finding names a rule by its id, and
    /// two rules behind one id would make the gate depend on file order.
    /// `scope` is the run's; `None`, as `errwise damage` has no run scope,
    /// takes the scope each file declares.
    pub fn load_all(paths: &[PathBuf], scope: Option<ReviewScope>) -> Result<Self> {
        if paths.is_empty() {
            bail!("no rule file given");
        }
        let mut sources: Vec<RuleSource> = Vec::new();
        for path in paths {
            if sources.iter().any(|source| source.path == *path) {
                bail!("rule file {} is given twice", path.display());
            }
            sources.push(RuleSource::load(path, scope)?);
        }
        let mut ids: BTreeSet<&str> = BTreeSet::new();
        let mut categories: BTreeSet<&str> = BTreeSet::new();
        for source in &sources {
            for rule in &source.file.rules {
                if !ids.insert(rule.id.as_str()) {
                    bail!(
                        "rule `{}` is in more than one rule file; give it another id in {}",
                        rule.id,
                        source.path.display()
                    );
                }
            }
            for category in &source.file.damage_categories {
                if !categories.insert(category.id.as_str()) {
                    bail!(
                        "damage category `{}` is in more than one rule file; give it another \
                         id in {}",
                        category.id,
                        source.path.display()
                    );
                }
            }
        }
        Ok(Self { sources })
    }

    /// The rule files' paths, for the run log.
    pub fn display(&self) -> String {
        self.sources
            .iter()
            .map(|source| source.path.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Every rule of every file, in file order.
    pub fn rules(&self) -> impl Iterator<Item = &Rule> {
        self.sources
            .iter()
            .flat_map(|source| source.file.rules.iter())
    }

    /// The damage categories every file adds, in file order.
    pub fn damage_categories(&self) -> Vec<DamageCategory> {
        self.sources
            .iter()
            .flat_map(|source| source.file.damage_categories.iter().cloned())
            .collect()
    }

    /// The damage notes, with the globs of the file that carries them.
    pub fn damage_notes(&self) -> Vec<DamageNotes> {
        self.sources
            .iter()
            .filter(|source| !source.file.damage_notes.is_empty())
            .map(|source| DamageNotes {
                applies_to: source.file.applies_to.clone(),
                notes: source.file.damage_notes.clone(),
            })
            .collect()
    }

    /// The trigger classes each file adds, with the globs of that file.
    pub fn blocking_triggers(&self) -> Vec<BlockingTriggers> {
        self.sources
            .iter()
            .filter(|source| !source.file.blocking_triggers.is_empty())
            .map(|source| BlockingTriggers {
                applies_to: source.file.applies_to.clone(),
                classes: source.file.blocking_triggers.clone(),
            })
            .collect()
    }

    /// The rules as the prompt text the model applies.
    pub fn render(&self) -> String {
        let mut out = String::new();
        out.push_str("## Project review rules\n\n");
        out.push_str(
            "The rules below are this project's own. Apply them to the code under review, in \
             addition to the guidance above. A rule that names a damage category is one this \
             project has decided must not ship: its findings block. A rule without one blocks \
             only when the finding does real damage in normal use.\n",
        );
        out.push_str(
            "\nGive every finding the `rule_id` of the rule it is an instance of, or none if no \
             rule fits.\n",
        );
        for source in &self.sources {
            if source.file.rules.is_empty() {
                continue;
            }
            out.push_str(&format!(
                "\nThese rules govern files matching {}. In any other file a finding is judged \
                 by its damage alone, whatever rule it names.\n",
                source
                    .file
                    .applies_to
                    .iter()
                    .map(|glob| format!("`{glob}`"))
                    .collect::<Vec<_>>()
                    .join(", "),
            ));
            for rule in &source.file.rules {
                match &rule.damage {
                    Some(category) => out.push_str(&format!(
                        "\n### {} (damage: {category})\n{}\n",
                        rule.id,
                        rule.statement.trim()
                    )),
                    None => {
                        out.push_str(&format!("\n### {}\n{}\n", rule.id, rule.statement.trim()))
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
        }
        out.trim_end().to_string()
    }

    /// The prompt a run sends: the built-in text, the user's extension if any,
    /// then the rules. The order is the order of authority: the rules may add to
    /// the built-in contract, never replace it. Files without rules add
    /// nothing to it.
    pub fn apply_to(&self, prompt: ReviewPrompt) -> ReviewPrompt {
        if self.rules().next().is_none() {
            return prompt;
        }
        let mut prompt = prompt;
        prompt.text = format!("{}\n\n{}\n", prompt.text.trim_end(), self.render());
        prompt.id = format!("{}+rules", prompt.id);
        prompt
    }

    /// The rule with this id, and the file that carries it.
    fn find(&self, id: &str) -> Option<(&RuleSource, &Rule)> {
        self.sources.iter().find_map(|source| {
            source
                .file
                .rules
                .iter()
                .find(|rule| rule.id == id)
                .map(|rule| (source, rule))
        })
    }

    /// The rule with this id, if a file has it.
    pub fn rule(&self, id: &str) -> Option<&Rule> {
        self.find(id).map(|(_, rule)| rule)
    }

    /// The rule side of the gate for one finding.
    ///
    /// A finding that names no rule, names one no file contains, or sits in a
    /// file outside the `applies_to` of the rule's file, is not routed: it gets
    /// no rule and no category, and the damage pass alone decides.
    pub fn gate_for(&self, claimed: Option<&str>, path: &str) -> Gate {
        let unrouted = Gate {
            rule_id: None,
            damage: None,
        };
        let Some((source, rule)) = claimed.and_then(|id| self.find(id)) else {
            return unrouted;
        };
        if !source.applies_to(path) {
            return unrouted;
        }
        Gate {
            rule_id: Some(rule.id.clone()),
            damage: rule.damage.clone(),
        }
    }

    /// The rule side of the gate for a finding several runs reported, from the
    /// rule each of them named.
    ///
    /// A rule can only raise, so one run naming a rule with a damage category
    /// is enough: a disagreement never lowers the gate. Otherwise the first
    /// routed rule is kept for the report.
    pub fn gate_for_claims(&self, claims: &[Option<&str>], path: &str) -> Gate {
        let gates: Vec<Gate> = claims
            .iter()
            .map(|claim| self.gate_for(*claim, path))
            .collect();
        if let Some(blocking) = gates.iter().find(|gate| gate.blocks()) {
            return blocking.clone();
        }
        if let Some(routed) = gates.iter().find(|gate| gate.rule_id.is_some()) {
            return routed.clone();
        }
        Gate {
            rule_id: None,
            damage: None,
        }
    }

    /// One line for the run log: how many rules, how many name a damage
    /// category, and how many damage notes the files carry.
    pub fn summary(&self) -> String {
        let notes: usize = self
            .sources
            .iter()
            .map(|source| source.file.damage_notes.len())
            .sum();
        let mut line = format!(
            "{} rule(s), {} with a damage category",
            self.rules().count(),
            self.blocking_rules()
        );
        if notes > 0 {
            line.push_str(&format!(", {notes} damage note(s)"));
        }
        let mut triggers: Vec<&str> = Vec::new();
        for class in self
            .sources
            .iter()
            .flat_map(|source| source.file.blocking_triggers.iter())
        {
            if !triggers.contains(&class.as_str()) {
                triggers.push(class);
            }
        }
        if !triggers.is_empty() {
            line.push_str(&format!(", blocking triggers + {}", triggers.join(", ")));
        }
        line
    }

    /// How many rules name a damage category, so their findings block.
    pub fn blocking_rules(&self) -> usize {
        self.rules().filter(|rule| rule.blocks()).count()
    }
}

/// The damage notes of one rule file and the files they speak about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DamageNotes {
    pub applies_to: Vec<String>,
    pub notes: Vec<String>,
}

impl DamageNotes {
    /// Whether these notes speak about `path`.
    pub fn applies_to(&self, path: &str) -> bool {
        crate::review::build_globs(&self.applies_to)
            .map(|globs| globs.is_match(path))
            .unwrap_or(false)
    }
}

/// The trigger classes one rule file lets block, and the files it governs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockingTriggers {
    pub applies_to: Vec<String>,
    pub classes: Vec<String>,
}

impl BlockingTriggers {
    /// Whether `class` may block for a finding in `path`: one of the default
    /// classes, or one a rule file governing `path` adds.
    pub fn allows(all: &[BlockingTriggers], class: &str, path: &str) -> bool {
        Damage::DEFAULT_BLOCKING_TRIGGERS.contains(&class)
            || all.iter().any(|triggers| {
                triggers.classes.iter().any(|allowed| allowed == class)
                    && crate::review::build_globs(&triggers.applies_to)
                        .map(|globs| globs.is_match(path))
                        .unwrap_or(false)
            })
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
    damage: silent_failure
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
    statement: A rule whose findings the damage pass decides.
"#
        )
    }

    fn load(text: &str) -> Result<RuleFile> {
        let parsed = RuleFile::from_yaml(text)?;
        parsed.validate(ReviewScope::ErrorHandling)?;
        Ok(parsed)
    }

    #[test]
    fn a_valid_file_loads_and_each_rule_carries_its_damage() {
        let parsed = load(&file("error-handling")).unwrap();
        assert_eq!(parsed.rules.len(), 2);
        assert_eq!(parsed.rules[0].damage.as_deref(), Some("silent_failure"));
        assert!(parsed.rules[0].blocks());
        assert_eq!(parsed.rules[1].damage, None);
        assert!(!parsed.rules[1].blocks());
    }

    #[test]
    fn the_removed_default_field_is_refused_with_what_to_write_instead() {
        for old in ["blocking", "advisory"] {
            let text = file("error-handling")
                .replace("damage: silent_failure", &format!("default: {old}"));
            let error = RuleFile::from_yaml(&text).unwrap_err().to_string();
            assert!(error.contains("`default:`"), "{error}");
            assert!(error.contains("damage: <category>"), "{error}");
        }
    }

    fn with_project_category(extra: &str) -> String {
        file("error-handling").replace(
            "applies_to: [\"**/*.rs\"]\n",
            &format!(
                "applies_to: [\"**/*.rs\"]\ndamage_categories:\n  - id: privilege_escalation\n    \
                 description: a user gains rights the policy does not grant\n{extra}"
            ),
        )
    }

    #[test]
    fn a_rule_file_may_add_damage_categories_and_name_them() {
        let text = with_project_category("")
            .replace("damage: silent_failure", "damage: privilege_escalation");
        let parsed = load(&text).unwrap();
        assert_eq!(parsed.damage_categories.len(), 1);
        assert_eq!(
            parsed.damage_category_ids(),
            vec![
                "privilege_escalation",
                "data_corruption",
                "data_loss",
                "crash",
                "hang",
                "silent_failure"
            ]
        );
        assert!(parsed.rules[0].blocks());
        let yaml = serde_yaml::to_string(&parsed).unwrap();
        assert_eq!(RuleFile::from_yaml(&yaml).unwrap(), parsed);
    }

    #[test]
    fn a_bad_project_category_is_refused() {
        for (extra, expected) in [
            ("  - id: data_loss\n    description: again\n", "built in"),
            ("  - id: Leak\n    description: x\n", "lower snake case"),
            (
                "  - id: privilege_escalation\n    description: twice\n",
                "duplicate",
            ),
            (
                "  - id: leak\n    description: \" \"\n",
                "empty description",
            ),
        ] {
            let error = load(&with_project_category(extra)).unwrap_err().to_string();
            assert!(error.contains(expected), "{extra}: {error}");
        }
        // A rule may not name a category the file does not declare.
        let text = file("error-handling").replace("damage: silent_failure", "damage: leak");
        let error = load(&text).unwrap_err().to_string();
        assert!(error.contains("must be one of"), "{error}");
    }

    #[test]
    fn a_rule_damage_must_be_a_damaging_category() {
        for bad in ["none", "unsure", "error", "data-loss"] {
            let text =
                file("error-handling").replace("damage: silent_failure", &format!("damage: {bad}"));
            let error = load(&text).unwrap_err().to_string();
            assert!(error.contains("must be one of"), "{bad}: {error}");
        }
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
        let text = file("error-handling").replace("damage:", "damgae:");
        assert!(RuleFile::from_yaml(&text).is_err());
    }

    fn source(path: &str, text: &str) -> RuleSource {
        RuleSource {
            path: PathBuf::from(path),
            sha256: "sha256:0".into(),
            file: load(text).unwrap(),
        }
    }

    fn loaded() -> LoadedRules {
        LoadedRules {
            sources: vec![source("rules/error-handling.yaml", &file("error-handling"))],
        }
    }

    #[test]
    fn the_rendered_block_carries_the_statement_and_the_twin() {
        let loaded = loaded();
        let block = loaded.render();
        assert!(block.contains("### R1 (damage: silent_failure)"));
        assert!(block.contains("must not silently substitute a default"));
        assert!(block.contains("Known benign"));
        assert!(block.contains("src/config.rs:245-260"));
        assert!(block.contains("### R2\n"));
        assert!(!block.contains("advisory"), "{block}");
        assert_eq!(loaded.summary(), "2 rule(s), 1 with a damage category");
    }

    #[test]
    fn a_rule_with_a_category_raises_its_findings() {
        let rules = loaded();
        let gate = rules.gate_for(Some("R1"), "src/lib.rs");
        assert!(gate.blocks());
        assert_eq!(gate.rule_id.as_deref(), Some("R1"));
        assert_eq!(gate.damage.as_deref(), Some("silent_failure"));
    }

    #[test]
    fn a_rule_without_a_category_leaves_it_to_the_damage_pass() {
        let rules = loaded();
        let gate = rules.gate_for(Some("R2"), "src/lib.rs");
        assert!(!gate.blocks());
        assert_eq!(gate.rule_id.as_deref(), Some("R2"));
        assert_eq!(gate.damage, None);
    }

    #[test]
    fn an_unrouted_finding_gets_no_rule_and_no_category() {
        let rules = loaded();
        for (claim, path) in [
            (Some("R-typo"), "src/lib.rs"),
            (None, "src/lib.rs"),
            // The file governs `**/*.rs`; a Python finding is not routed by it.
            (Some("R1"), "tools/build.py"),
        ] {
            let gate = rules.gate_for(claim, path);
            assert!(gate.rule_id.is_none(), "{claim:?} {path}");
            assert!(!gate.blocks(), "{claim:?} {path}");
        }
    }

    #[test]
    fn one_run_naming_a_rule_with_a_category_is_enough() {
        let rules = loaded();
        let path = "src/lib.rs";
        let mixed = rules.gate_for_claims(&[Some("R2"), Some("R1"), None], path);
        assert!(mixed.blocks());
        assert_eq!(mixed.rule_id.as_deref(), Some("R1"));
        let open = rules.gate_for_claims(&[None, Some("R2")], path);
        assert!(!open.blocks());
        assert_eq!(open.rule_id.as_deref(), Some("R2"));
        assert!(!rules.gate_for_claims(&[], path).blocks());
    }

    #[test]
    fn a_rule_without_a_category_is_written_back_without_one() {
        let rules = loaded();
        let yaml = serde_yaml::to_string(&rules.sources[0].file).unwrap();
        assert!(!yaml.contains("default:"), "{yaml}");
        let reread = RuleFile::from_yaml(&yaml).unwrap();
        assert_eq!(reread.rules[1].damage, None);
        assert_eq!(reread.rules[0].damage.as_deref(), Some("silent_failure"));
    }

    #[test]
    fn an_invalid_applies_to_glob_is_refused() {
        let text = file("error-handling").replace("[\"**/*.rs\"]", "[\"src/[\"]");
        let error = load(&text).unwrap_err();
        assert!(format!("{error:#}").contains("applies_to"), "{error:#}");
    }

    #[test]
    fn applying_the_rules_appends_them_after_the_builtin_prompt() {
        let loaded = loaded();
        let profile = ReviewScope::ErrorHandling.profile();
        let prompt = loaded.apply_to(ReviewPrompt::builtin(profile));
        assert!(prompt.text.starts_with(profile.prompt.trim_end()));
        assert!(prompt.text.contains("## Project review rules"));
        assert!(prompt.text.contains("### R1 (damage: silent_failure)"));
        assert_eq!(prompt.id, "error-handling-v3+rules");
    }

    const NOTES_ONLY: &str = r#"
kind: errwise-rules
version: 1
scope: any
applies_to: ["**/*.c"]
damage_notes:
  - An assert is compiled out with NDEBUG.
"#;

    #[test]
    fn the_standard_c_file_loads_for_every_scope() {
        for scope in [
            ReviewScope::ErrorHandling,
            ReviewScope::Reliability,
            ReviewScope::All,
        ] {
            let rules = LoadedRules::load(Path::new("builtin:c"), scope).unwrap();
            assert_eq!(rules.display(), "builtin:c");
            assert_eq!(rules.rules().count(), 0);
            let notes = rules.damage_notes();
            assert_eq!(notes.len(), 1);
            assert!(notes[0].notes.iter().any(|note| note.contains("NDEBUG")));
            assert!(notes[0].applies_to("src/reqs.c"));
            assert!(notes[0].applies_to("include/reqs.h"));
            assert!(!notes[0].applies_to("src/main.rs"));
        }
    }

    #[test]
    fn an_unknown_standard_file_names_the_ones_there_are() {
        let error =
            LoadedRules::load(Path::new("builtin:cobol"), ReviewScope::ErrorHandling).unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("`builtin:c`"), "{message}");
    }

    #[test]
    fn a_file_with_only_damage_notes_is_valid_and_an_empty_one_is_not() {
        assert!(load(NOTES_ONLY).is_ok());
        let empty = NOTES_ONLY.replace(
            "damage_notes:\n  - An assert is compiled out with NDEBUG.\n",
            "",
        );
        let error = load(&empty).unwrap_err().to_string();
        assert!(error.contains("no rules, no damage notes"), "{error}");
        let blank = NOTES_ONLY.replace("An assert is compiled out with NDEBUG.", "\"\"");
        assert!(load(&blank).is_err());
    }

    #[test]
    fn a_file_for_one_scope_is_refused_by_another_and_any_is_not() {
        let scoped = file("error-handling");
        let parsed = RuleFile::from_yaml(&scoped).unwrap();
        assert!(parsed.validate(ReviewScope::Reliability).is_err());
        let any = RuleFile::from_yaml(NOTES_ONLY).unwrap();
        assert!(any.validate(ReviewScope::Reliability).is_ok());
    }

    #[test]
    fn several_files_apply_together_and_each_rule_keeps_its_own_globs() {
        let python = file("error-handling")
            .replace(r#"["**/*.rs"]"#, r#"["**/*.py"]"#)
            .replace("R1", "P1")
            .replace("R2", "P2");
        let rules = LoadedRules {
            sources: vec![
                source("builtin:c", NOTES_ONLY),
                source("rust.yaml", &file("error-handling")),
                source("python.yaml", &python),
            ],
        };
        assert_eq!(rules.rules().count(), 4);
        assert_eq!(
            rules.summary(),
            "4 rule(s), 2 with a damage category, 1 damage note(s)"
        );
        assert!(rules.gate_for(Some("R1"), "src/lib.rs").blocks());
        assert!(!rules.gate_for(Some("R1"), "app/main.py").blocks());
        assert!(rules.gate_for(Some("P1"), "app/main.py").blocks());
        assert!(!rules.gate_for(Some("P1"), "src/lib.rs").blocks());
        let block = rules.render();
        assert!(
            block.contains("`**/*.rs`") && block.contains("`**/*.py`"),
            "{block}"
        );
        assert!(
            !block.contains("`**/*.c`"),
            "a file without rules adds no section: {block}"
        );
    }

    #[test]
    fn a_rule_id_in_two_files_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("a.yaml");
        let second = dir.path().join("b.yaml");
        std::fs::write(&first, file("error-handling")).unwrap();
        std::fs::write(&second, file("error-handling")).unwrap();
        let error =
            LoadedRules::load_all(&[first.clone(), second], Some(ReviewScope::ErrorHandling))
                .unwrap_err()
                .to_string();
        assert!(
            error.contains("`R1` is in more than one rule file"),
            "{error}"
        );
        let error =
            LoadedRules::load_all(&[first.clone(), first], Some(ReviewScope::ErrorHandling))
                .unwrap_err()
                .to_string();
        assert!(error.contains("given twice"), "{error}");
    }

    #[test]
    fn a_rule_set_without_rules_leaves_the_review_prompt_alone() {
        let rules = LoadedRules {
            sources: vec![source("builtin:c", NOTES_ONLY)],
        };
        let profile = ReviewScope::ErrorHandling.profile();
        let builtin = ReviewPrompt::builtin(profile);
        let prompt = rules.apply_to(builtin.clone());
        assert_eq!(prompt.text, builtin.text);
        assert_eq!(prompt.id, builtin.id);
    }

    fn trigger_file(triggers: &str) -> String {
        format!(
            r#"
kind: errwise-rules
version: 1
scope: any
applies_to: ["src/store/**"]
blocking_triggers: {triggers}
"#
        )
    }

    #[test]
    fn a_file_with_only_blocking_triggers_is_valid() {
        let file = load(&trigger_file("[environment_fault]")).unwrap();
        assert_eq!(file.blocking_triggers, vec!["environment_fault"]);
    }

    #[test]
    fn an_unknown_or_repeated_blocking_trigger_is_refused() {
        let error = load(&trigger_file("[bad_luck]")).unwrap_err();
        assert!(
            format!("{error:#}").contains("not a trigger class"),
            "{error:#}"
        );
        let error = load(&trigger_file("[contrived, contrived]")).unwrap_err();
        assert!(format!("{error:#}").contains("duplicate"), "{error:#}");
    }

    #[test]
    fn blocking_triggers_widen_only_the_files_they_govern() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.yaml");
        std::fs::write(&path, trigger_file("[environment_fault]")).unwrap();
        let rules = LoadedRules::load_all(&[path], Some(ReviewScope::Reliability)).unwrap();
        let triggers = rules.blocking_triggers();
        assert!(BlockingTriggers::allows(
            &triggers,
            "normal_use",
            "src/cli.rs"
        ));
        assert!(BlockingTriggers::allows(
            &triggers,
            "environment_fault",
            "src/store/db.rs"
        ));
        assert!(!BlockingTriggers::allows(
            &triggers,
            "environment_fault",
            "src/cli.rs"
        ));
        assert!(!BlockingTriggers::allows(
            &triggers,
            "contrived",
            "src/store/db.rs"
        ));
        assert!(rules
            .summary()
            .contains("blocking triggers + environment_fault"));
    }
}
