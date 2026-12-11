use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::model::{BaselineStatus, Evidence, ReviewInput, ScoredFinding, ScoredReport};

/// A quote shorter than this, once whitespace is collapsed, is too generic to
/// identify a site (`}`, `pass`, `else:`), so it anchors nothing.
const MIN_ANCHOR_CHARS: usize = 8;

/// The evidence of a finding as baseline anchors: `path\tquote`, whitespace
/// collapsed, generic quotes dropped, sorted and unique.
pub fn anchors_of(evidence: &[Evidence]) -> Vec<String> {
    let mut anchors: Vec<String> = evidence
        .iter()
        .filter_map(|item| {
            let quote = item.quote.split_whitespace().collect::<Vec<_>>().join(" ");
            (quote.chars().count() >= MIN_ANCHOR_CHARS).then(|| format!("{}\t{quote}", item.path))
        })
        .collect();
    anchors.sort();
    anchors.dedup();
    anchors
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BaselineEntry {
    pub fingerprint: String,
    pub pattern_id: String,
    pub path: String,
    pub line_start: usize,
    pub line_end: usize,
    pub message: String,
    #[serde(default = "default_status")]
    pub status: BaselineStatus,
    /// The rule the finding named, when its run applied a rule file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_id: Option<String>,
    /// The finding's evidence as `path\tquote`, whitespace collapsed. A quote is
    /// the code itself, so it survives a line shift and a reworded message,
    /// which the fingerprint (path and line range) does not.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub anchors: Vec<String>,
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
                message: finding.message.clone(),
                status: BaselineStatus::Known,
                rule_id: finding.rule_id.clone(),
                anchors: anchors_of(&finding.evidence),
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
        crate::atomic::write(path, text)
            .with_context(|| format!("write baseline {}", path.display()))
    }

    /// Match the report's findings against the baseline and mark each one.
    ///
    /// A finding from a model moves: an edit above it shifts its lines, and the
    /// next run words its message differently. Matching on the fingerprint
    /// alone (path and line range) would turn every such finding into a new one
    /// and block on code the baseline already knows. So a finding matches an
    /// entry, one to one, by the first of these that holds:
    ///
    /// 1. the same fingerprint;
    /// 2. the same path and a shared evidence quote (the code, not the lines);
    /// 3. the same path and overlapping line ranges.
    ///
    /// Steps 2 and 3 also need the same rule, when both name one; among several
    /// candidates the nearest one wins. The message is not compared: a reworded
    /// description of the same site is the same finding.
    pub fn apply(&self, report: &mut ScoredReport) -> BaselineDiff {
        let mut matched: Vec<Option<usize>> = vec![None; report.findings.len()];
        let mut taken = vec![false; self.entries.len()];
        let anchors: Vec<BTreeSet<String>> = report
            .findings
            .iter()
            .map(|finding| anchors_of(&finding.evidence).into_iter().collect())
            .collect();
        for stage in [Stage::Fingerprint, Stage::Anchor, Stage::Overlap] {
            // Every open pair this stage allows, nearest first, then taken
            // greedily: the closest finding gets an entry, whatever its place
            // in the report.
            let mut pairs: Vec<(usize, usize, usize)> = Vec::new();
            for (index, finding) in report.findings.iter().enumerate() {
                if matched[index].is_some() {
                    continue;
                }
                for (at, entry) in self.entries.iter().enumerate() {
                    if !taken[at] && stage.matches(finding, &anchors[index], entry) {
                        let distance = entry.line_start.abs_diff(finding.line_start);
                        pairs.push((distance, index, at));
                    }
                }
            }
            pairs.sort_unstable();
            for (_, index, at) in pairs {
                if matched[index].is_none() && !taken[at] {
                    taken[at] = true;
                    matched[index] = Some(at);
                }
            }
        }

        let mut changes = Vec::new();
        for (index, finding) in report.findings.iter_mut().enumerate() {
            let kind = match matched[index].map(|at| &self.entries[at]) {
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
                Some(_) => {
                    finding.baseline_status = BaselineStatus::Known;
                    BaselineChangeKind::Known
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
        for (at, entry) in self.entries.iter().enumerate() {
            if !taken[at] {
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

/// One way a finding can match a baseline entry; see [`Baseline::apply`].
#[derive(Clone, Copy)]
enum Stage {
    Fingerprint,
    Anchor,
    Overlap,
}

impl Stage {
    fn matches(
        self,
        finding: &ScoredFinding,
        anchors: &BTreeSet<String>,
        entry: &BaselineEntry,
    ) -> bool {
        if let Stage::Fingerprint = self {
            return entry.fingerprint == finding.fingerprint;
        }
        if entry.path != finding.path {
            return false;
        }
        if let (Some(a), Some(b)) = (&entry.rule_id, &finding.rule_id) {
            if a != b {
                return false;
            }
        }
        match self {
            Stage::Fingerprint => unreachable!(),
            Stage::Anchor => entry.anchors.iter().any(|anchor| anchors.contains(anchor)),
            Stage::Overlap => {
                entry.line_start <= finding.line_end && finding.line_start <= entry.line_end
            }
        }
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Finding;

    fn finding(path: &str, start: usize, end: usize, quote: &str, message: &str) -> Finding {
        Finding {
            pattern_id: None,
            rule_id: None,
            path: path.into(),
            line_start: start,
            line_end: end,
            evidence: vec![Evidence {
                path: path.into(),
                line: start,
                quote: quote.into(),
            }],
            message: message.into(),
            suggestion: None,
            confidence: 0.9,
        }
    }

    fn baseline_of(findings: Vec<Finding>) -> Baseline {
        Baseline::from_input(&ReviewInput { findings })
    }

    fn statuses(baseline: &Baseline, findings: &[Finding]) -> (Vec<BaselineStatus>, usize) {
        let mut report = ScoredReport::unscored(findings);
        let diff = baseline.apply(&mut report);
        let fixed = diff
            .changes
            .iter()
            .filter(|change| change.kind == BaselineChangeKind::Fixed)
            .count();
        (
            report
                .findings
                .iter()
                .map(|finding| finding.baseline_status)
                .collect(),
            fixed,
        )
    }

    const QUOTE: &str = "except Exception:  pass  # ignore";

    #[test]
    fn a_reworded_finding_at_the_same_lines_is_known() {
        let baseline = baseline_of(vec![finding("a.py", 10, 12, QUOTE, "swallowed")]);
        let now = [finding("a.py", 10, 12, QUOTE, "the error is dropped")];
        assert_eq!(statuses(&baseline, &now), (vec![BaselineStatus::Known], 0));
    }

    #[test]
    fn a_finding_shifted_by_an_edit_above_it_is_known_by_its_quote() {
        let baseline = baseline_of(vec![finding("a.py", 10, 12, QUOTE, "swallowed")]);
        let quote = "except Exception:\n    pass  # ignore";
        let now = [finding("a.py", 40, 42, quote, "the error is dropped")];
        assert_eq!(statuses(&baseline, &now), (vec![BaselineStatus::Known], 0));
    }

    #[test]
    fn overlapping_lines_match_when_the_quote_changed() {
        let baseline = baseline_of(vec![finding("a.py", 10, 14, QUOTE, "swallowed")]);
        let now = [finding("a.py", 12, 13, "log.warning(error)", "logged only")];
        assert_eq!(statuses(&baseline, &now), (vec![BaselineStatus::Known], 0));
    }

    #[test]
    fn a_new_site_is_new_and_the_old_one_is_fixed() {
        let baseline = baseline_of(vec![finding("a.py", 10, 12, QUOTE, "swallowed")]);
        let now = [finding(
            "a.py",
            80,
            82,
            "result = commit(); return",
            "dropped",
        )];
        assert_eq!(statuses(&baseline, &now), (vec![BaselineStatus::New], 1));
    }

    #[test]
    fn the_same_quote_in_another_file_is_not_a_match() {
        let baseline = baseline_of(vec![finding("a.py", 10, 12, QUOTE, "swallowed")]);
        let now = [finding("b.py", 10, 12, QUOTE, "swallowed")];
        assert_eq!(statuses(&baseline, &now), (vec![BaselineStatus::New], 1));
    }

    #[test]
    fn one_entry_matches_one_finding() {
        let baseline = baseline_of(vec![finding("a.py", 10, 12, QUOTE, "swallowed")]);
        let now = [
            finding("a.py", 30, 32, QUOTE, "first copy"),
            finding("a.py", 11, 12, QUOTE, "second copy"),
        ];
        // The nearer one takes the entry; the other is a new site.
        let mut report = ScoredReport::unscored(&now);
        baseline.apply(&mut report);
        let status_at = |line: usize| {
            report
                .findings
                .iter()
                .find(|finding| finding.line_start == line)
                .unwrap()
                .baseline_status
        };
        assert_eq!(status_at(11), BaselineStatus::Known);
        assert_eq!(status_at(30), BaselineStatus::New);
    }

    #[test]
    fn a_different_rule_is_not_a_match() {
        let mut old = finding("a.py", 10, 12, QUOTE, "swallowed");
        old.rule_id = Some("EH-SWALLOW".into());
        let baseline = baseline_of(vec![old]);
        let mut now = finding("a.py", 20, 22, QUOTE, "swallowed");
        now.rule_id = Some("EH-PARTIAL-WRITE".into());
        assert_eq!(statuses(&baseline, &[now]), (vec![BaselineStatus::New], 1));
    }

    #[test]
    fn an_accepted_entry_stays_accepted_after_a_shift() {
        let mut baseline = baseline_of(vec![finding("a.py", 10, 12, QUOTE, "swallowed")]);
        baseline.entries[0].status = BaselineStatus::Accepted;
        let now = [finding("a.py", 50, 52, QUOTE, "reworded")];
        assert_eq!(
            statuses(&baseline, &now),
            (vec![BaselineStatus::Accepted], 0)
        );
    }

    #[test]
    fn an_old_baseline_without_anchors_still_parses() {
        let text = r#"{"version":1,"entries":[{"fingerprint":"a.py:10-12","pattern_id":"","path":"a.py","line_start":10,"line_end":12,"message":"m","status":"known"}]}"#;
        let baseline: Baseline = serde_json::from_str(text).unwrap();
        assert!(baseline.entries[0].anchors.is_empty());
    }
}
