use errwise::model::{Priority, ReviewInput, ScoredReport};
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
    assert_eq!(report.findings[0].priority, Some(Priority::P1));
    assert_eq!(report.findings[0].matched_rule.as_deref(), Some("eh-r04"));

    value["findings"][0]["facts"]["recoverability"] = "unknown".into();
    let unknown: ReviewInput = serde_json::from_value(value).unwrap();
    let report = Policy::from_yaml(BUILTIN_POLICY).unwrap().score(&unknown);
    assert_eq!(report.findings[0].priority, Some(Priority::P2));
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
    assert_ne!(report.findings[0].priority, Some(Priority::P0));
    assert_ne!(report.findings[0].matched_rule.as_deref(), Some("eh-r01"));
}

#[test]
fn silent_default_is_p1_and_stable() {
    // EH03 "silent wrong default" produces `silent_wrong_value`, which no P0
    // rule accepts — eh-r01 lists `silent_wrong_persisted`, not this. Without
    // the middle band the finding fell through to eh-r99 and was reported as
    // non-blocking P2, so a wrong value computed on a real error path never
    // failed a build. It is a concrete defect and now grades P1, blocking.
    let first = score("tests/fixtures/valid/silent-default.json");
    let second = score("tests/fixtures/valid/silent-default.json");
    assert_eq!(first, second);
    let finding = &first.findings[0];
    assert!(
        finding.pattern_id.is_none(),
        "a submission no longer names a pattern"
    );
    assert_eq!(finding.priority, Some(Priority::P1));
    // Without a pattern the middle band no longer needs it: the finding is
    // claimed by the unobserved-path band, and still blocks as P1.
    assert_eq!(finding.matched_rule.as_deref(), Some("eh-r03"));
    assert!(!finding.unverified);
}

#[test]
fn the_middle_band_grades_concrete_defects_p1() {
    let policy = Policy::from_yaml(BUILTIN_POLICY).unwrap();
    // Every effect the rule names, with facts that satisfy no P0 rule (no
    // external exposure, no material data class) and no downgrade rule (not
    // tested, not observed). Each must reach eh-r11 rather than eh-r99.
    for effect in [
        "crash",
        "hang",
        "silent_wrong_value",
        "silent_wrong_persisted",
        "data_loss",
        "partial_write",
        "auth_bypass",
        "leak",
    ] {
        let input = middle_band_input("EH01", effect, "neither", "unknown");
        let report = policy.score(&input);
        let finding = &report.findings[0];
        assert_eq!(
            finding.priority,
            Some(Priority::P1),
            "{effect} should be P1, got {} via {:?}",
            finding.priority.unwrap().as_str(),
            finding.matched_rule
        );
        assert_eq!(finding.matched_rule.as_deref(), Some("eh-r11"));
        assert!(!finding.unverified, "{effect} should not be unverified");
        assert_eq!(
            finding.facts_used,
            vec!["failure_effect=".to_string() + effect]
        );
        assert!(report.blocks(&[Priority::P0, Priority::P1], false));
    }
}

#[test]
fn the_middle_band_excludes_the_weak_and_the_unknown_effect() {
    let policy = Policy::from_yaml(BUILTIN_POLICY).unwrap();

    // `degraded_only` is the weakest effect: eh-r06 grades a tested, observed
    // path P3 for it, so the middle band must not promote it to blocking P1.
    let degraded = middle_band_input("EH01", "degraded_only", "neither", "unknown");
    let report = policy.score(&degraded);
    assert_eq!(report.findings[0].priority, Some(Priority::P2));
    assert_eq!(report.findings[0].matched_rule.as_deref(), Some("eh-r99"));

    // `unknown` is not evidence: it is not in the rule's effect list, so the
    // finding stays P2 and does not block. (eh-r99 is a rule, not the dead
    // fallback, so `unverified` is false here — the point is the priority.)
    let unknown = middle_band_input("EH01", "unknown", "neither", "unknown");
    let report = policy.score(&unknown);
    let finding = &report.findings[0];
    assert_eq!(finding.priority, Some(Priority::P2));
    assert_eq!(finding.matched_rule.as_deref(), Some("eh-r99"));
    assert!(!report.blocks(&[Priority::P0, Priority::P1], false));
}

#[test]
fn the_middle_band_never_preempts_a_more_specific_rule() {
    let policy = Policy::from_yaml(BUILTIN_POLICY).unwrap();

    // Externally reachable data damage is still P0 (eh-r01), not P1: the
    // middle band sits below the P0 rules.
    let mut value =
        serde_json::to_value(middle_band_input("EH01", "data_loss", "neither", "unknown")).unwrap();
    value["findings"][0]["facts"]["exposure"] = "external_untrusted".into();
    let input: ReviewInput = serde_json::from_value(value).unwrap();
    let report = policy.score(&input);
    assert_eq!(report.findings[0].priority, Some(Priority::P0));
    assert_eq!(report.findings[0].matched_rule.as_deref(), Some("eh-r01"));

    // A tested, observed path still downgrades (eh-r05) even though its effect
    // is one the middle band would otherwise claim.
    let observed = middle_band_input("EH01", "crash", "propagated", "true");
    let report = policy.score(&observed);
    assert_eq!(report.findings[0].priority, Some(Priority::P2));
    assert_eq!(report.findings[0].matched_rule.as_deref(), Some("eh-r05"));
}

#[test]
fn no_error_handling_pattern_falls_through_to_the_default() {
    let policy = Policy::from_yaml(BUILTIN_POLICY).unwrap();
    // The original bug was a gap: an EH pattern with a concrete effect and no
    // P0 gate matched no rule and landed on eh-r99. EH02/EH04/EH10 legitimately
    // hit the more specific eh-r03 first, so the assertion is that the pattern
    // is claimed by *some* real rule, never by the catch-all.
    for index in 1..=12 {
        let pattern = format!("EH{index:02}");
        let input = middle_band_input(&pattern, "crash", "neither", "unknown");
        let report = policy.score(&input);
        let rule = report.findings[0].matched_rule.as_deref();
        assert_ne!(
            rule,
            Some("eh-r99"),
            "{pattern} fell through to the catch-all"
        );
        assert!(rule.is_some(), "{pattern} matched nothing at all");
    }
}

#[test]
fn the_reliability_policy_carries_only_its_own_middle_band() {
    // The reliability profile has no EH patterns, so eh-r11 does not belong
    // there and must not appear — but its RE counterpart eh-r12 does, and it
    // is what closes the same gap for RE13..RE16.
    let policy = Policy::from_yaml(RELIABILITY_POLICY).unwrap();
    assert!(policy.rules.iter().all(|rule| rule.id != "eh-r11"));
    assert!(policy.rules.iter().any(|rule| rule.id == "eh-r12"));

    // A concrete RE defect without the material gates is now blocking P1.
    let input = reliability_input(
        "RE15",
        serde_json::json!({"failure_effect": "hang", "blast_radius": "request"}),
    );
    let report = policy.score(&input);
    assert_eq!(report.findings[0].matched_rule.as_deref(), Some("eh-r12"));
    assert_eq!(report.findings[0].priority, Some(Priority::P1));
    assert!(report.blocks(&[Priority::P0, Priority::P1], false));

    // The weakest effect still stays with the catch-all.
    let degraded = reliability_input(
        "RE15",
        serde_json::json!({"failure_effect": "degraded_only", "blast_radius": "request"}),
    );
    let report = policy.score(&degraded);
    assert_eq!(report.findings[0].matched_rule.as_deref(), Some("eh-r99"));
    assert_eq!(report.findings[0].priority, Some(Priority::P2));
}

#[test]
fn the_reliability_middle_band_never_preempts_a_specific_rule() {
    let policy = Policy::from_yaml(RELIABILITY_POLICY).unwrap();
    // A material case still reaches its specific rule: eh-r09 for a
    // service-wide RE15, eh-r08 for a networked RE14, eh-r07 for a money RE13.
    for (pattern, facts, rule) in [
        (
            "RE15",
            serde_json::json!({"failure_effect": "hang", "blast_radius": "service"}),
            "eh-r09",
        ),
        (
            "RE14",
            serde_json::json!({"failure_effect": "hang", "failure_point": "network", "blast_radius": "service"}),
            "eh-r08",
        ),
        (
            "RE13",
            serde_json::json!({"failure_effect": "silent_wrong_persisted", "data_class": "money"}),
            "eh-r07",
        ),
    ] {
        let report = policy.score(&reliability_input(pattern, facts));
        assert_eq!(
            report.findings[0].matched_rule.as_deref(),
            Some(rule),
            "{pattern} should still reach {rule}"
        );
    }
}

#[test]
fn the_reliability_band_agrees_between_the_reliability_and_all_policies() {
    // The two policies share eh-r07..eh-r10 and eh-r12. For any RE input the
    // reliability profile and the combined profile must reach the same rule,
    // otherwise a finding's priority would depend on which scope ran.
    let reliability = Policy::from_yaml(RELIABILITY_POLICY).unwrap();
    let combined = Policy::from_yaml(ALL_POLICY).unwrap();
    for pattern in ["RE13", "RE14", "RE15", "RE16"] {
        for effect in [
            "crash",
            "hang",
            "silent_wrong_value",
            "data_loss",
            "partial_write",
            "degraded_only",
            "unknown",
        ] {
            for (blast, data, point) in [
                ("request", "none", "io"),
                ("service", "money", "network"),
                ("process", "unknown", "none_observable"),
            ] {
                let facts = serde_json::json!({
                    "failure_effect": effect,
                    "blast_radius": blast,
                    "data_class": data,
                    "failure_point": point,
                });
                let a = reliability.score(&reliability_input(pattern, facts.clone()));
                let b = combined.score(&reliability_input(pattern, facts.clone()));
                assert_eq!(
                    (
                        a.findings[0].matched_rule.as_deref(),
                        a.findings[0].priority
                    ),
                    (
                        b.findings[0].matched_rule.as_deref(),
                        b.findings[0].priority
                    ),
                    "{pattern}/{effect}/{blast}/{data}/{point} differs between profiles"
                );
            }
        }
    }
}

#[test]
fn the_combined_policy_carries_both_middle_bands_and_a_new_version() {
    let policy = Policy::from_yaml(ALL_POLICY).unwrap();
    assert_eq!(policy.version, "0.4.0");
    assert!(policy.rules.iter().any(|rule| rule.id == "eh-r11"));
    assert!(policy.rules.iter().any(|rule| rule.id == "eh-r12"));
    let input = middle_band_input("EH01", "crash", "neither", "unknown");
    let report = policy.score(&input);
    assert_eq!(report.findings[0].matched_rule.as_deref(), Some("eh-r11"));
    // And the RE band works in the combined profile too.
    let re = reliability_input(
        "RE14",
        serde_json::json!({"failure_effect": "hang", "failure_point": "io", "blast_radius": "request"}),
    );
    let report = policy.score(&re);
    assert_eq!(report.findings[0].matched_rule.as_deref(), Some("eh-r12"));
    assert_eq!(report.findings[0].priority, Some(Priority::P1));
}

/// A finding whose facts satisfy no P0 rule and no downgrade rule, so only the
/// middle band can claim it. Everything except the three varied facts is held
/// at the values that keep the P0 gates closed.
fn middle_band_input(
    pattern: &str,
    effect: &str,
    observability: &str,
    test_covers_path: &str,
) -> ReviewInput {
    let mut value =
        serde_json::to_value(load("tests/fixtures/valid/swallowed-commit.json")).unwrap();
    value["findings"][0]["pattern_id"] = pattern.into();
    let facts = value["findings"][0]["facts"].as_object_mut().unwrap();
    facts.insert("failure_effect".into(), effect.into());
    facts.insert("observability".into(), observability.into());
    facts.insert("test_covers_path".into(), test_covers_path.into());
    // Closed P0 gates: no external exposure, no material data class.
    facts.insert("exposure".into(), "operator_only".into());
    facts.insert("data_class".into(), "none".into());
    serde_json::from_value(value).unwrap()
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
        .map(|finding| (finding.fingerprint.as_str(), finding.priority.unwrap()))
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
    assert_eq!(finding.priority, Some(Priority::P1));
    assert_eq!(finding.matched_rule.as_deref(), Some("eh-r03"));
    assert_eq!(report.policy, "error-handling");
    assert_eq!(report.policy_version, "0.2.0");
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
    // A middle-band P1 blocks too: the default `--fail-on P0,P1` is what makes
    // the new rule visible in CI rather than a quieter P2.
    let report = score("tests/fixtures/valid/silent-default.json");
    assert!(report.blocks(&[Priority::P0, Priority::P1], false));
    // And it is still not P0.
    assert!(!report.blocks(&[Priority::P0], false));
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
    assert_eq!(report.findings[0].priority, Some(Priority::P1));
    assert_eq!(report.findings[0].matched_rule.as_deref(), Some("eh-r07"));

    let read_retry = reliability_input(
        "RE13",
        serde_json::json!({"data_class": "none", "failure_effect": "degraded_only"}),
    );
    let report = policy.score(&read_retry);
    assert_eq!(report.findings[0].priority, Some(Priority::P2));
    assert_eq!(report.findings[0].matched_rule.as_deref(), Some("eh-r99"));

    let deadline = reliability_input(
        "RE14",
        serde_json::json!({"failure_point": "network", "blast_radius": "service"}),
    );
    let report = policy.score(&deadline);
    assert_eq!(report.findings[0].priority, Some(Priority::P1));
    assert_eq!(report.findings[0].matched_rule.as_deref(), Some("eh-r08"));

    let unbounded = reliability_input(
        "RE15",
        serde_json::json!({"failure_point": "none_observable", "blast_radius": "service", "failure_effect": "degraded_only"}),
    );
    let report = policy.score(&unbounded);
    assert_eq!(report.findings[0].priority, Some(Priority::P1));
    assert_eq!(report.findings[0].matched_rule.as_deref(), Some("eh-r09"));

    let race = reliability_input(
        "RE16",
        serde_json::json!({"failure_effect": "data_loss", "data_class": "business_critical"}),
    );
    let report = policy.score(&race);
    assert_eq!(report.findings[0].priority, Some(Priority::P1));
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
        "RE13"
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
    assert_eq!(report.findings[0].priority, Some(Priority::P1));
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
