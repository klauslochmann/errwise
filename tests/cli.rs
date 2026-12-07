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
