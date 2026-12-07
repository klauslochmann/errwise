use std::path::PathBuf;
use std::process::Command;

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_errwise"))
}

fn fixture(path: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(path)
}

#[test]
fn policy_check_uses_builtin() {
    let output = Command::new(bin())
        .args(["policy", "check"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("7 rules"));
}

#[test]
fn validate_returns_two_for_bad_quote() {
    let output = Command::new(bin())
        .args([
            "validate",
            "--input",
            fixture("tests/fixtures/invalid/bad-evidence.json")
                .to_str()
                .unwrap(),
            "--repo",
            fixture("tests/fixtures/source").to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("quote does not match"));
}

#[test]
fn validate_accepts_good_evidence() {
    let output = Command::new(bin())
        .args([
            "validate",
            "--input",
            fixture("tests/fixtures/valid/swallowed-commit.json")
                .to_str()
                .unwrap(),
            "--repo",
            fixture("tests/fixtures/source").to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn the_round_budget_is_documented_and_has_a_default() {
    let output = Command::new(bin())
        .args(["review", "repo", "--help"])
        .output()
        .unwrap();
    let help = String::from_utf8_lossy(&output.stdout);
    assert!(help.contains("--max-steps"));
    assert!(help.contains("[default: 50]"));
    assert!(help.contains("ERRWISE_MAX_STEPS"));
    // The old opt-in switch is gone: a review is a conversation, not a mode.
    assert!(!help.contains("--agentic"));
}

#[test]
fn score_works_without_an_api_key() {
    let dir = tempfile::tempdir().unwrap();
    let output = Command::new(bin())
        .args([
            "score",
            "--input",
            fixture("tests/fixtures/valid/silent-default.json")
                .to_str()
                .unwrap(),
            "--output",
            dir.path().to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let scored = std::fs::read_to_string(dir.path().join("findings.scored.json")).unwrap();
    assert!(scored.contains("\"priority\": \"P2\""));
    assert!(dir.path().join("results.sarif").is_file());
    assert!(dir.path().join("review.md").is_file());
}

#[test]
fn gym_prepare_creates_a_repo_and_counts_the_corpus() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("gym");
    let output = Command::new(bin())
        .args(["gym", "prepare", "--repo-dir", repo.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("scope error-handling, 47 seeded defects, 19 benign cases"));
    assert!(repo.join(".git").is_dir());
    assert!(repo.join("src/api.rs").is_file());
    assert!(repo.join("src/http_gateway.rs").is_file());
    assert!(repo.join("src/reliability.rs").is_file());
    assert!(repo.join("cases.json").is_file());
    assert!(repo.join("policy.yaml").is_file());
}

#[test]
fn gym_score_works_offline_on_raw_findings() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("raw.json");
    std::fs::write(
        &input,
        r#"{
          "findings": [
            {
              "pattern_id": "EH02",
              "path": "src/api.rs",
              "line_start": 50,
              "line_end": 50,
              "facts": {
                "failure_point": "unknown",
                "failure_effect": "unknown",
                "data_class": "unknown",
                "blast_radius": "unknown",
                "exposure": "unknown",
                "test_covers_path": "unknown",
                "observability": "unknown",
                "recoverability": "unknown"
              },
              "evidence": [{"path": "src/api.rs", "line": 50, "quote": "    let _ = verify_signature(body, signature);"}],
              "message": "signature verification is ignored",
              "suggestion": null,
              "confidence": 0.9
            },
            {
              "pattern_id": "EH01",
              "path": "src/api.rs",
              "line_start": 89,
              "line_end": 89,
              "facts": {
                "failure_point": "unknown",
                "failure_effect": "unknown",
                "data_class": "unknown",
                "blast_radius": "unknown",
                "exposure": "unknown",
                "test_covers_path": "unknown",
                "observability": "unknown",
                "recoverability": "unknown"
              },
              "evidence": [{"path": "src/api.rs", "line": 89, "quote": "    let _ = subscribers.send(event.to_string());"}],
              "message": "subscriber send is best effort",
              "suggestion": null,
              "confidence": 0.4
            }
          ]
        }"#,
    )
    .unwrap();
    let output = Command::new(bin())
        .args([
            "gym",
            "score",
            "--input",
            input.to_str().unwrap(),
            "--output",
            dir.path().to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    // One seeded defect (api-signature-ignored) and one benign case
    // (api-broadcast) were deliberately included.
    assert!(stdout.contains("1 found, 51 missed"));
    assert!(stdout.contains("1 wrongly flagged, 24 clean"));
    assert!(stdout.contains("precision 0.500"));
    assert!(stdout.contains("recall 0.019"));
    let report = std::fs::read_to_string(dir.path().join("gym.json")).unwrap();
    assert!(report.contains("api-signature-ignored"));
    assert!(report.contains("api-broadcast"));
    assert!(dir.path().join("gym.md").is_file());
}

#[test]
fn gym_score_accepts_an_already_scored_report() {
    let dir = tempfile::tempdir().unwrap();
    let raw = dir.path().join("raw.json");
    std::fs::write(&raw, r#"{"findings": []}"#).unwrap();
    let scored_dir = dir.path().join("scored");
    let output = Command::new(bin())
        .args([
            "score",
            "--input",
            raw.to_str().unwrap(),
            "--output",
            scored_dir.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    let output = Command::new(bin())
        .args([
            "gym",
            "score",
            "--input",
            scored_dir.join("findings.scored.json").to_str().unwrap(),
            "--output",
            dir.path().to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("52 missed"));
}

#[test]
fn gym_help_lists_the_three_subcommands() {
    let output = Command::new(bin())
        .args(["gym", "--help"])
        .output()
        .unwrap();
    let help = String::from_utf8_lossy(&output.stdout);
    assert!(help.contains("prepare"));
    assert!(help.contains("run"));
    assert!(help.contains("score"));
}
