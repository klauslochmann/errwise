use std::collections::BTreeMap;
use std::fmt::Write;

use crate::baseline::{baseline_summary, BaselineDiff};
use crate::model::{Category, Damage, ScoredFinding, ScoredReport};

/// `baseline_aware` is the run's: with it, a finding the baseline already knows
/// is non-blocking here as it is in the exit code.
pub fn render_markdown(
    report: &ScoredReport,
    baseline: Option<&BaselineDiff>,
    baseline_aware: bool,
) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "## Errwise error-handling and reliability review");
    let _ = writeln!(out);
    let count = |category: Category| {
        report
            .findings
            .iter()
            .filter(|finding| finding.category(baseline_aware) == category)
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
    // Damage decides what blocks, and the counter-check and the tests decide
    // what is probably not a defect at all. A reader sees the findings that gate first,
    // then the ones that do not, and last the ones the run itself doubts.
    for (heading, category) in [
        ("### Blocking", Category::Blocking),
        ("### Non-blocking", Category::NonBlocking),
        ("### Likely false positive", Category::LikelyFalsePositive),
    ] {
        let group: Vec<&ScoredFinding> = report
            .findings
            .iter()
            .filter(|finding| finding.category(baseline_aware) == category)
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
            if let Some(gate) = &finding.gate {
                let _ = writeln!(
                    out,
                    "- Rule: `{}` · {}{}",
                    gate.rule_id.as_deref().unwrap_or("none"),
                    match &gate.damage {
                        Some(category) => format!("damage `{category}`, blocks"),
                        None => "no damage category".to_string(),
                    },
                    if finding.rule_id.is_none() {
                        " · the finding named no rule"
                    } else {
                        ""
                    }
                );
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
                        " · **not blocking**"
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
                    // Only where the trigger is what keeps the finding from
                    // blocking: a rule's category blocks whatever the trigger.
                    let held = if damage.held_by_trigger() && !finding.damaging() {
                        " · **not blocking: trigger class**"
                    } else if finding.rule_disputed() {
                        " · **the rule names damage, the damage pass finds none: check that \
                         the finding belongs to the rule**"
                    } else {
                        ""
                    };
                    let _ = writeln!(
                        out,
                        "- Damage: `{}` — {}{held}",
                        damage.category, damage.consequence
                    );
                    // The trigger on its own line: what has to happen for the
                    // defect to fire, and its class, which decides with the
                    // category whether the finding blocks.
                    match &damage.trigger_class {
                        Some(class) => {
                            let _ = writeln!(out, "- Trigger: `{class}` — {}", damage.trigger);
                        }
                        None if !damage.trigger.trim().is_empty() => {
                            let _ = writeln!(out, "- Trigger: {}", damage.trigger);
                        }
                        None => {}
                    }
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
/// classification uses: a rule file's own first, then the built-in damaging
/// ones, then `none`, `unsure` and
/// `error`, then the findings left unclassified (refuted, or from a report
/// written before every review classified). `None` when no finding was
/// classified.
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
    // A rule file's own categories come first, as the damage pass ranks
    // them, in the order the findings name them.
    let builtin: Vec<&str> = Damage::DAMAGING
        .iter()
        .chain(&Damage::HARMLESS)
        .copied()
        .collect();
    let mut order: Vec<&str> = Vec::new();
    for finding in &report.findings {
        if let Some(damage) = &finding.damage {
            let category = damage.category.as_str();
            if !builtin.contains(&category) && !order.contains(&category) {
                order.push(category);
            }
        }
    }
    order.extend(builtin);
    let mut parts: Vec<String> = order
        .into_iter()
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
    // Which categories did not block only for their trigger class, by name:
    // a bare count after the list reads as if it qualified the last entry.
    let mut held: BTreeMap<&str, usize> = BTreeMap::new();
    for finding in &report.findings {
        if let Some(damage) = &finding.damage {
            if damage.held_by_trigger() && !finding.damaging() {
                *held.entry(damage.category.as_str()).or_insert(0) += 1;
            }
        }
    }
    let mut line = format!("Damage: {}", parts.join(", "));
    if !held.is_empty() {
        let held: Vec<String> = held
            .iter()
            .map(|(category, n)| format!("{n} {category}"))
            .collect();
        line.push_str(&format!(
            "; not blocking for their trigger class: {}",
            held.join(", ")
        ));
    }
    let disputed = report
        .findings
        .iter()
        .filter(|finding| finding.rule_disputed())
        .count();
    if disputed > 0 {
        line.push_str(&format!(
            "; {disputed} blocking by rule although the damage pass finds no damage"
        ));
    }
    Some(line)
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
                trigger_class: None,
                trigger_blocks: true,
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
        let markdown = render_markdown(&report, None, false);
        let summary: Vec<&str> = markdown.lines().take(6).collect();
        assert!(
            summary.contains(&"Damage: 1 data_loss, 2 crash, 1 none, 1 unsure, 1 not classified"),
            "{markdown}"
        );
        assert!(
            markdown.contains("- Damage: `data_loss` — the payment is lost\n- Trigger: disk full")
        );
    }

    /// The trigger has its own line with its class; the summary names the
    /// categories held back by their trigger class.
    #[test]
    fn the_trigger_and_its_class_have_their_own_line() {
        let mut report = report(&[Some("crash"), Some("crash"), Some("none")]);
        for (finding, class) in report
            .findings
            .iter_mut()
            .zip(["normal_use", "environment_fault"])
        {
            let damage = finding.damage.as_mut().unwrap();
            damage.trigger_class = Some(class.into());
            damage.trigger_blocks = class == "normal_use";
        }
        let markdown = render_markdown(&report, None, false);
        assert!(
            markdown.contains("- Trigger: `normal_use` — disk full"),
            "{markdown}"
        );
        assert!(
            markdown.contains("- Trigger: `environment_fault` — disk full"),
            "{markdown}"
        );
        assert!(
            markdown
                .contains("Damage: 2 crash, 1 none; not blocking for their trigger class: 1 crash"),
            "{markdown}"
        );
        assert!(
            markdown.contains("**not blocking: trigger class**"),
            "{markdown}"
        );
    }

    /// A rule that names damage on a finding the damage pass finds harmless
    /// still blocks, and the report says that the two disagree.
    #[test]
    fn a_rule_the_damage_pass_contradicts_is_flagged() {
        let mut report = report(&[Some("none")]);
        report.findings[0].gate = Some(crate::model::Gate {
            rule_id: Some("R1".into()),
            damage: Some("privilege_escalation".into()),
        });
        assert!(report.findings[0].blocks(false));
        assert!(report.findings[0].rule_disputed());
        let markdown = render_markdown(&report, None, false);
        assert!(
            markdown.contains("check that the finding belongs to the rule"),
            "{markdown}"
        );
        assert!(
            markdown.contains("1 blocking by rule although the damage pass finds no damage"),
            "{markdown}"
        );
    }

    #[test]
    fn a_project_category_is_counted_first_and_blocks() {
        let report = report(&[Some("crash"), Some("privilege_escalation"), Some("none")]);
        assert!(report.findings[1].blocks(false));
        let markdown = render_markdown(&report, None, false);
        assert!(
            markdown.contains("Damage: 1 privilege_escalation, 1 crash, 1 none"),
            "{markdown}"
        );
    }

    #[test]
    fn a_run_without_damage_classification_has_no_damage_line() {
        let markdown = render_markdown(&report(&[None, None]), None, false);
        assert!(!markdown.contains("Damage:"), "{markdown}");
    }
}
