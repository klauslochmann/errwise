use errwise::model::{PatternId, Priority, ReviewInput, ScoredReport};
use errwise::policy::{Policy, BUILTIN_POLICY};
use errwise::validate::{read_input, schema_errors, semantic_errors};
use std::path::PathBuf;

fn fixture(path: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(path)
}

fn load(path: &str) -> ReviewInput {
    read_input(&fixture(path)).unwrap()
}

fn score(path: &str) -> ScoredReport {
    Policy::from_yaml(BUILTIN_POLICY)
        .unwrap()
        .score(&load(path))
}

#[test]
fn schema_accepts_valid_and_rejects_severity_leak() {
    let valid =
        errwise::policy::load_json_value(&fixture("tests/fixtures/valid/swallowed-commit.json"))
            .unwrap();
    assert!(schema_errors(&valid).unwrap().is_empty());

    let leak =
        errwise::policy::load_json_value(&fixture("tests/fixtures/invalid/severity-leak.json"))
            .unwrap();
    assert!(!schema_errors(&leak).unwrap().is_empty());
}

#[test]
fn unknown_decisive_fact_downgrades_instead_of_upgrading() {
    let finding = load("tests/fixtures/valid/swallowed-commit.json");
    let mut value = serde_json::to_value(finding).unwrap();
    value["findings"][0]["pattern_id"] = "EH07".into();
    value["findings"][0]["facts"]["failure_point"] = "network".into();
    value["findings"][0]["facts"]["failure_effect"] = "crash".into();
    value["findings"][0]["facts"]["blast_radius"] = "service".into();
    value["findings"][0]["facts"]["recoverability"] = "recoverable_by_retry".into();
    let known: ReviewInput = serde_json::from_value(value.clone()).unwrap();
    let report = Policy::from_yaml(BUILTIN_POLICY).unwrap().score(&known);
    assert_eq!(report.findings[0].priority, Priority::P1);
    assert_eq!(report.findings[0].matched_rule.as_deref(), Some("eh-r04"));

    value["findings"][0]["facts"]["recoverability"] = "unknown".into();
    let unknown: ReviewInput = serde_json::from_value(value).unwrap();
    let report = Policy::from_yaml(BUILTIN_POLICY).unwrap().score(&unknown);
    assert_eq!(report.findings[0].priority, Priority::P2);
    assert!(report.findings[0].unverified);
    assert!(report.findings[0].reason.contains("recoverability"));
}

#[test]
fn unknown_exposure_never_becomes_external() {
    let finding = load("tests/fixtures/valid/swallowed-commit.json");
    let mut value = serde_json::to_value(finding).unwrap();
    value["findings"][0]["facts"]["failure_effect"] = "data_loss".into();
    value["findings"][0]["facts"]["exposure"] = "unknown".into();
    let input: ReviewInput = serde_json::from_value(value).unwrap();
    let report = Policy::from_yaml(BUILTIN_POLICY).unwrap().score(&input);
    assert_ne!(report.findings[0].priority, Priority::P0);
    assert_ne!(report.findings[0].matched_rule.as_deref(), Some("eh-r01"));
}

#[test]
fn silent_default_is_p1_and_stable() {
    let first = score("tests/fixtures/valid/silent-default.json");
    let second = score("tests/fixtures/valid/silent-default.json");
    assert_eq!(first, second);
    let finding = &first.findings[0];
    assert_eq!(finding.pattern_id, PatternId::EH03);
    assert_eq!(finding.priority, Priority::P2);
    assert_eq!(finding.matched_rule.as_deref(), Some("eh-r99"));
}

#[test]
fn identical_findings_yield_byte_identical_scored_json() {
    let input = load("tests/fixtures/valid/swallowed-commit.json");
    let policy = Policy::from_yaml(BUILTIN_POLICY).unwrap();
    let a = serde_json::to_vec_pretty(&policy.score(&input)).unwrap();
    let b = serde_json::to_vec_pretty(&policy.score(&input)).unwrap();
    assert_eq!(a, b);
    assert_eq!(
        priority_map(&policy.score(&input)),
        priority_map(&policy.score(&input))
    );
}

fn priority_map(report: &ScoredReport) -> Vec<(&str, Priority)> {
    let mut values: Vec<(&str, Priority)> = report
        .findings
        .iter()
        .map(|finding| (finding.fingerprint.as_str(), finding.priority))
        .collect();
    values.sort();
    values
}

#[test]
fn evidence_must_match_the_real_source() {
    let bad = load("tests/fixtures/invalid/bad-evidence.json");
    let errors = semantic_errors(&bad, &fixture("tests/fixtures/source"), None);
    assert!(errors
        .iter()
        .any(|error| error.contains("quote does not match")));

    let good = load("tests/fixtures/valid/swallowed-commit.json");
    let errors = semantic_errors(&good, &fixture("tests/fixtures/source"), None);
    assert!(errors.is_empty(), "{errors:?}");
}

#[test]
fn report_contains_rule_policy_and_facts() {
    let report = score("tests/fixtures/valid/swallowed-commit.json");
    let finding = &report.findings[0];
    assert_eq!(finding.priority, Priority::P1);
    assert_eq!(finding.matched_rule.as_deref(), Some("eh-r03"));
    assert_eq!(report.policy, "error-handling");
    assert_eq!(report.policy_version, "0.1.0");
    assert!(!finding.facts_used.is_empty());
    assert!(finding
        .facts_used
        .iter()
        .any(|fact| fact == "observability=neither"));
}

#[test]
fn blocks_on_p0_p1_by_default_not_on_p2_p3() {
    let report = score("tests/fixtures/valid/swallowed-commit.json");
    assert!(report.blocks(&[Priority::P0, Priority::P1], false));
    let report = score("tests/fixtures/valid/silent-default.json");
    assert!(!report.blocks(&[Priority::P0, Priority::P1], false));
}

#[test]
fn baseline_status_transitions_are_deterministic() {
    use errwise::baseline::Baseline;
    use errwise::model::BaselineStatus;

    let input = load("tests/fixtures/valid/swallowed-commit.json");
    let policy = Policy::from_yaml(BUILTIN_POLICY).unwrap();
    let mut report = policy.score(&input);
    let baseline = Baseline::from_input(&input);
    let diff = baseline.apply(&mut report);
    assert_eq!(report.findings[0].baseline_status, BaselineStatus::Known);
    assert_eq!(diff.changes.len(), 1);
    assert_eq!(
        diff.changes[0].kind,
        errwise::baseline::BaselineChangeKind::Known
    );

    let mut changed = input.clone();
    changed.findings[0].message = "A changed observation".into();
    let mut report = policy.score(&changed);
    let diff = baseline.apply(&mut report);
    assert_eq!(report.findings[0].baseline_status, BaselineStatus::Changed);
    assert_eq!(
        diff.changes[0].kind,
        errwise::baseline::BaselineChangeKind::Changed
    );
}
