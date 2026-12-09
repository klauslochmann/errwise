use std::fmt::Write;

use crate::baseline::{baseline_summary, BaselineDiff};
use crate::model::{ScoredFinding, ScoredReport};

pub fn render_markdown(report: &ScoredReport, baseline: Option<&BaselineDiff>) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "## Errwise error-handling and reliability review");
    let _ = writeln!(out);
    let blocking = report
        .findings
        .iter()
        .filter(|finding| finding.gate.as_ref().is_some_and(|gate| gate.blocks()))
        .count();
    let _ = writeln!(
        out,
        "{} finding(s); {blocking} blocking",
        report.findings.len()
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

    // A rule decides what is blocking, so a reader sees the blocking findings
    // first and everything else as reported.
    let blocking_findings: Vec<&ScoredFinding> = report
        .findings
        .iter()
        .filter(|finding| finding.gate.as_ref().is_some_and(|gate| gate.blocks()))
        .collect();
    let reported: Vec<&ScoredFinding> = report
        .findings
        .iter()
        .filter(|finding| !finding.gate.as_ref().is_some_and(|gate| gate.blocks()))
        .collect();
    for (heading, group) in [
        ("### Blocking", blocking_findings),
        ("### Reported", reported),
    ] {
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
                        "- Rule: `{}` · {} · anchor {}{}",
                        gate.rule_id.as_deref().unwrap_or("none"),
                        if gate.blocks() {
                            "blocking"
                        } else {
                            "advisory"
                        },
                        if gate.anchor.matched {
                            "matched".to_string()
                        } else {
                            format!(
                                "not matched — {}",
                                gate.anchor.reason.as_deref().unwrap_or("no reason")
                            )
                        },
                        if finding.rule_id.is_none() {
                            " · the finding named no rule"
                        } else {
                            ""
                        }
                    );
                }
                None => {
                    let _ = writeln!(out, "- No rule file: this finding cannot block.");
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
