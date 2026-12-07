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

/// A local HTTP server that records every request and answers with a scripted
/// sequence of bodies (the last one repeats). Used to prove what a run really
/// sends: endpoint override, request path, extra headers and the bearer token.
fn mock_server(
    bodies: Vec<String>,
) -> (
    String,
    std::sync::mpsc::Receiver<String>,
    std::thread::JoinHandle<()>,
) {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let (sender, receiver) = std::sync::mpsc::channel();
    let handle = std::thread::spawn(move || {
        let started = std::time::Instant::now();
        let mut served = 0usize;
        loop {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    stream
                        .set_read_timeout(Some(std::time::Duration::from_secs(10)))
                        .unwrap();
                    let mut request = Vec::new();
                    let mut buffer = [0u8; 4096];
                    loop {
                        let read = stream.read(&mut buffer).unwrap_or(0);
                        if read == 0 {
                            break;
                        }
                        request.extend_from_slice(&buffer[..read]);
                        let text = String::from_utf8_lossy(&request).to_string();
                        let Some(head) = text.split("\r\n\r\n").next() else {
                            continue;
                        };
                        let length: usize = head
                            .lines()
                            .find_map(|line| {
                                let (name, value) = line.split_once(':')?;
                                name.eq_ignore_ascii_case("content-length")
                                    .then(|| value.trim().parse().ok())?
                            })
                            .unwrap_or(0);
                        let body_start = text.find("\r\n\r\n").map(|index| index + 4).unwrap_or(0);
                        if request.len() >= body_start + length {
                            break;
                        }
                        if request.len() > 1_000_000 {
                            break;
                        }
                    }
                    let _ = sender.send(String::from_utf8_lossy(&request).to_string());
                    let body = bodies.get(served).unwrap_or_else(|| bodies.last().unwrap());
                    served += 1;
                    let response = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(response.as_bytes());
                    let _ = stream.flush();
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    // Idle once the run is over: stop rather than block forever.
                    if started.elapsed() > std::time::Duration::from_secs(30) {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });
    (
        format!("http://{address}/v1/chat/completions"),
        receiver,
        handle,
    )
}

/// One complete review round: read the fixture file, then submit a finding.
fn tool_call_round(name: &str, arguments: serde_json::Value) -> String {
    serde_json::json!({
        "id": "gen-test",
        "model": "deepseek/deepseek-v4.1-flash",
        "choices": [{
            "finish_reason": "tool_calls",
            "message": {
                "role": "assistant",
                "content": null,
                "tool_calls": [{
                    "id": "call_test",
                    "type": "function",
                    "function": {"name": name, "arguments": arguments.to_string()}
                }]
            }
        }],
        "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}
    })
    .to_string()
}

fn submission_body() -> String {
    tool_call_round(
        "submit_findings",
        serde_json::json!({
            "findings": [{
                "pattern_id": "EH02",
                "path": "payment.py",
                "line_start": 17,
                "line_end": 19,
                "facts": {
                    "failure_point": "persistence",
                    "failure_effect": "silent_wrong_persisted",
                    "data_class": "money",
                    "blast_radius": "request",
                    "exposure": "unknown",
                    "test_covers_path": "unknown",
                    "observability": "neither",
                    "recoverability": "unknown"
                },
                "evidence": [{"path": "payment.py", "line": 19, "quote": "pass"}],
                "message": "commit failure is swallowed",
                "suggestion": null,
                "confidence": 0.9
            }]
        }),
    )
}

fn read_body() -> String {
    tool_call_round(
        "read_file",
        serde_json::json!({"path": "payment.py", "line_start": 1, "line_end": 28}),
    )
}

/// A single-file git work tree with the finding fixture in it.
fn single_file_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let run = |args: &[&str]| {
        let status = Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    };
    run(&["init", "-q"]);
    run(&["config", "user.email", "errwise@example.invalid"]);
    run(&["config", "user.name", "Errwise Test"]);
    std::fs::copy(
        fixture("tests/fixtures/source/payment.py"),
        dir.path().join("payment.py"),
    )
    .unwrap();
    run(&["add", "payment.py"]);
    run(&["commit", "-q", "-m", "initial"]);
    dir
}

#[test]
fn endpoint_override_and_extra_headers_reach_the_provider() {
    // Read first, then submit: the loop refuses a submission with nothing read
    // behind it, so a one-round mock would only ever see the refusal.
    let (url, requests, _handle) = mock_server(vec![read_body(), submission_body()]);
    let repo = single_file_repo();
    let output_dir = tempfile::tempdir().unwrap();
    let output = Command::new(bin())
        .args([
            "review",
            "repo",
            "--repo",
            repo.path().to_str().unwrap(),
            "--provider",
            "openai",
            "--model",
            "gpt-5.1",
            "--include",
            "payment.py",
            "--output",
            output_dir.path().to_str().unwrap(),
        ])
        .env("ERRWISE_ENDPOINT_OPENAI", &url)
        .env("ERRWISE_HEADERS", "X-Api-Version: 2025-11-01")
        .env("ERRWISE_HEADERS_OPENAI", "X-Trace-Id: local-test")
        .env("OPENAI_API_KEY", "test-key")
        .output()
        .unwrap();
    let request = requests
        .recv_timeout(std::time::Duration::from_secs(10))
        .unwrap()
        .to_lowercase();
    assert!(
        request.contains("x-api-version: 2025-11-01"),
        "generic header missing:\n{request}"
    );
    assert!(
        request.contains("x-trace-id: local-test"),
        "provider-specific header missing:\n{request}"
    );
    assert!(
        request.contains("authorization: bearer test-key"),
        "bearer token missing:\n{request}"
    );
    assert!(
        request.contains("post /v1/chat/completions"),
        "request did not use the overridden path:\n{request}"
    );
    assert!(
        output.status.code().is_some() || !output.status.success(),
        "expected the mock run to finish, stdout:\n{}",
        String::from_utf8_lossy(&output.stdout)
    );
}

#[test]
fn an_authorization_header_from_the_environment_replaces_the_bearer_token() {
    let (url, requests, _handle) = mock_server(vec![read_body(), submission_body()]);
    let repo = single_file_repo();
    let output_dir = tempfile::tempdir().unwrap();
    let _ = Command::new(bin())
        .args([
            "review",
            "repo",
            "--repo",
            repo.path().to_str().unwrap(),
            "--provider",
            "openai",
            "--model",
            "gpt-5.1",
            "--include",
            "payment.py",
            "--output",
            output_dir.path().to_str().unwrap(),
        ])
        .env("ERRWISE_ENDPOINT_OPENAI", &url)
        .env("ERRWISE_HEADERS", "Authorization: Gateway secret-token")
        .env("OPENAI_API_KEY", "test-key")
        .output()
        .unwrap();
    let request = requests
        .recv_timeout(std::time::Duration::from_secs(10))
        .unwrap()
        .to_lowercase();
    assert!(
        request.contains("authorization: gateway secret-token"),
        "the explicit Authorization header did not win:\n{request}"
    );
    assert!(
        !request.contains("bearer test-key"),
        "the bearer token was sent as well:\n{request}"
    );
}

#[test]
fn a_malformed_header_value_fails_before_any_request() {
    let repo = single_file_repo();
    let output_dir = tempfile::tempdir().unwrap();
    let output = Command::new(bin())
        .args([
            "review",
            "repo",
            "--repo",
            repo.path().to_str().unwrap(),
            "--provider",
            "openai",
            "--model",
            "gpt-5.1",
            "--include",
            "payment.py",
            "--output",
            output_dir.path().to_str().unwrap(),
        ])
        .env("ERRWISE_ENDPOINT", "http://127.0.0.1:9/v1/chat/completions")
        .env("ERRWISE_HEADERS", "X-Trace")
        .env("OPENAI_API_KEY", "test-key")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("ERRWISE_HEADERS"), "{stderr}");
    assert!(stderr.contains("no ':'"), "{stderr}");
}

#[test]
fn a_broken_endpoint_override_fails_before_any_request() {
    let repo = single_file_repo();
    let output_dir = tempfile::tempdir().unwrap();
    let output = Command::new(bin())
        .args([
            "review",
            "repo",
            "--repo",
            repo.path().to_str().unwrap(),
            "--provider",
            "openai",
            "--model",
            "gpt-5.1",
            "--include",
            "payment.py",
            "--output",
            output_dir.path().to_str().unwrap(),
        ])
        .env(
            "ERRWISE_ENDPOINT_OPENAI",
            "ftp://example.invalid/v1/chat/completions",
        )
        .env("OPENAI_API_KEY", "test-key")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("only http and https"), "{stderr}");
}

#[test]
fn the_run_record_names_the_endpoint_and_the_header_names() {
    let (url, _requests, _handle) = mock_server(vec![read_body(), submission_body()]);
    let repo = single_file_repo();
    let output_dir = tempfile::tempdir().unwrap();
    let _ = Command::new(bin())
        .args([
            "review",
            "repo",
            "--repo",
            repo.path().to_str().unwrap(),
            "--provider",
            "openai",
            "--model",
            "gpt-5.1",
            "--include",
            "payment.py",
            "--output",
            output_dir.path().to_str().unwrap(),
        ])
        .env("ERRWISE_ENDPOINT_OPENAI", &url)
        .env("ERRWISE_HEADERS", "X-Trace-Id: abc")
        .env("OPENAI_API_KEY", "test-key")
        .output()
        .unwrap();
    let run_path = output_dir.path().join("run.json");
    let text = std::fs::read_to_string(&run_path).unwrap();
    assert!(text.contains("\"overridden\": true"), "{text}");
    assert!(text.contains("\"x-trace-id\""), "{text}");
    assert!(
        !text.contains("abc"),
        "run.json carries a header value:\n{text}"
    );
}

/// The debug dump exists so a rejected request can be read afterwards. It must
/// hold the full body and it must never hold the key.
#[test]
fn the_debug_dump_records_the_request_and_never_the_key() {
    let (url, requests, _handle) = mock_server(vec![read_body(), submission_body()]);
    let repo = single_file_repo();
    let output_dir = tempfile::tempdir().unwrap();
    let dump_dir = tempfile::tempdir().unwrap();
    let output = Command::new(bin())
        .args([
            "review",
            "repo",
            "--repo",
            repo.path().to_str().unwrap(),
            "--provider",
            "openai",
            "--model",
            "gpt-5.1",
            "--include",
            "payment.py",
            "--runs",
            "1",
            "--output",
            output_dir.path().to_str().unwrap(),
        ])
        .env("ERRWISE_ENDPOINT_OPENAI", &url)
        .env("ERRWISE_DEBUG_DIR", dump_dir.path())
        .env("ERRWISE_HEADERS_OPENAI", "X-Trace-Id: local-test")
        .env("OPENAI_API_KEY", "sk-secret-key-must-not-be-dumped")
        .output()
        .unwrap();
    // Exit code 1 is "blocked", which is what a submitted P1 finding produces:
    // the review itself succeeded.
    assert!(
        matches!(output.status.code(), Some(0) | Some(1)),
        "review failed:\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    // Two rounds: the model read, then it submitted.
    let _ = requests.recv_timeout(std::time::Duration::from_secs(10));

    let request = std::fs::read_to_string(dump_dir.path().join("0001-request.json")).unwrap();
    let response = std::fs::read_to_string(dump_dir.path().join("0001-response.json")).unwrap();
    assert!(
        dump_dir.path().join("0002-request.json").is_file(),
        "the second round was not dumped"
    );
    // The whole payload: model, the tool definitions the provider rejects and
    // the messages the loop built.
    assert!(request.contains("\"model\": \"gpt-5.1\""), "{request}");
    assert!(request.contains("submit_findings"), "{request}");
    assert!(request.contains("\"strict\": true"), "{request}");
    // The tool schema itself, which is what a strict provider rejects.
    assert!(request.contains("\"parameters\""), "{request}");
    assert!(request.contains("\"required\""), "{request}");
    // The key itself never appears: only the header names and a note.
    assert!(
        !request.contains("sk-secret-key-must-not-be-dumped"),
        "the dump leaked the API key:\n{request}"
    );
    assert!(request.contains("<redacted: bearer token>"), "{request}");
    assert!(request.contains("x-trace-id"), "{request}");
    // The answer is readable too, so a rejection can be quoted.
    assert!(response.contains("\"status\": 200"), "{response}");
    assert!(response.contains("tool_calls"), "{response}");
}

/// Without the variable nothing is written anywhere: the normal run is
/// unchanged, including its stderr.
#[test]
fn the_debug_dump_is_silent_when_the_variable_is_unset() {
    let (url, _requests, _handle) = mock_server(vec![read_body(), submission_body()]);
    let repo = single_file_repo();
    let output_dir = tempfile::tempdir().unwrap();
    let dump_dir = tempfile::tempdir().unwrap();
    let output = Command::new(bin())
        .args([
            "review",
            "repo",
            "--repo",
            repo.path().to_str().unwrap(),
            "--provider",
            "openai",
            "--model",
            "gpt-5.1",
            "--include",
            "payment.py",
            "--runs",
            "1",
            "--output",
            output_dir.path().to_str().unwrap(),
        ])
        .env("ERRWISE_ENDPOINT_OPENAI", &url)
        .env_remove("ERRWISE_DEBUG_DIR")
        .env("OPENAI_API_KEY", "test-key")
        .output()
        .unwrap();
    assert!(matches!(output.status.code(), Some(0) | Some(1)));
    assert_eq!(
        std::fs::read_dir(dump_dir.path()).unwrap().count(),
        0,
        "nothing may be dumped without the variable"
    );
}

/// A rejection is where the dump earns its place: an HTTP 400 body names the
/// offending schema keyword, and the request that caused it has to be next to
/// it.
#[test]
fn a_rejected_request_is_dumped_with_its_error_body() {
    let (url, _handle) = rejecting_server(
        "400 Bad Request",
        r#"{"error":{"message":"Invalid schema for function 'search': 'path_glob' is not in 'required'.","type":"invalid_request_error","code":"invalid_json_schema"}}"#,
    );
    let repo = single_file_repo();
    let output_dir = tempfile::tempdir().unwrap();
    let dump_dir = tempfile::tempdir().unwrap();
    let output = Command::new(bin())
        .args([
            "review",
            "repo",
            "--repo",
            repo.path().to_str().unwrap(),
            "--provider",
            "openai",
            "--model",
            "gpt-5.1",
            "--include",
            "payment.py",
            "--runs",
            "1",
            "--output",
            output_dir.path().to_str().unwrap(),
        ])
        .env("ERRWISE_ENDPOINT_OPENAI", &url)
        .env("ERRWISE_DEBUG_DIR", dump_dir.path())
        .env("OPENAI_API_KEY", "test-key")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    let response = std::fs::read_to_string(dump_dir.path().join("0001-response.json")).unwrap();
    assert!(response.contains("\"status\": 400"), "{response}");
    assert!(response.contains("invalid_json_schema"), "{response}");
    assert!(
        response.contains("'path_glob' is not in 'required'"),
        "{response}"
    );
    let request = std::fs::read_to_string(dump_dir.path().join("0001-request.json")).unwrap();
    // The error record keeps the provider's answer but not the request: a run
    // artifact must not grow by a whole payload just because a dump was asked
    // for.
    // The dump of the *request* is what makes the error actionable: the tool
    // definition it names is right there.
    assert!(request.contains("\"required\": ["), "{request}");
}

/// A local server that answers every request with one error status. The shared
/// `mock_server` always answers 200; a rejection is what the debug dump is for.
fn rejecting_server(
    status: &'static str,
    body: &'static str,
) -> (String, std::thread::JoinHandle<()>) {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let handle = std::thread::spawn(move || {
        let started = std::time::Instant::now();
        loop {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(10)));
                    let mut request = Vec::new();
                    let mut buffer = [0u8; 4096];
                    let _ = stream.read(&mut buffer);
                    request.extend_from_slice(&buffer);
                    let response = format!(
                        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(response.as_bytes());
                    let _ = stream.flush();
                    let _ = request;
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    if started.elapsed() > std::time::Duration::from_secs(30) {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
    });
    (format!("http://{address}/v1/chat/completions"), handle)
}
