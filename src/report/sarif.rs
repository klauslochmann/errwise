use serde_json::{json, Value};

use crate::model::{Category, ScoredReport};

/// The SARIF rule a finding points at: its rule id when the run applied a rule
/// file, else the legacy pattern it still carries, else the tool itself.
fn rule_id_of(finding: &crate::model::ScoredFinding) -> String {
    finding
        .gate
        .as_ref()
        .and_then(|gate| gate.rule_id.clone())
        .or_else(|| finding.rule_id.clone())
        .or_else(|| {
            finding
                .pattern_id
                .map(|pattern| pattern.as_str().to_string())
        })
        .unwrap_or_else(|| "errwise".to_string())
}

pub fn render_sarif(report: &ScoredReport) -> Value {
    let mut rule_ids: Vec<String> = report.findings.iter().map(rule_id_of).collect();
    rule_ids.sort();
    rule_ids.dedup();
    let rules: Vec<Value> = rule_ids
        .iter()
        .map(|id| {
            json!({
                "id": id,
                "name": id,
                "shortDescription": { "text": id },
                "helpUri": "https://github.com/klauslochmann/errwise",
                "properties": {
                    "category": "reliability",
                    "tags": ["error-handling", "reliability"]
                }
            })
        })
        .collect();
    let results: Vec<Value> = report
        .findings
        .iter()
        .map(|finding| {
            let advisory = finding.agreement.is_some_and(|a| a.advisory);
            // Three categories, three SARIF levels. Only a blocking finding fails
            // a scan. An undecided counter-check is a `warning` like any other
            // non-blocking finding; a refuted one is a `note`, because the run
            // itself says the defect is probably not there.
            let category = finding.category(false);
            let level = match category {
                Category::Blocking => "error",
                Category::NonBlocking => "warning",
                Category::LikelyFalsePositive => "note",
            };
            json!({
                "ruleId": rule_id_of(finding),
                "level": level,
                "message": { "text": finding.message },
                "locations": [{
                    "physicalLocation": {
                        "artifactLocation": { "uri": finding.path },
                        "region": {
                            "startLine": finding.line_start,
                            "endLine": finding.line_end
                        }
                    }
                }],
                "partialFingerprints": {
                    "errwiseFingerprint": finding.fingerprint
                },
                "properties": {
                    "rule": finding.gate.as_ref().and_then(|gate| gate.rule_id.clone()),
                    "baselineStatus": finding.baseline_status.as_str(),
                    "confidence": finding.confidence,
                    "blocking": category == Category::Blocking,
                    "category": category.as_str(),
                    "advisory": advisory,
                    "agreement": finding.agreement.map(|a| json!({
                        "runsSeen": a.runs_seen,
                        "runsTotal": a.runs_total,
                        "required": a.required,
                        "quorum": a.quorum
                    })),
                    "refuted": finding
                        .refutation
                        .as_ref()
                        .is_some_and(|refutation| refutation.refuted()),
                    "refutation": finding.refutation.as_ref().map(|refutation| json!({
                        "verdict": refutation.verdict,
                        "reason": refutation.reason,
                        "evidence": refutation.evidence,
                    }))
                }
            })
        })
        .collect();
    json!({
        "$schema": "https://json.schemastore.org/sarif-2.1.0.json",
        "version": "2.1.0",
        "runs": [{
            "tool": {
                "driver": {
                    "name": "Errwise",
                    "informationUri": "https://github.com/klauslochmann/errwise",
                    "semanticVersion": env!("CARGO_PKG_VERSION"),
                    "rules": rules
                }
            },
            "results": results
        }]
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Anchor, ReviewInput, ScoredReport};
    use crate::rules::Disposition;

    fn report_with(disposition: Disposition, anchor_matched: bool) -> ScoredReport {
        let input: ReviewInput = serde_json::from_str(
            r#"{"findings":[{"pattern_id":"EH10","path":"src/a.java","line_start":1,"line_end":2,"evidence":[{"path":"src/a.java","line":1,"quote":"x"}],"message":"m","suggestion":null,"confidence":0.9}]}"#,
        )
        .unwrap();
        let mut report = ScoredReport::unscored(&input.findings);
        report.findings[0].gate = Some(crate::model::Gate {
            rule_id: Some("er-r01".into()),
            disposition,
            anchor: Anchor {
                hint: Some("pass".into()),
                line: Some(1),
                matched: anchor_matched,
                reason: (!anchor_matched).then(|| "the idiom is not on the line".into()),
            },
        });
        report
    }

    #[test]
    fn the_three_categories_are_three_sarif_levels() {
        let refutation = |verdict: &str| crate::model::Refutation {
            verdict: verdict.into(),
            reason: "because".into(),
            evidence: Vec::new(),
            model: "m".into(),
            prompt_sha256: "p".into(),
            schema_sha256: "s".into(),
            usage: None,
        };
        let level = |verdict: Option<&str>| {
            let mut report = report_with(Disposition::Blocking, true);
            report.findings[0].refutation = verdict.map(refutation);
            let sarif = render_sarif(&report);
            sarif["runs"][0]["results"][0]["level"].clone()
        };
        // A blocking rule with a matching anchor is the only hard failure.
        assert_eq!(level(None), "error");
        assert_eq!(level(Some("stands")), "error");
        // A finding nobody could settle is reported, not failed.
        assert_eq!(level(Some("unsure")), "warning");
        // And one the counter-check refuted is a note: the run says it is
        // probably not a defect at all.
        assert_eq!(level(Some("refuted")), "note");
    }

    #[test]
    fn sarif_names_the_rule_and_the_fingerprint() {
        let report = report_with(Disposition::Blocking, true);
        let sarif = render_sarif(&report);
        assert_eq!(sarif["runs"][0]["results"][0]["ruleId"], "er-r01");
        assert_eq!(sarif["runs"][0]["results"][0]["level"], "error");
        assert!(
            sarif["runs"][0]["results"][0]["partialFingerprints"]["errwiseFingerprint"]
                .as_str()
                .unwrap()
                .contains("EH10")
        );
    }

    #[test]
    fn an_unanchored_or_advisory_finding_is_only_a_warning() {
        let unanchored = render_sarif(&report_with(Disposition::Blocking, false));
        assert_eq!(unanchored["runs"][0]["results"][0]["level"], "warning");
        let advisory = render_sarif(&report_with(Disposition::Advisory, true));
        assert_eq!(advisory["runs"][0]["results"][0]["level"], "warning");
    }
}
