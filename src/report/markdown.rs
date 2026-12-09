use std::fmt::Write;

use crate::baseline::{baseline_summary, BaselineDiff};
use crate::model::{Priority, ScoredFinding, ScoredReport};

pub fn render_markdown(report: &ScoredReport, baseline: Option<&BaselineDiff>) -> String {
    let mut out = String::new();
    let counts = report.counts();
    let _ = writeln!(out, "## Errwise error-handling and reliability review");
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "Policy `{}` v{} · {} finding(s): P0 {}, P1 {}, P2 {}, P3 {}",
        report.policy,
        report.policy_version,
        report.findings.len(),
        counts[0],
        counts[1],
        counts[2],
        counts[3]
    );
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
    let refuted = report
        .findings
        .iter()
        .filter(|finding| finding.refutation.as_ref().is_some_and(|r| r.refuted()))
        .count();
    if refuted > 0 {
        let _ = writeln!(out);
        let _ = writeln!(
            out,
            "{refuted} finding(s) were refuted by the counter-check and do not block."
        );
    }
    for priority in [Priority::P0, Priority::P1, Priority::P2, Priority::P3] {
        let findings: Vec<&ScoredFinding> = report
            .findings
            .iter()
            .filter(|finding| finding.priority == Some(priority))
            .collect();
        if findings.is_empty() {
            continue;
        }
        let _ = writeln!(out);
        let _ = writeln!(out, "### {priority}");
        for finding in findings {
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
            let _ = writeln!(
                out,
                "- Rule: `{}` · {}{}",
                finding.matched_rule.as_deref().unwrap_or("default"),
                finding.reason,
                if finding.unverified {
                    " · **unverified**"
                } else {
                    ""
                }
            );
            if !finding.facts_used.is_empty() {
                let _ = writeln!(out, "- Facts: {}", finding.facts_used.join(", "));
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
