use std::fmt::Write;

use crate::baseline::{baseline_summary, BaselineDiff};
use crate::model::{Category, Damage, ScoredFinding, ScoredReport};

pub fn render_markdown(report: &ScoredReport, baseline: Option<&BaselineDiff>) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "## Errwise error-handling and reliability review");
    let _ = writeln!(out);
    let count = |category: Category| {
        report
            .findings
            .iter()
            .filter(|finding| finding.category(false) == category)
            .count()
    };
    let _ = writeln!(
        out,
        "{} finding(s): {} blocking, {} non-blocking, {} likely false positive",
        report.findings.len(),
        count(Category::Blocking),
        count(Category::NonBlocking),
        count(Category::LikelyFalsePositive),
    );
    if let Some(line) = damage_line(report) {
        let _ = writeln!(out);
        let _ = writeln!(out, "{line}");
    }
    if let Some(baseline) = baseline {
        let summary = baseline_summary(baseline);
        let parts: Vec<String> = summary
            .iter()
            .map(|(kind, count)| format!("{kind}: {count}"))
            .collect();
        if !parts.is_empty() {
            let _ = writeln!(out);
            let _ = writeln!(out, "Baseline: {}", parts.join(", "));
        }
    }
    let advisory = report
        .findings
        .iter()
        .filter(|finding| finding.agreement.is_some_and(|a| a.advisory))
        .count();
    if advisory > 0 {
        let _ = writeln!(out);
        let _ = writeln!(
            out,
            "{advisory} finding(s) did not reach the run quorum and are reported as hints; they do not block."
        );
    }
    if report.findings.is_empty() {
        let _ = writeln!(out);
        let _ = writeln!(out, "No error-handling or reliability findings.");
        return out;
    }
    // A rule decides what blocks, and the counter-check decides what is
    // probably not a defect at all. A reader sees the findings that gate first,
    // then the ones that do not, and last the ones the run itself doubts.
    for (heading, category) in [
        ("### Blocking", Category::Blocking),
        ("### Non-blocking", Category::NonBlocking),
        ("### Likely false positive", Category::LikelyFalsePositive),
    ] {
        let group: Vec<&ScoredFinding> = report
            .findings
            .iter()
            .filter(|finding| finding.category(false) == category)
            .collect();
        if group.is_empty() {
            continue;
        }
        let _ = writeln!(out);
        let _ = writeln!(out, "{heading}");
        for finding in group {
            let label = finding
                .rule_id
                .clone()
                .or_else(|| {
                    finding
                        .pattern_id
                        .map(|pattern| pattern.as_str().to_string())
                })
                .unwrap_or_else(|| "finding".to_string());
            let _ = writeln!(out);
            let _ = writeln!(
                out,
                "**{} · {}:{}–{}**",
                label, finding.path, finding.line_start, finding.line_end,
            );
            let _ = writeln!(out);
            let _ = writeln!(out, "{}", finding.message);
            let _ = writeln!(out);
            match &finding.gate {
                Some(gate) => {
                    let _ = writeln!(
                        out,
                        "- Rule: `{}` · {}{}",
                        gate.rule_id.as_deref().unwrap_or("none"),
                        if gate.blocks() {
                            "blocking"
                        } else {
                            "advisory, not blocking"
                        },
                        match (&gate.damage, finding.rule_id.is_none()) {
                            (Some(damage), _) => format!(" · set by damage category `{damage}`"),
                            (None, true) => " · the finding named no rule".to_string(),
                            (None, false) => String::new(),
                        }
                    );
                }
                None => {
                    let _ = writeln!(out, "- No rule file: this finding blocks by default.");
                }
            }
            if let Some(agreement) = &finding.agreement {
                let _ = writeln!(
                    out,
                    "- Agreement: {}/{} runs (required {}){}{}",
                    agreement.runs_seen,
                    agreement.runs_total,
                    agreement.required,
                    if agreement.quorum {
                        ""
                    } else {
                        " · no quorum"
                    },
                    if agreement.advisory {
                        " · **advisory, not blocking**"
                    } else {
                        ""
                    }
                );
            }
            if let Some(refutation) = &finding.refutation {
                let _ = writeln!(
                    out,
                    "- Refutation: `{}` — {}{}",
                    refutation.verdict,
                    refutation.reason,
                    if refutation.refuted() {
                        " · **not blocking**"
                    } else {
                        ""
                    }
                );
                for item in &refutation.evidence {
                    let _ = writeln!(
                        out,
                        "  - Refutation evidence: `{}:{}` — `{}`",
                        item.path, item.line, item.quote
                    );
                }
            }
            if let Some(damage) = &finding.damage {
                if damage.category == "error" {
                    let _ = writeln!(out, "- Damage: `error` — {}", damage.reason);
                } else {
                    let _ = writeln!(
                        out,
                        "- Damage: `{}` — {} (trigger: {})",
                        damage.category, damage.consequence, damage.trigger
                    );
                }
            }
            if let Some(verification) = &finding.verification {
                let _ = writeln!(
                    out,
                    "- Verification: `{}` — {}{}",
                    verification.verdict,
                    verification.reason,
                    if verification.not_reproduced() {
                        " · **not blocking**"
                    } else {
                        ""
                    }
                );
                if !verification.command.is_empty() {
                    let files = verification
                        .test_files
                        .iter()
                        .map(|file| format!("`{file}`"))
                        .collect::<Vec<_>>()
                        .join(", ");
                    let exit = verification
                        .exit_code
                        .map(|code| format!(", exit {code}"))
                        .unwrap_or_default();
                    let _ = writeln!(
                        out,
                        "  - Test: {files} in `{}` — `{}`{exit}",
                        verification.directory, verification.command
                    );
                }
                if !verification.patch.is_empty() {
                    let _ = writeln!(out, "  - Patch: `{}`", verification.patch);
                }
            }
            let _ = writeln!(out, "- Baseline: `{}`", finding.baseline_status.as_str());
            for evidence in &finding.evidence {
                let _ = writeln!(
                    out,
                    "- Evidence: `{}:{}` — `{}`",
                    evidence.path, evidence.line, evidence.quote
                );
            }
            if let Some(suggestion) = &finding.suggestion {
                let _ = writeln!(out, "- Suggestion: {suggestion}");
            }
            let _ = writeln!(out, "- Fingerprint: `{}`", finding.fingerprint);
        }
    }
    out
}

/// One line counting the damage categories, in the order of precedence the
/// classification uses: the damaging ones first, then `none`, `unsure` and
/// `error`, then the findings left unclassified (refuted, or past
/// `--damage-max`). `None` when no finding was classified, so a run without
/// `--damage-category` reads as before.
fn damage_line(report: &ScoredReport) -> Option<String> {
    if report
        .findings
        .iter()
        .all(|finding| finding.damage.is_none())
    {
        return None;
    }
    let count = |category: &str| {
        report
            .findings
            .iter()
            .filter(|finding| {
                finding
                    .damage
                    .as_ref()
                    .is_some_and(|damage| damage.category == category)
            })
            .count()
    };
    let mut parts: Vec<String> = Damage::DAMAGING
        .iter()
        .chain(&["none", "unsure", "error"])
        .map(|category| (category, count(category)))
        .filter(|(_, n)| *n > 0)
        .map(|(category, n)| format!("{n} {category}"))
        .collect();
    let unclassified = report
        .findings
        .iter()
        .filter(|finding| finding.damage.is_none())
        .count();
    if unclassified > 0 {
        parts.push(format!("{unclassified} not classified"));
    }
    Some(format!("Damage: {}", parts.join(", ")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ReviewInput;

    fn report(categories: &[Option<&str>]) -> ScoredReport {
        let findings: Vec<serde_json::Value> = (0..categories.len())
            .map(|i| {
                serde_json::json!({
                    "path": "payment.py", "line_start": i + 1, "line_end": i + 1,
                    "evidence": [{"path": "payment.py", "line": i + 1, "quote": "pass"}],
                    "message": format!("finding {i}"), "suggestion": null, "confidence": 0.9
                })
            })
            .collect();
        let input: ReviewInput =
            serde_json::from_value(serde_json::json!({ "findings": findings })).unwrap();
        let mut report = ScoredReport::unscored(&input.findings);
        for (finding, category) in report.findings.iter_mut().zip(categories) {
            finding.damage = category.map(|category| Damage {
                category: category.into(),
                trigger: "disk full".into(),
                consequence: "the payment is lost".into(),
                reason: "r".into(),
                evidence: Vec::new(),
                model: "m".into(),
                prompt_sha256: String::new(),
                schema_sha256: String::new(),
                usage: None,
            });
        }
        report
    }

    #[test]
    fn the_summary_counts_the_damage_categories_in_order_of_precedence() {
        let report = report(&[
            Some("none"),
            Some("crash"),
            Some("data_loss"),
            Some("crash"),
            Some("unsure"),
            None,
        ]);
        let markdown = render_markdown(&report, None);
        let summary: Vec<&str> = markdown.lines().take(6).collect();
        assert!(
            summary.contains(&"Damage: 1 data_loss, 2 crash, 1 none, 1 unsure, 1 not classified"),
            "{markdown}"
        );
        assert!(
            markdown.contains("- Damage: `data_loss` — the payment is lost (trigger: disk full)")
        );
    }

    #[test]
    fn a_run_without_damage_classification_has_no_damage_line() {
        let markdown = render_markdown(&report(&[None, None]), None);
        assert!(!markdown.contains("Damage:"), "{markdown}");
    }
}
