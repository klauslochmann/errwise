use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::model::{BaselineStatus, ReviewInput, ScoredFinding, ScoredReport};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BaselineEntry {
    pub fingerprint: String,
    pub pattern_id: String,
    pub path: String,
    pub line_start: usize,
    pub line_end: usize,
    pub facts: crate::model::Facts,
    pub message: String,
    #[serde(default = "default_status")]
    pub status: BaselineStatus,
}

fn default_status() -> BaselineStatus {
    BaselineStatus::Known
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Baseline {
    pub version: u32,
    pub entries: Vec<BaselineEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BaselineChangeKind {
    New,
    Known,
    Changed,
    Accepted,
    FalsePositive,
    Fixed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BaselineChange {
    pub fingerprint: String,
    pub kind: BaselineChangeKind,
    pub path: String,
    pub line_start: usize,
    pub pattern_id: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BaselineDiff {
    pub changes: Vec<BaselineChange>,
}

impl Baseline {
    pub fn from_input(input: &ReviewInput) -> Self {
        let mut entries: Vec<BaselineEntry> = input
            .findings
            .iter()
            .map(|finding| BaselineEntry {
                fingerprint: finding.fingerprint(),
                pattern_id: finding
                    .pattern_id
                    .map(|p| p.as_str())
                    .unwrap_or("")
                    .to_string(),
                path: finding.path.clone(),
                line_start: finding.line_start,
                line_end: finding.line_end,
                facts: finding.facts.clone(),
                message: finding.message.clone(),
                status: BaselineStatus::Known,
            })
            .collect();
        entries.sort_by(|a, b| a.fingerprint.cmp(&b.fingerprint));
        Self {
            version: 1,
            entries,
        }
    }

    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("read baseline {}", path.display()))?;
        serde_json::from_str(&text).with_context(|| format!("parse baseline {}", path.display()))
    }

    pub fn write(&self, path: &Path) -> Result<()> {
        let text = serde_json::to_string_pretty(self)? + "\n";
        std::fs::write(path, text).with_context(|| format!("write baseline {}", path.display()))
    }

    pub fn apply(&self, report: &mut ScoredReport) -> BaselineDiff {
        let index: BTreeMap<&str, &BaselineEntry> = self
            .entries
            .iter()
            .map(|entry| (entry.fingerprint.as_str(), entry))
            .collect();
        let mut current = BTreeSet::new();
        let mut changes = Vec::new();
        for finding in &mut report.findings {
            current.insert(finding.fingerprint.clone());
            let entry = index.get(finding.fingerprint.as_str());
            let kind = match entry {
                None => {
                    finding.baseline_status = BaselineStatus::New;
                    BaselineChangeKind::New
                }
                Some(entry) if entry.status == BaselineStatus::Accepted => {
                    finding.baseline_status = BaselineStatus::Accepted;
                    BaselineChangeKind::Accepted
                }
                Some(entry) if entry.status == BaselineStatus::FalsePositive => {
                    finding.baseline_status = BaselineStatus::FalsePositive;
                    BaselineChangeKind::FalsePositive
                }
                Some(entry) if entry_facts_match(entry, finding) => {
                    finding.baseline_status = BaselineStatus::Known;
                    BaselineChangeKind::Known
                }
                Some(_) => {
                    finding.baseline_status = BaselineStatus::Changed;
                    BaselineChangeKind::Changed
                }
            };
            changes.push(BaselineChange {
                fingerprint: finding.fingerprint.clone(),
                kind,
                path: finding.path.clone(),
                line_start: finding.line_start,
                pattern_id: finding
                    .pattern_id
                    .map(|p| p.as_str())
                    .unwrap_or("")
                    .to_string(),
                message: finding.message.clone(),
            });
        }
        for entry in &self.entries {
            if !current.contains(&entry.fingerprint) {
                changes.push(BaselineChange {
                    fingerprint: entry.fingerprint.clone(),
                    kind: BaselineChangeKind::Fixed,
                    path: entry.path.clone(),
                    line_start: entry.line_start,
                    pattern_id: entry.pattern_id.clone(),
                    message: entry.message.clone(),
                });
            }
        }
        changes.sort_by(|a, b| {
            (&a.path, a.line_start, &a.pattern_id, &a.fingerprint).cmp(&(
                &b.path,
                b.line_start,
                &b.pattern_id,
                &b.fingerprint,
            ))
        });
        BaselineDiff { changes }
    }

    pub fn known_fingerprint_count(&self) -> usize {
        self.entries.len()
    }
}

fn entry_facts_match(entry: &BaselineEntry, finding: &ScoredFinding) -> bool {
    entry.facts == finding.facts && entry.message == finding.message
}

pub fn baseline_summary(diff: &BaselineDiff) -> BTreeMap<&'static str, usize> {
    let mut counts = BTreeMap::new();
    for change in &diff.changes {
        let key = match change.kind {
            BaselineChangeKind::New => "new",
            BaselineChangeKind::Known => "known",
            BaselineChangeKind::Changed => "changed",
            BaselineChangeKind::Accepted => "accepted",
            BaselineChangeKind::FalsePositive => "false_positive",
            BaselineChangeKind::Fixed => "fixed",
        };
        *counts.entry(key).or_insert(0) += 1;
    }
    counts
}

pub fn ensure_baseline_dir(path: &Path) -> Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("create baseline directory {}", parent.display()))?;
        }
    }
    Ok(())
}
