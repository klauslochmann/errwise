use errwise::model::{PatternId, Priority, ReviewInput, ScoredReport};
use errwise::policy::{Policy, ALL_POLICY, BUILTIN_POLICY, RELIABILITY_POLICY};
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

fn reliability_input(pattern: &str, facts: serde_json::Value) -> ReviewInput {
    let mut value =
        serde_json::to_value(load("tests/fixtures/valid/swallowed-commit.json")).unwrap();
    value["findings"][0]["pattern_id"] = pattern.into();
    for (name, fact) in facts.as_object().unwrap() {
        value["findings"][0]["facts"][name] = fact.clone();
    }
    serde_json::from_value(value).unwrap()
}

#[test]
fn reliability_rules_are_fact_bounded_and_default_to_p2() {
    let policy = Policy::from_yaml(RELIABILITY_POLICY).unwrap();

    let charge = reliability_input(
        "RE13",
        serde_json::json!({"data_class": "money", "failure_effect": "silent_wrong_persisted"}),
    );
    let report = policy.score(&charge);
    assert_eq!(report.findings[0].priority, Priority::P1);
    assert_eq!(report.findings[0].matched_rule.as_deref(), Some("eh-r07"));

    let read_retry = reliability_input(
        "RE13",
        serde_json::json!({"data_class": "none", "failure_effect": "degraded_only"}),
    );
    let report = policy.score(&read_retry);
    assert_eq!(report.findings[0].priority, Priority::P2);
    assert_eq!(report.findings[0].matched_rule.as_deref(), Some("eh-r99"));

    let deadline = reliability_input(
        "RE14",
        serde_json::json!({"failure_point": "network", "blast_radius": "service"}),
    );
    let report = policy.score(&deadline);
    assert_eq!(report.findings[0].priority, Priority::P1);
    assert_eq!(report.findings[0].matched_rule.as_deref(), Some("eh-r08"));

    let unbounded = reliability_input(
        "RE15",
        serde_json::json!({"failure_point": "none_observable", "blast_radius": "service", "failure_effect": "degraded_only"}),
    );
    let report = policy.score(&unbounded);
    assert_eq!(report.findings[0].priority, Priority::P1);
    assert_eq!(report.findings[0].matched_rule.as_deref(), Some("eh-r09"));

    let race = reliability_input(
        "RE16",
        serde_json::json!({"failure_effect": "data_loss", "data_class": "business_critical"}),
    );
    let report = policy.score(&race);
    assert_eq!(report.findings[0].priority, Priority::P1);
    assert_eq!(report.findings[0].matched_rule.as_deref(), Some("eh-r10"));
}

#[test]
fn reliability_titles_and_sarif_rule_ids_are_stable() {
    use errwise::model::PatternId;
    use errwise::report::sarif::render_sarif;

    for (pattern, id, title) in [
        (PatternId::RE13, "RE13", "Non-idempotent retry"),
        (PatternId::RE14, "RE14", "Missing timeout or I/O bound"),
        (
            PatternId::RE15,
            "RE15",
            "Unbounded retry or resource growth",
        ),
        (PatternId::RE16, "RE16", "Uncoordinated concurrent access"),
    ] {
        assert_eq!(pattern.as_str(), id);
        assert_eq!(pattern.title(), title);
    }
    let input = reliability_input(
        "RE13",
        serde_json::json!({"data_class": "money", "failure_effect": "silent_wrong_persisted"}),
    );
    let report = Policy::from_yaml(RELIABILITY_POLICY).unwrap().score(&input);
    let sarif = render_sarif(&report);
    assert_eq!(sarif["runs"][0]["results"][0]["ruleId"], "RE13");
    assert_eq!(
        sarif["runs"][0]["tool"]["driver"]["rules"][0]["name"],
        "Non-idempotentretry"
    );
}

#[test]
fn all_policy_keeps_reliability_rules_behind_eh_boundaries() {
    let policy = Policy::from_yaml(ALL_POLICY).unwrap();
    // RE14 with network/service facts must reach eh-r08, not eh-r04.
    let input = reliability_input(
        "RE14",
        serde_json::json!({
            "failure_point": "network",
            "failure_effect": "hang",
            "blast_radius": "service",
            "recoverability": "recoverable_by_retry"
        }),
    );
    let report = policy.score(&input);
    assert_eq!(report.findings[0].priority, Priority::P1);
    assert_eq!(report.findings[0].matched_rule.as_deref(), Some("eh-r08"));
}

#[test]
fn readme_cites_the_reliability_sources() {
    // A Windows checkout has CRLF line endings; compare on normalized text so
    // the multi-line citations below match on every platform.
    let readme = std::fs::read_to_string("README.md")
        .unwrap()
        .replace("\r\n", "\n");
    for source in [
        "https://arxiv.org/abs/2308.05014v2",
        "https://doi.org/10.48550/arXiv.2308.05014",
        "https://arxiv.org/abs/2512.20345",
        "https://doi.org/10.48550/arXiv.2512.20345",
        "https://gartsolutions.com/software-reliability/",
    ] {
        assert!(readme.contains(source), "README is missing {source}");
    }
    assert!(readme.contains(
        "None of them
validates Errwise's precision"
    ));
}
