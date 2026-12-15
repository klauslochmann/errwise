//! Project guidance: what the user decided in earlier curations.
//!
//! A session's decisions end with the session. Guidance keeps them: when a
//! curation writes its candidate, the decisions of its session are added to
//! the project's guidance file (`errwise-guidance.yaml` by default), which is
//! meant to be committed and reviewed like code. Every later curation reads it:
//!
//! - the final call is told every entry, so it does not propose again what the
//!   user dropped, under any id, and does not ask what is settled;
//! - an entry about a rule id with a fixed effect (`drop`, `keep_damage`,
//!   `no_damage`) is applied to a proposal with that id, as a session decision
//!   is; a decision in the current session comes later and so wins;
//! - a question the guidance already answers, or a single-report rule it
//!   already decided, is not asked again.
//!
//! The guidance covers the whole project, whatever scope a curation runs for.

use std::path::Path;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use super::session::{Decision, Effect};
use super::ProposedRule;

pub const KIND: &str = "errwise-guidance";
pub const VERSION: u32 = 1;

/// One decision, kept.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub id: String,
    /// The day it was decided, `YYYY-MM-DD`.
    pub decided: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_id: Option<String>,
    /// The rule's statement when it was decided: rule ids change between
    /// curations, and the statement says what was meant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub statement: Option<String>,
    pub question: String,
    pub answer: String,
    pub effect: Effect,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Guidance {
    pub kind: String,
    pub version: u32,
    #[serde(default)]
    pub entries: Vec<Entry>,
}

impl Default for Guidance {
    fn default() -> Self {
        Self {
            kind: KIND.into(),
            version: VERSION,
            entries: Vec::new(),
        }
    }
}

impl Guidance {
    /// A missing file is no guidance yet; a file that exists but cannot be
    /// read or parsed is an error, not a reason to forget what was decided.
    pub fn load(path: &Path) -> Result<Self> {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default())
            }
            Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
        };
        let guidance: Guidance = serde_yaml::from_str(&text)
            .with_context(|| format!("parse guidance {}", path.display()))?;
        if guidance.kind != KIND {
            bail!("{} is not a guidance file", path.display());
        }
        if guidance.version != VERSION {
            bail!(
                "{} is a version {} guidance file; this errwise reads version {VERSION}",
                path.display(),
                guidance.version
            );
        }
        Ok(guidance)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let body = serde_yaml::to_string(self).context("render the guidance")?;
        let text = format!(
            "# What the user decided in curations of this project. `errwise curate` adds to it\n\
             # and reads it; edit or remove an entry to change a decision.\n{body}"
        );
        crate::atomic::write(path, text).with_context(|| format!("write {}", path.display()))
    }

    /// Add a session's decisions, and return how many were new. A decision
    /// already kept — the same rule, question and answer — is not repeated.
    pub fn add(&mut self, decisions: &[Decision], proposals: &[ProposedRule], day: &str) -> usize {
        let mut next = self
            .entries
            .iter()
            .filter_map(|entry| entry.id.strip_prefix("g-")?.parse::<usize>().ok())
            .max()
            .unwrap_or(0)
            + 1;
        let mut added = 0;
        for decision in decisions {
            let known = self.entries.iter().any(|entry| {
                entry.rule_id == decision.rule_id
                    && entry.question.trim() == decision.question.trim()
                    && entry.answer.trim() == decision.answer.trim()
            });
            if known {
                continue;
            }
            let statement = decision.rule_id.as_deref().and_then(|id| {
                proposals
                    .iter()
                    .find(|rule| rule.id == id)
                    .map(|rule| rule.statement.trim().to_string())
            });
            self.entries.push(Entry {
                id: format!("g-{next:04}"),
                decided: day.to_string(),
                rule_id: decision.rule_id.clone(),
                statement,
                question: decision.question.clone(),
                answer: decision.answer.clone(),
                effect: decision.effect,
            });
            next += 1;
            added += 1;
        }
        added
    }

    /// The entries as decisions: applied before the session's own, and known
    /// to the question filter.
    pub fn decisions(&self) -> Vec<Decision> {
        self.entries
            .iter()
            .map(|entry| Decision {
                question_id: entry.id.clone(),
                rule_id: entry.rule_id.clone(),
                question: entry.question.clone(),
                answer: entry.answer.clone(),
                effect: entry.effect,
            })
            .collect()
    }

    /// The guidance, as the final call's prompt states it.
    pub fn prompt(&self) -> String {
        if self.entries.is_empty() {
            return String::new();
        }
        let mut out = String::from(
            "Project guidance: what the user decided in earlier curations. Follow it. A rule the \
             user dropped must not come back, under any id or wording; a rule a decision names \
             keeps its id. Do not ask what the guidance settles.\n",
        );
        for entry in &self.entries {
            let rule = match (&entry.rule_id, &entry.statement) {
                (Some(id), Some(statement)) => format!("[{id}: {}] ", statement),
                (Some(id), None) => format!("[{id}] "),
                _ => String::new(),
            };
            let effect = match entry.effect {
                Effect::Drop => " (dropped)",
                Effect::KeepDamage => " (keeps its damage category)",
                Effect::NoDamage => " (no damage category)",
                Effect::Accept | Effect::Revise => "",
            };
            out.push_str(&format!(
                "- {rule}{} — answer: {}{effect}\n",
                entry.question.trim(),
                entry.answer.trim()
            ));
        }
        out
    }
}

/// Today, as guidance records it.
pub fn today() -> String {
    crate::review::rfc3339_utc(std::time::SystemTime::now())
        .chars()
        .take(10)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decision(rule: Option<&str>, question: &str, answer: &str, effect: Effect) -> Decision {
        Decision {
            question_id: "q1".into(),
            rule_id: rule.map(str::to_string),
            question: question.into(),
            answer: answer.into(),
            effect,
        }
    }

    fn proposal(id: &str) -> ProposedRule {
        ProposedRule {
            id: id.into(),
            statement: format!("Rule {id}."),
            damage: Some("data_loss".into()),
            legacy_default: None,
            gym_labels: vec![],
            observation_ids: vec!["f/1".into()],
            benign_twins: vec![],
            idiom_hints: vec![],
        }
    }

    #[test]
    fn decisions_are_kept_once_with_the_rule_statement() {
        let mut guidance = Guidance::default();
        let decisions = vec![
            decision(
                Some("r1"),
                "Practice or bug?",
                "a one-off bug",
                Effect::Drop,
            ),
            decision(None, "Do rules cover tests?", "no", Effect::Revise),
        ];
        assert_eq!(guidance.add(&decisions, &[proposal("r1")], "2026-12-11"), 2);
        assert_eq!(guidance.add(&decisions, &[proposal("r1")], "2026-12-12"), 0);
        assert_eq!(guidance.entries[0].id, "g-0001");
        assert_eq!(guidance.entries[0].statement.as_deref(), Some("Rule r1."));
        assert_eq!(guidance.entries[1].id, "g-0002");
        assert_eq!(guidance.entries[1].decided, "2026-12-11");
        let prompt = guidance.prompt();
        assert!(
            prompt.contains("[r1: Rule r1.] Practice or bug?"),
            "{prompt}"
        );
        assert!(prompt.contains("(dropped)"), "{prompt}");
    }

    #[test]
    fn a_missing_file_is_empty_guidance_and_a_saved_one_reads_back() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("errwise-guidance.yaml");
        assert_eq!(Guidance::load(&path).unwrap(), Guidance::default());
        let mut guidance = Guidance::default();
        guidance.add(
            &[decision(Some("r1"), "q?", "a", Effect::NoDamage)],
            &[],
            "2026-12-11",
        );
        guidance.save(&path).unwrap();
        assert_eq!(Guidance::load(&path).unwrap(), guidance);
    }

    #[test]
    fn a_file_that_is_not_guidance_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("errwise-guidance.yaml");
        std::fs::write(&path, "kind: errwise-rules\nversion: 1\n").unwrap();
        let error = Guidance::load(&path).unwrap_err().to_string();
        assert!(error.contains("not a guidance file"), "{error}");
    }
}
