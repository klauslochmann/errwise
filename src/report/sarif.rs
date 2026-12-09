use serde_json::{json, Value};

use crate::model::ScoredReport;

/// The SARIF rule a finding points at: its rule id when the run applied a rule
/// file, else the legacy pattern it still carries, else the tool itself.
fn rule_id_of(finding: &crate::model::ScoredFinding) -> String {
    finding
        .rule_id
        .clone()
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
        .filter_map(|finding| {
            // SARIF is a gate artefact, written only by a run that scored its
            // findings; one with no priority has no level to give it here.
            let priority = finding.priority?;
            let advisory = finding.agreement.is_some_and(|a| a.advisory);
            let refuted = finding
                .refutation
                .as_ref()
                .is_some_and(|refutation| refutation.refuted());
            // An advisory or refuted P0/P1 is reported but must not look like a
            // hard failure to a code-scanning consumer.
            let level = if advisory || refuted {
                "warning"
            } else {
                priority.sarif_level()
            };
            Some(json!({
                "ruleId": rule_id_of(finding),
                "level": level,
                "message": {
                    "text": format!("{}: {}", priority, finding.message)
                },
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
                    "priority": priority.as_str(),
                    "policy": report.policy,
                    "policyVersion": report.policy_version,
                    "matchedRule": finding.matched_rule,
                    "baselineStatus": finding.baseline_status.as_str(),
                    "unverified": finding.unverified,
                    "facts": finding.facts_used,
                    "confidence": finding.confidence,
                    "advisory": advisory,
                    "agreement": finding.agreement.map(|a| json!({
                        "runsSeen": a.runs_seen,
                        "runsTotal": a.runs_total,
                        "required": a.required,
                        "quorum": a.quorum
                    })),
                    "refuted": refuted,
                    "refutation": finding.refutation.as_ref().map(|refutation| json!({
                        "verdict": refutation.verdict,
                        "reason": refutation.reason,
                        "evidence": refutation.evidence,
                    }))
                }
            }))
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
    use crate::policy::Policy;

    #[test]
    fn sarif_has_rule_and_fingerprint() {
        let input: crate::model::ReviewInput = serde_json::from_str(
            r#"{"findings":[{"pattern_id":"EH10","path":"src/a.java","line_start":1,"line_end":2,"facts":{"failure_point":"network","failure_effect":"silent_wrong_persisted","data_class":"money","blast_radius":"request","exposure":"external_untrusted","test_covers_path":"false","observability":"logged","recoverability":"unknown"},"evidence":[{"path":"src/a.java","line":1,"quote":"x"}],"message":"m","suggestion":null,"confidence":0.9}]}"#,
        )
        .unwrap();
        let report = Policy::from_yaml(crate::policy::BUILTIN_POLICY)
            .unwrap()
            .score(&input);
        let sarif = render_sarif(&report);
        assert_eq!(sarif["runs"][0]["results"][0]["ruleId"], "EH10");
        assert!(
            sarif["runs"][0]["results"][0]["partialFingerprints"]["errwiseFingerprint"]
                .as_str()
                .unwrap()
                .contains("EH10")
        );
    }
}
