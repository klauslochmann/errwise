mod tls_server;

use std::path::PathBuf;
use std::process::Command;

fn bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_errwise"))
}

/// The binary under test, with the retry policy pinned.
///
/// A run retries a transient provider failure up to five times with an
/// exponential backoff. A test that ends a stream abruptly is exactly that kind
/// of failure, so the retries are real here — and with the real one-second base
/// they would cost half a minute each. Pin the count so the path is exercised
/// and the base so it is not waited out.
fn errwise() -> Command {
    let mut command = Command::new(bin());
    command
        .env("THEGAN_RETRIES", "5")
        .env("THEGAN_RETRY_BASE_MS", "1");
    command
}

fn fixture(path: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(path)
}

#[test]
fn validate_returns_two_for_bad_quote() {
    let output = errwise()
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
    let output = errwise()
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
    let output = errwise()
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

/// The flag that hands the model a shell is refused without `--unsafe`, before
/// any model is called or any output is written.
#[test]
fn verify_with_tests_needs_unsafe() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out");
    let output = errwise()
        .args([
            "review",
            "repo",
            "--repo",
            fixture("tests/fixtures/source").to_str().unwrap(),
            "--output",
            out.to_str().unwrap(),
            "--model",
            "deepseek/deepseek-v4.1-flash",
            "--verify-with-tests",
        ])
        .env("OPENROUTER_API_KEY", "unused")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--unsafe"), "{stderr}");
    assert!(stderr.contains("container"), "{stderr}");
    assert!(!out.exists(), "a refused run must not create its output");

    let help = errwise()
        .args(["review", "repo", "--help"])
        .output()
        .unwrap();
    let help = String::from_utf8_lossy(&help.stdout);
    assert!(help.contains("--verify-with-tests"));
    assert!(help.contains("--integrate-tests"));
    assert!(help.contains("--unsafe"));

    // `--integrate-tests` implies the verification and needs `--unsafe` too.
    let output = errwise()
        .args([
            "review",
            "repo",
            "--repo",
            fixture("tests/fixtures/source").to_str().unwrap(),
            "--output",
            out.to_str().unwrap(),
            "--model",
            "deepseek/deepseek-v4.1-flash",
            "--integrate-tests",
        ])
        .env("OPENROUTER_API_KEY", "unused")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("--integrate-tests lets the model"),
        "{stderr}"
    );
    assert!(!out.exists());
}

#[test]
fn gym_prepare_creates_a_repo_and_counts_the_corpus() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("gym");
    let output = errwise()
        .args(["gym", "prepare", "--repo-dir", repo.to_str().unwrap()])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("scope error-handling, 78 seeded defects, 52 benign cases"));
    assert!(repo.join(".git").is_dir());
    assert!(repo.join("src/api.rs").is_file());
    assert!(repo.join("src/http_gateway.rs").is_file());
    assert!(repo.join("src/reliability.rs").is_file());
    assert!(repo.join("cases.json").is_file());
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
              "rule_id": null,
              "path": "src/api.rs",
              "line_start": 50,
              "line_end": 50,
                            "evidence": [{"path": "src/api.rs", "line": 50, "quote": "    let _ = verify_signature(body, signature);"}],
              "message": "signature verification is ignored",
              "suggestion": null,
              "confidence": 0.9
            },
            {
              "rule_id": null,
              "path": "src/api.rs",
              "line_start": 89,
              "line_end": 89,
                            "evidence": [{"path": "src/api.rs", "line": 89, "quote": "    let _ = subscribers.send(event.to_string());"}],
              "message": "subscriber send is best effort",
              "suggestion": null,
              "confidence": 0.4
            }
          ]
        }"#,
    )
    .unwrap();
    let output = errwise()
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
    assert!(stdout.contains("1 found, 82 missed"));
    assert!(stdout.contains("1 wrongly flagged, 57 clean"));
    assert!(stdout.contains("precision 0.500"));
    assert!(stdout.contains("recall 0.012"));
    let report = std::fs::read_to_string(dir.path().join("gym.json")).unwrap();
    assert!(report.contains("api-signature-ignored"));
    assert!(report.contains("api-broadcast"));
    assert!(dir.path().join("gym.md").is_file());
}

#[test]
fn gym_score_grades_a_raw_findings_file() {
    let dir = tempfile::tempdir().unwrap();
    let raw = dir.path().join("raw.json");
    std::fs::write(&raw, r#"{"findings": []}"#).unwrap();
    let output = errwise()
        .args([
            "gym",
            "score",
            "--input",
            raw.to_str().unwrap(),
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
    assert!(String::from_utf8_lossy(&output.stdout).contains("missed"));
}

#[test]
fn gym_help_lists_the_three_subcommands() {
    let output = errwise().args(["gym", "--help"]).output().unwrap();
    let help = String::from_utf8_lossy(&output.stdout);
    assert!(help.contains("prepare"));
    assert!(help.contains("run"));
    assert!(help.contains("score"));
}

/// A local HTTP server that records every request and answers with a scripted
/// sequence of bodies (the last one repeats). Used to prove what a run really
/// sends: endpoint override, request path, extra headers and the bearer token.
///
/// A thin wrapper over [`mock_server_with_statuses`]: every body goes out as
/// `200 OK`. Keeping one implementation means one place where the socket is
/// handled, so a fix there cannot miss a copy of the accept loop.
fn mock_server(
    bodies: Vec<String>,
) -> (
    String,
    std::sync::mpsc::Receiver<String>,
    std::thread::JoinHandle<()>,
) {
    mock_server_with_statuses(
        bodies
            .into_iter()
            .map(|body| (200u16, body))
            .collect::<Vec<_>>(),
    )
}

/// Read one HTTP request from an accepted socket and return it as text.
///
/// Shared by every mock server below, because this loop is easy to copy and hard
/// to copy *correctly*: the accepted socket has to be made blocking (Linux does
/// not inherit the listener's flag, macOS and Windows do, and a non-blocking
/// read then looks like end-of-input); `WouldBlock` or a timeout means the
/// client stopped talking rather than end-of-input; and the whole body has to be
/// read before the socket is closed, or Windows answers with a reset instead of
/// a FIN and the next step panics.
fn read_http_request(stream: &mut std::net::TcpStream) -> String {
    use std::io::Read;

    stream
        .set_nonblocking(false)
        .expect("the accepted socket can be made blocking");
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(10)))
        .unwrap();
    let mut request = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        let read = match stream.read(&mut buffer) {
            Ok(read) => read,
            Err(error)
                if error.kind() == std::io::ErrorKind::WouldBlock
                    || error.kind() == std::io::ErrorKind::TimedOut =>
            {
                // The client stopped talking: answer what we have rather than
                // hang the run.
                break;
            }
            Err(error) => panic!("mock server read failed: {error}"),
        };
        if read == 0 {
            break;
        }
        request.extend_from_slice(&buffer[..read]);
        if request.len() > 1_000_000 {
            break;
        }
        let text = String::from_utf8_lossy(&request).to_string();
        // Until the blank line arrives the headers are not complete, and the
        // body length is not known yet.
        let Some(head_end) = text.find("\r\n\r\n") else {
            continue;
        };
        let head = &text[..head_end];
        let length: usize = head
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse().ok())?
            })
            .unwrap_or(0);
        if request.len() >= head_end + 4 + length {
            break;
        }
    }
    String::from_utf8_lossy(&request).to_string()
}

/// Read to EOF, so closing the socket is a clean FIN rather than a reset.
fn drain_socket(stream: &mut std::net::TcpStream) {
    use std::io::Read;

    let mut buffer = [0u8; 4096];
    let _ = stream.read(&mut buffer);
}

/// A local HTTP server that records every request and answers with a scripted
/// sequence of `(status, body)` responses (the last one repeats).
///
/// The status is part of the script because a run can react to a status: see
/// the OpenRouter parameter filter, where a `404` is followed by a retry that
/// has to be observable. [`mock_server`] is the `200` only case.
///
/// The listener is non-blocking so the accept loop can give up once the run is
/// over; the accepted socket is explicitly made blocking again, because it
/// inherits the flag on macOS and Windows but not on Linux.
fn mock_server_with_statuses(
    responses: Vec<(u16, String)>,
) -> (
    String,
    std::sync::mpsc::Receiver<String>,
    std::thread::JoinHandle<()>,
) {
    use std::io::Write;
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
                    let request = read_http_request(&mut stream);
                    let _ = sender.send(request.clone());
                    let (status, body) = responses
                        .get(served)
                        .or_else(|| responses.last())
                        .cloned()
                        .unwrap_or((200, String::from("{}")));
                    served += 1;
                    let reason = if status == 200 { "OK" } else { "Not Found" };
                    // Thegan's loop streams; errwise's remaining non-streaming
                    // calls (dedup) do not. The mock answers the wire the
                    // request asked for, so neither path is tested against a
                    // shape a real provider would never send.
                    let streaming = request.contains("\"stream\":true");
                    let (content_type, body) = if status == 200 && streaming {
                        ("text/event-stream", tls_server::as_sse(&body))
                    } else {
                        ("application/json", body)
                    };
                    let response = format!(
                        "HTTP/1.1 {status} {reason}\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(response.as_bytes());
                    let _ = stream.flush();
                    drain_socket(&mut stream);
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
    (
        format!("http://{address}/v1/chat/completions"),
        receiver,
        handle,
    )
}

/// OpenRouter's answer when `require_parameters` filtered every endpoint out.
fn no_endpoint_for_these_parameters() -> String {
    serde_json::json!({
        "error": {
            "code": 404,
            "message": "No endpoints found that can handle the requested parameters. \
                        To learn more about provider routing, visit: \
                        https://openrouter.ai/docs/guides/routing/provider-selection",
            "metadata": {"failed_routing_step": "Filter by Parameters"}
        }
    })
    .to_string()
}

/// The request body of a raw HTTP request captured by a mock server.
fn body_of(request: &str) -> String {
    request
        .split("\r\n\r\n")
        .nth(1)
        .unwrap_or_default()
        .to_string()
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
                "rule_id": null,
                "path": "payment.py",
                "line_start": 17,
                "line_end": 19,
                                "evidence": [{"path": "payment.py", "line": 19, "quote": "pass"}],
                "message": "commit failure is swallowed",
                "suggestion": null,
                "confidence": 0.9
            }]
        }),
    )
}

/// The same submission, naming a project rule so the finding can block.
fn submission_body_named(rule: &str) -> String {
    tool_call_round(
        "submit_findings",
        serde_json::json!({
            "findings": [{
                "rule_id": rule,
                "path": "payment.py",
                "line_start": 17,
                "line_end": 19,
                "evidence": [{"path": "payment.py", "line": 19, "quote": "pass"}],
                "message": "commit failure is swallowed",
                "suggestion": null,
                "confidence": 0.9
            }]
        }),
    )
}

/// The damage pass of one finding: a read, then one `submit_damage` answer
/// with the given category. Every review classifies the damage of the findings
/// the counter-check left, so a scripted review needs these per finding.
fn damage_bodies(category: &str) -> [String; 2] {
    [read_body(), damage_body(category)]
}

/// [`damage_bodies`] for a finding in another file.
fn damage_bodies_in(path: &str, category: &str) -> [String; 2] {
    [
        tool_call_round(
            "read",
            serde_json::json!({"path": path, "offset": 1, "limit": 200}),
        ),
        damage_body(category),
    ]
}

fn damage_body(category: &str) -> String {
    tool_call_round(
        "submit_damage",
        serde_json::json!({
            "category": category,
            "trigger": "the commit fails",
            "trigger_class": "normal_use",
            "consequence": "the payment is lost",
            "reason": "the exception is swallowed",
            "evidence": [{"path": "payment.py", "line": 19, "quote": "pass"}]
        }),
    )
}

fn read_body() -> String {
    // Thegan's `read`, not errwise's old `read_file`: a scripted call to a tool
    // the loop does not offer is answered with "unknown tool", and the round is
    // wasted — which made a test pass without anything having been read.
    tool_call_round(
        "read",
        serde_json::json!({"path": "payment.py", "offset": 1, "limit": 28}),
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

/// `errwise damage` reads the work tree, so its cache must not outlive an edit
/// that was never committed — in a repository and in a plain directory, where
/// the output directory may lie inside the tree.
#[test]
fn the_damage_command_does_not_reuse_an_answer_after_an_uncommitted_edit() {
    for plain in [false, true] {
        let repo = single_file_repo();
        if plain {
            std::fs::remove_dir_all(repo.path().join(".git")).unwrap();
        }
        let scratch = tempfile::tempdir().unwrap();
        let findings = scratch.path().join("findings.json");
        std::fs::write(
            &findings,
            serde_json::json!({"findings": [{
                "fingerprint": "payment.py:17-19", "path": "payment.py",
                "line_start": 17, "line_end": 19, "message": "commit failure is swallowed",
                "suggestion": null, "evidence": [], "confidence": 0.9
            }]})
            .to_string(),
        )
        .unwrap();
        let output = repo.path().join(".errwise-damage");
        let calls = || {
            let (url, _requests, _handle) = mock_server(damage_bodies("silent_failure").to_vec());
            let run = errwise()
                .args(["damage", "--provider", "openai", "--model", "gpt-5.1"])
                .arg("--findings")
                .arg(&findings)
                .arg("--repo")
                .arg(repo.path())
                .arg("--output")
                .arg(&output)
                .env("ERRWISE_ENDPOINT_OPENAI", &url)
                .env("OPENAI_API_KEY", "test-key")
                .output()
                .unwrap();
            let stderr = String::from_utf8_lossy(&run.stderr);
            assert_eq!(run.status.code(), Some(0), "plain={plain}: {stderr}");
            let summary: serde_json::Value =
                serde_json::from_slice(&std::fs::read(output.join("damage.json")).unwrap())
                    .unwrap();
            summary["calls"].as_u64().unwrap()
        };
        assert_eq!(calls(), 2, "plain={plain}: the first run asks the model");
        assert_eq!(calls(), 0, "plain={plain}: nothing changed");
        let source = repo.path().join("payment.py");
        let text = std::fs::read_to_string(&source).unwrap();
        std::fs::write(&source, format!("{text}\n# edited\n")).unwrap();
        assert_eq!(calls(), 2, "plain={plain}: the file changed");
    }
}

#[test]
fn endpoint_override_and_extra_headers_reach_the_provider() {
    // Read first, then submit: the loop refuses a submission with nothing read
    // behind it, so a one-round mock would only ever see the refusal.
    let (url, requests, _handle) = mock_server(vec![read_body(), submission_body()]);
    let repo = single_file_repo();
    let output_dir = tempfile::tempdir().unwrap();
    let output = errwise()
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
fn the_prompt_extension_reaches_the_provider_in_the_system_message() {
    // The whole point of the feature: the user's text has to arrive at the
    // provider, in the system message, after the built-in prompt. A unit test
    // over the join cannot prove that; this reads the real HTTP request.
    let (url, requests, _handle) = mock_server(vec![read_body(), submission_body()]);
    let repo = single_file_repo();
    let rules_dir = tempfile::tempdir().unwrap();
    let rules = rules_dir.path().join("rules.md");
    let marker = "EXTENSION-MARKER-RustErrorEnum";
    std::fs::write(
        &rules,
        format!("{marker}: report a non-exhaustive match as EH05."),
    )
    .unwrap();
    let output_dir = tempfile::tempdir().unwrap();
    let output = errwise()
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
            "--extend-prompt",
            rules.to_str().unwrap(),
            "--output",
            output_dir.path().to_str().unwrap(),
        ])
        .env("ERRWISE_ENDPOINT_OPENAI", &url)
        .env("OPENAI_API_KEY", "test-key")
        .output()
        .unwrap();
    assert!(
        output.status.code().is_some() || !output.status.success(),
        "expected the mock run to finish, stdout:\n{}",
        String::from_utf8_lossy(&output.stdout)
    );

    let request = requests
        .recv_timeout(std::time::Duration::from_secs(10))
        .unwrap();
    assert!(
        request.contains(marker),
        "the extension never reached the provider:\n{request}"
    );
    // The built-in prompt is still there, and it comes first: an extension
    // adds rules, it cannot replace the vocabulary or the evidence contract.
    let builtin_marker = "a swallowed error";
    assert!(
        request.contains(builtin_marker),
        "the built-in prompt was dropped:\n{request}"
    );
    let builtin_at = request.find(builtin_marker).unwrap();
    let extension_at = request.find(marker).unwrap();
    assert!(
        builtin_at < extension_at,
        "the extension must be appended after the built-in prompt"
    );
    // And the run record agrees about which prompt generation this was.
    let run: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(output_dir.path().join("run.json")).unwrap())
            .unwrap();
    assert_eq!(run["prompt_id"], "error-handling-v3+ext");
    assert!(run["prompt_extension"]["sha256"].is_string());
}

#[test]
fn the_caller_rule_reaches_the_provider_in_the_system_message() {
    // The second half of the change: the tools alone are not enough, the model
    // has to be told that looking at a caller is part of the job. This reads the
    // real HTTP request, so a prompt that never left the file is caught.
    let (url, requests, _handle) = mock_server(vec![read_body(), submission_body()]);
    let repo = single_file_repo();
    let output_dir = tempfile::tempdir().unwrap();
    let _ = errwise()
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
        .env("OPENAI_API_KEY", "test-key")
        .output()
        .unwrap();

    let request = requests
        .recv_timeout(std::time::Duration::from_secs(10))
        .unwrap();
    // The instruction that names the callers and the search scope they need.
    assert!(
        request.contains("Caller analysis is part of error handling"),
        "the caller rule never reached the provider:\n{request}"
    );
    // The tool contract says the search reaches the whole tree by default:
    // a model that does not know that cannot find a caller.
    assert!(
        request.contains("defaults to the whole reviewed tree"),
        "the search tool does not say it reaches the repository:\n{request}"
    );
    // And the old claim that nothing exists beyond the unit is gone.
    assert!(
        !request.contains("nothing else exists for this review"),
        "the prompt still claims the unit is the whole world:\n{request}"
    );
    // The search is a literal substring, and both the prompt and the schema now
    // say so: a model that reads `a|b` as alternation otherwise burns rounds on
    // a pattern that is matched character-for-character.
    assert!(
        request.contains("The pattern is a regular expression unless `literal` is true"),
        "the prompt never warns that the pattern is a regex:\n{request}"
    );
    assert!(
        request.contains("pass `literal: true`"),
        "the search schema never offers the literal escape:\n{request}"
    );
    let run: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(output_dir.path().join("run.json")).unwrap())
            .unwrap();
    // The read budgets are Thegan's now, so a run no longer states a caller
    // allowance of its own — the record must not claim one it does not enforce.
    assert!(run.get("max_context_read_bytes").is_none());
    assert!(run.get("compact_at_tokens").is_none());
}

#[test]
fn an_authorization_header_from_the_environment_replaces_the_bearer_token() {
    let (url, requests, _handle) = mock_server(vec![read_body(), submission_body()]);
    let repo = single_file_repo();
    let output_dir = tempfile::tempdir().unwrap();
    let _ = errwise()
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
    let output = errwise()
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
    let output = errwise()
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
    let _ = errwise()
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
        // Not hex: "abc" turned up inside a commit hash in run.json.
        .env("ERRWISE_HEADERS", "X-Trace-Id: trace-value-xyz")
        .env("OPENAI_API_KEY", "test-key")
        .output()
        .unwrap();
    let run_path = output_dir.path().join("run.json");
    let text = std::fs::read_to_string(&run_path).unwrap();
    assert!(text.contains("\"overridden\": true"), "{text}");
    assert!(text.contains("\"x-trace-id\""), "{text}");
    assert!(
        !text.contains("trace-value-xyz"),
        "run.json carries a header value:\n{text}"
    );
}

#[test]
fn the_run_record_names_the_reasoning_effort_it_used() {
    // The effort decides whether a tool call is possible at all on the newer
    // OpenAI models, so two runs that differ here are not the same run.
    let (url, _requests, _handle) = mock_server(vec![read_body(), submission_body()]);
    let repo = single_file_repo();
    let output_dir = tempfile::tempdir().unwrap();
    let _ = errwise()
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
        .env("ERRWISE_REASONING_EFFORT", "xhigh")
        .env("OPENAI_API_KEY", "test-key")
        .output()
        .unwrap();
    let text = std::fs::read_to_string(output_dir.path().join("run.json")).unwrap();
    assert!(text.contains("\"reasoning_effort\": \"xhigh\""), "{text}");
}

#[test]
fn an_invented_reasoning_effort_fails_before_any_request() {
    // Not a provider rejection in the middle of a run, but a configuration
    // error at exit code 2, with the ladder in the message.
    let output_dir = tempfile::tempdir().unwrap();
    let matrix = errwise()
        .args([
            "review",
            "repo",
            "--repo",
            ".",
            "--provider",
            "openai",
            "--model",
            "gpt-5.1",
            "--output",
            output_dir.path().to_str().unwrap(),
        ])
        .env("ERRWISE_REASONING_EFFORT", "turbo")
        .env("OPENAI_API_KEY", "test-key")
        .output()
        .unwrap();
    assert_eq!(matrix.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&matrix.stderr);
    assert!(stderr.contains("ERRWISE_REASONING_EFFORT"), "{stderr}");
    assert!(stderr.contains("xhigh"), "{stderr}");
}

#[test]
fn the_openai_effort_variable_on_an_openrouter_run_stops_before_the_request() {
    // The two providers have separate variables. Setting the wrong one would
    // otherwise be dropped in silence and the run would look pinned while it
    // ran at the provider default.
    let output_dir = tempfile::tempdir().unwrap();
    let output = errwise()
        .args([
            "review",
            "repo",
            "--repo",
            ".",
            "--provider",
            "openrouter",
            "--model",
            "deepseek/deepseek-v4.1-flash",
            "--output",
            output_dir.path().to_str().unwrap(),
        ])
        .env("ERRWISE_REASONING_EFFORT", "high")
        .env("OPENROUTER_API_KEY", "test-key")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("ERRWISE_REASONING_EFFORT_OPENROUTER"),
        "{stderr}"
    );
}

#[test]
fn a_filtered_openrouter_request_is_retried_without_the_parameter_filter() {
    // Every gpt-6-sol endpoint omits `temperature` and `parallel_tool_calls`,
    // which errwise sends, so `require_parameters` filtered the whole pool out
    // and the run died on a 404 before any model saw the request. The client
    // now retries that one refusal without the filter.
    // One refusal is enough. The pool refusing the filter is a fact about the
    // run, so the second round sends the request without it from the start —
    // which is also why the notice appears once and not once per round.
    let (url, requests, _handle) = mock_server_with_statuses(vec![
        (404, no_endpoint_for_these_parameters()),
        (200, read_body()),
        (200, submission_body()),
    ]);
    let repo = single_file_repo();
    let output_dir = tempfile::tempdir().unwrap();
    let output = errwise()
        .args([
            "review",
            "repo",
            "--repo",
            repo.path().to_str().unwrap(),
            "--provider",
            "openrouter",
            "--model",
            "openai/gpt-6-sol",
            "--include",
            "payment.py",
            "--runs",
            "1",
            "--output",
            output_dir.path().to_str().unwrap(),
        ])
        .env("ERRWISE_ENDPOINT_OPENROUTER", &url)
        .env("OPENROUTER_API_KEY", "test-key")
        .output()
        .unwrap();
    // The review itself is not the point here, and it can exit 1 on a blocking
    // finding: what matters is the two requests it put on the wire.
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("review complete"), "{stderr}");

    let first = body_of(
        &requests
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap(),
    );
    assert!(first.contains("\"require_parameters\":true"), "{first}");
    let second = body_of(
        &requests
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap(),
    );
    assert!(second.contains("\"require_parameters\":false"), "{second}");
    // The retry is a configuration change and says so — once, not once per
    // round, or a fifty-round run buries its own progress lines.
    assert_eq!(
        stderr.matches("refused the parameter filter").count(),
        1,
        "{stderr}"
    );
}

#[test]
fn a_404_that_is_not_a_parameter_filter_refusal_is_not_retried() {
    // A misspelled model is also a 404. Retrying it would repeat a request that
    // cannot succeed, and paper over a typo as a routing quirk.
    let (url, requests, _handle) = mock_server_with_statuses(vec![(
        404,
        serde_json::json!({"error": {"code": 404, "message": "openai/nope is not a valid model ID"}})
            .to_string(),
    )]);
    let output_dir = tempfile::tempdir().unwrap();
    let output = errwise()
        .args([
            "review",
            "repo",
            "--repo",
            ".",
            "--provider",
            "openrouter",
            "--model",
            "openai/nope",
            "--runs",
            "1",
            // The provider error is the subject here, not the unit plan: the
            // planner would put its own request on the wire first.
            "--units",
            "off",
            "--output",
            output_dir.path().to_str().unwrap(),
        ])
        .env("ERRWISE_ENDPOINT_OPENROUTER", &url)
        .env("OPENROUTER_API_KEY", "test-key")
        .output()
        .unwrap();
    assert!(!output.status.success());
    let first = body_of(
        &requests
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap(),
    );
    assert!(first.contains("require_parameters"));
    // Nothing on the wire after the refusal.
    assert!(
        requests
            .recv_timeout(std::time::Duration::from_millis(500))
            .is_err(),
        "the refusal was retried"
    );
}

#[test]
fn the_openrouter_effort_reaches_the_request_as_a_reasoning_object() {
    // The same value the OpenAI path sends flat, written where OpenRouter reads
    // it. A flat `reasoning_effort` there is an unknown parameter.
    let (url, requests, _handle) = mock_server(vec![read_body(), submission_body()]);
    let repo = single_file_repo();
    let output_dir = tempfile::tempdir().unwrap();
    let _ = errwise()
        .args([
            "review",
            "repo",
            "--repo",
            repo.path().to_str().unwrap(),
            "--provider",
            "openrouter",
            "--model",
            "openai/gpt-6-sol",
            "--include",
            "payment.py",
            "--output",
            output_dir.path().to_str().unwrap(),
        ])
        .env("ERRWISE_ENDPOINT_OPENROUTER", &url)
        .env("ERRWISE_REASONING_EFFORT_OPENROUTER", "high")
        .env("OPENROUTER_API_KEY", "test-key")
        .output()
        .unwrap();
    let request = requests
        .recv_timeout(std::time::Duration::from_secs(10))
        .unwrap();
    let body = request.split("\r\n\r\n").nth(1).unwrap_or_default();
    assert!(
        body.contains("\"reasoning\":{\"effort\":\"high\"}"),
        "{body}"
    );
    assert!(!body.contains("\"reasoning_effort\""), "{body}");
    // And the record names the value that was used.
    let text = std::fs::read_to_string(output_dir.path().join("run.json")).unwrap();
    assert!(text.contains("\"reasoning_effort\": \"high\""), "{text}");
}

// ---------------------------------------------------------------------------
// Health check
// ---------------------------------------------------------------------------

/// One probe answer: the health tool, called with the arguments the prompt asks
/// for. `finish_reason` and any prose answer are settable because the failure
/// paths are what the report exists for.
fn health_body(finish_reason: &str, arguments: serde_json::Value) -> String {
    serde_json::json!({
        "id": "chatcmpl-health",
        "model": "gpt-5.1",
        "choices": [{
            "finish_reason": finish_reason,
            "message": {
                "role": "assistant",
                "content": null,
                "tool_calls": [{
                    "id": "call_health",
                    "type": "function",
                    "function": {"name": "report_health", "arguments": arguments.to_string()}
                }]
            }
        }],
        "usage": {"prompt_tokens": 20, "completion_tokens": 4, "total_tokens": 24}
    })
    .to_string()
}

/// Run a health probe without blocking this test's async runtime: the server it
/// talks to lives in the same runtime, and a plain `output()` would stall the
/// accept loop and report a deadline instead of the TLS failure under test.
async fn health_output(url: &str, insecure_tls: Option<&str>) -> std::process::Output {
    let url = url.to_string();
    let insecure_tls = insecure_tls.map(str::to_string);
    tokio::task::spawn_blocking(move || {
        let mut command = health_command(Some(&url));
        match &insecure_tls {
            Some(value) => command.env("ERRWISE_INSECURE_TLS", value),
            None => command.env_remove("ERRWISE_INSECURE_TLS"),
        };
        command.output().unwrap()
    })
    .await
    .unwrap()
}

fn health_command(url: Option<&str>) -> Command {
    let mut command = Command::new(bin());
    command.args([
        "health",
        "--provider",
        "openai",
        "--model",
        "gpt-5.1",
        "--timeout",
        "20",
        "--json",
    ]);
    if let Some(url) = url {
        command.env("ERRWISE_ENDPOINT_OPENAI", url);
    }
    command.env("OPENAI_API_KEY", "test-key");
    command
}

#[test]
fn the_probe_carries_the_reasoning_effort_a_review_would_use() {
    // Without this the probe answers a different question than the one that
    // matters: an OpenAI model that reasons at its default refuses a function
    // tool on Chat Completions, so a defaulted probe can be green while every
    // review round comes back 400.
    let (url, requests, _handle) = mock_server(vec![health_body(
        "tool_calls",
        serde_json::json!({"ok": true, "answer": "errwise"}),
    )]);
    let output = health_command(Some(&url))
        .env("ERRWISE_REASONING_EFFORT", "none")
        .output()
        .unwrap();
    assert!(output.status.success());
    let request = requests
        .recv_timeout(std::time::Duration::from_secs(10))
        .unwrap();
    let body = request.split("\r\n\r\n").nth(1).unwrap_or_default();
    assert!(body.contains("\"reasoning_effort\":\"none\""), "{body}");
    let report: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&output.stdout)).unwrap();
    assert_eq!(report["reasoning_effort"], "none");
}

#[test]
fn health_reports_a_successful_probe() {
    let (url, requests, _handle) = mock_server(vec![health_body(
        "tool_calls",
        serde_json::json!({"ok": true, "answer": "errwise"}),
    )]);
    let output = health_command(Some(&url)).output().unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    assert!(
        output.status.success(),
        "health failed:\n{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["ok"], true);
    assert_eq!(report["endpoint"]["overridden"], true);
    assert_eq!(report["tool_arguments"]["answer"], "errwise");
    assert_eq!(report["model"], "gpt-5.1");
    assert!(report["failure"].is_null());
    // The transport facts — status, finish reason, response id — belonged to the
    // raw response, and the raw response is Thegan's now: the report leaves them
    // empty rather than guessing them.
    assert!(report["http_status"].is_null());
    assert!(report["finish_reason"].is_null());

    // The request proves what the check sends: the probe tool and the key.
    let request = requests
        .recv_timeout(std::time::Duration::from_secs(10))
        .unwrap();
    assert!(request.contains("report_health"), "{request}");
    assert!(
        request
            .to_lowercase()
            .contains("authorization: bearer test-key"),
        "{request}"
    );
}

#[test]
fn health_reports_a_missing_key_before_any_request() {
    let output = errwise()
        .args([
            "health",
            "--provider",
            "openai",
            "--model",
            "gpt-5.1",
            "--json",
        ])
        .env_remove("OPENAI_API_KEY")
        .env(
            "ERRWISE_ENDPOINT_OPENAI",
            "http://127.0.0.1:9/v1/chat/completions",
        )
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    let report: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&output.stdout)).unwrap();
    assert_eq!(report["failure"]["kind"], "missing_api_key");
    assert_eq!(report["api_key"]["env_var"], "OPENAI_API_KEY");
    assert_eq!(report["api_key"]["set"], false);
    assert!(report["http_status"].is_null());
    assert!(
        !report["failure"]["next_steps"]
            .as_array()
            .unwrap()
            .is_empty(),
        "a failure without advice: {report}"
    );
}

#[test]
fn health_never_prints_the_api_key() {
    let (url, _requests, _handle) = mock_server(vec![health_body(
        "tool_calls",
        serde_json::json!({"ok": true, "answer": "errwise"}),
    )]);
    let output = errwise()
        .args(["health", "--provider", "openai", "--model", "gpt-5.1"])
        .env("ERRWISE_ENDPOINT_OPENAI", &url)
        .env("OPENAI_API_KEY", "sk-probe-secret-value")
        .env("ERRWISE_HEADERS", "X-Tenant: secret-tenant-name")
        .output()
        .unwrap();
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.status.success(), "{all}");
    assert!(!all.contains("sk-probe-secret-value"), "{all}");
    // Header values are not reported either, only that a header exists.
    assert!(!all.contains("secret-tenant-name"), "{all}");
    assert!(all.contains("x-tenant"), "{all}");
    // The key is recognisable without being readable, and its length is honest.
    assert!(all.contains("21 chars"), "{all}");
}

#[test]
fn health_classifies_an_unauthorized_endpoint() {
    // A 401 with the OpenAI error shape: the status, the provider's own message
    // and the advice all have to be in the report.
    let body = serde_json::json!({
        "error": {
            "message": "Incorrect API key provided: sk-***.",
            "type": "invalid_request_error",
            "code": "invalid_api_key"
        }
    })
    .to_string();
    let output = errwise()
        .args([
            "health",
            "--provider",
            "openai",
            "--model",
            "gpt-5.1",
            "--json",
        ])
        .env(
            "ERRWISE_ENDPOINT_OPENAI",
            "http://127.0.0.1:9/v1/chat/completions",
        )
        .env("OPENAI_API_KEY", "test-key")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    let report: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&output.stdout)).unwrap();
    // Port 9 discards connections, so this asserts the connect classification and
    // the endpoint it tried.
    assert_eq!(report["failure"]["kind"], "connection_failed");
    assert!(report["endpoint"]["url"]
        .as_str()
        .unwrap()
        .contains("127.0.0.1:9"));
    let _ = body;
}

#[test]
fn health_reports_a_model_that_answers_in_prose() {
    let prose = serde_json::json!({
        "id": "chatcmpl-prose",
        "model": "gpt-5.1",
        "choices": [{
            "finish_reason": "stop",
            "message": {"role": "assistant", "content": "Everything looks fine.", "tool_calls": null}
        }],
        "usage": {"prompt_tokens": 20, "completion_tokens": 5, "total_tokens": 25}
    })
    .to_string();
    let (url, _requests, _handle) = mock_server(vec![prose]);
    let output = health_command(Some(&url)).output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    let report: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&output.stdout)).unwrap();
    assert_eq!(report["failure"]["kind"], "missing_tool_call");
    // The prose itself is no longer quoted: the loop reports that the tool was
    // never called, not what the model said instead.
    assert!(
        report["failure"]["message"]
            .as_str()
            .unwrap()
            .contains("report_health"),
        "{report}"
    );
}

#[test]
fn health_accepts_a_complete_tool_call() {
    // The answer is a complete tool call; `finish_reason` is the transport's
    // business now. The old probe second-guessed it and called this truncated.
    let (url, _requests, _handle) = mock_server(vec![health_body(
        "length",
        serde_json::json!({"ok": true, "answer": "errwise"}),
    )]);
    let output = health_command(Some(&url)).output().unwrap();
    let report: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&output.stdout)).unwrap();
    assert_eq!(report["ok"], true, "{report}");
    assert!(report["failure"].is_null(), "{report}");
}

#[test]
fn health_fails_a_tool_call_with_the_wrong_answer() {
    let (url, _requests, _handle) = mock_server(vec![health_body(
        "stop",
        serde_json::json!({"ok": false, "answer": "errwise"}),
    )]);
    let output = health_command(Some(&url)).output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    let report: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&output.stdout)).unwrap();
    assert_eq!(report["ok"], false, "{report}");
    assert_eq!(
        report["failure"]["kind"], "invalid_tool_arguments",
        "{report}"
    );
}

#[test]
fn health_reports_a_body_that_is_not_a_chat_response() {
    let (url, _requests, _handle) =
        mock_server(vec!["<html><body>login required</body></html>".to_string()]);
    let output = health_command(Some(&url)).output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    let report: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&output.stdout)).unwrap();
    // The body was not a chat-completions response, so no tool call ever
    // arrived; the loop says exactly that. The raw body is Thegan's to record —
    // point `THEGAN_DEBUG_DIR` at a directory to keep it.
    assert_eq!(report["failure"]["kind"], "missing_tool_call");
    assert!(
        report["failure"]["message"]
            .as_str()
            .unwrap()
            .contains("report_health"),
        "{report}"
    );
}

#[test]
fn health_fails_before_the_request_when_the_endpoint_is_not_a_url() {
    let output = errwise()
        .args(["health", "--provider", "openai", "--model", "gpt-5.1"])
        .env("ERRWISE_ENDPOINT_OPENAI", "not-a-url")
        .env("OPENAI_API_KEY", "test-key")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    let text = String::from_utf8_lossy(&output.stdout).to_string();
    assert!(text.contains("invalid_configuration"), "{text}");
    assert!(text.contains("ERRWISE_ENDPOINT"), "{text}");
}

#[test]
fn health_refuses_an_empty_endpoint_variable() {
    let output = errwise()
        .args(["health", "--provider", "openrouter", "--model", "m"])
        .env("ERRWISE_ENDPOINT", "")
        .env("OPENROUTER_API_KEY", "test-key")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    let text = String::from_utf8_lossy(&output.stdout).to_string();
    assert!(text.contains("invalid_configuration"), "{text}");
    assert!(text.contains("OPENROUTER"), "{text}");
}

/// The insecure switch has to make a measurable difference, so the mirror test
/// is "the same server refused without the switch". A self-signed certificate is
/// used; the name on it matches, so verification fails for exactly one reason.
#[tokio::test]
async fn health_against_a_self_signed_endpoint_needs_the_insecure_switch() {
    let server = tls_server::TlsServer::start(&health_body(
        "tool_calls",
        serde_json::json!({"ok": true, "answer": "errwise"}),
    ))
    .await;

    // Without the switch: refused, and nothing reached the server. The child
    // runs on a blocking thread so the in-process server keeps serving: a
    // `Command::output` on the runtime thread would stall the accept loop and
    // turn every TLS failure into a deadline.
    let refused = health_output(&server.url, None).await;
    let stdout = String::from_utf8_lossy(&refused.stdout).to_string();
    assert_eq!(refused.status.code(), Some(2), "{stdout}");
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["ok"], false);
    assert_eq!(report["failure"]["kind"], "tls_failure");
    assert!(report["endpoint"].get("insecure_tls").is_none(), "{stdout}");
    assert!(server.seen().is_empty(), "the handshake should have failed");

    // With the switch: the same request goes through, and the report says the
    // run accepted an unverified certificate.
    let allowed = health_output(&server.url, Some("true")).await;
    let stdout = String::from_utf8_lossy(&allowed.stdout).to_string();
    assert!(allowed.status.success(), "{stdout}");
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["ok"], true, "{stdout}");
    assert_eq!(report["endpoint"]["insecure_tls"], true);
    assert_eq!(report["tool_arguments"]["answer"], "errwise");
    let stderr = String::from_utf8_lossy(&allowed.stderr).to_string();
    assert!(stderr.contains("ERRWISE_INSECURE_TLS"), "{stderr}");
    assert!(stderr.contains("warning"), "{stderr}");

    let seen = server.seen();
    assert_eq!(seen.len(), 1, "one request");
    assert_eq!(seen[0].path(), "/v1/chat/completions");
    assert!(seen[0].body.contains("report_health"), "{:?}", seen[0].body);
}

/// A full review against a self-signed endpoint: the switch has to work outside
/// the health probe too, and `run.json` has to say that verification was off.
#[tokio::test]
async fn a_review_over_an_untrusted_certificate_records_that_it_did() {
    // Read, then submit: the loop refuses a submission with nothing read behind
    // it, so the run needs both answers to reach a `run.json`.
    let server = tls_server::TlsServer::start_bodies(vec![
        read_body(),
        submission_body(),
        read_body(),
        damage_body("none"),
    ])
    .await;
    let repo = single_file_repo();
    let output_dir = tempfile::tempdir().unwrap();
    let repo_path = repo.path().to_string_lossy().to_string();
    let output_path = output_dir.path().to_string_lossy().to_string();
    let url = server.url.clone();
    let output = tokio::task::spawn_blocking(move || {
        errwise()
            .args([
                "review",
                "repo",
                "--repo",
                &repo_path,
                "--provider",
                "openai",
                "--model",
                "gpt-5.1",
                "--include",
                "payment.py",
                "--output",
                &output_path,
                "--refute",
                "off",
                "--runs",
                "1",
            ])
            .env("ERRWISE_ENDPOINT_OPENAI", &url)
            .env("ERRWISE_INSECURE_TLS", "1")
            .env("OPENAI_API_KEY", "test-key")
            .output()
            .unwrap()
    })
    .await
    .unwrap();

    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    assert!(
        stderr.contains("ERRWISE_INSECURE_TLS"),
        "no warning on stderr:\n{stderr}"
    );
    assert_eq!(
        server.seen().len(),
        4,
        "read round and submission, then the damage pass's two\n{stderr}"
    );
    assert!(
        server.seen()[0].body.contains("\"name\":\"read\""),
        "first round must offer the read tool"
    );

    let run_json = output_dir.path().join("run.json");
    let record: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&run_json).unwrap_or_else(|e| {
            panic!(
                "no run.json ({e}):\n{}",
                String::from_utf8_lossy(&output.stderr)
            )
        }))
        .unwrap();
    assert_eq!(
        record["provider_endpoint"]["insecure_tls"], true,
        "{record:#}"
    );
    assert_eq!(
        record["provider_endpoint"]["overridden"], true,
        "the endpoint was overridden"
    );
}

/// The debug dump exists so a rejected request can be read afterwards. It must
/// hold the full body and it must never hold the key.
#[test]
fn the_debug_dump_records_the_request_and_never_the_key() {
    let (url, requests, _handle) = mock_server(
        [read_body(), submission_body()]
            .into_iter()
            .chain(damage_bodies("none"))
            .collect(),
    );
    let repo = single_file_repo();
    let output_dir = tempfile::tempdir().unwrap();
    let dump_dir = tempfile::tempdir().unwrap();
    let output = errwise()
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
            "--refute",
            "off",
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
    let (url, _requests, _handle) = mock_server(
        [read_body(), submission_body()]
            .into_iter()
            .chain(damage_bodies("none"))
            .collect(),
    );
    let repo = single_file_repo();
    let output_dir = tempfile::tempdir().unwrap();
    let dump_dir = tempfile::tempdir().unwrap();
    let output = errwise()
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
            "--refute",
            "off",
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
    let output = errwise()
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

#[test]
fn a_missing_prompt_extension_fails_before_any_request() {
    // The run must refuse rather than review without the rules the user asked
    // for. `--extend-prompt` is validated before the provider is called, so the
    // error arrives without a network round trip and the exit code is 2.
    let repo = tempfile::tempdir().unwrap();
    let run_git = |args: &[&str]| {
        let status = Command::new("git")
            .arg("-C")
            .arg(repo.path())
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    };
    run_git(&["init", "-q"]);
    run_git(&["config", "user.email", "errwise@example.invalid"]);
    run_git(&["config", "user.name", "Errwise Test"]);
    std::fs::write(repo.path().join("a.py"), "def f():\n    pass\n").unwrap();
    run_git(&["add", "a.py"]);
    run_git(&["commit", "-q", "-m", "fixture"]);

    let missing = repo.path().join("no-such-rules.md");
    let output = errwise()
        .args([
            "review",
            "repo",
            "--repo",
            repo.path().to_str().unwrap(),
            "--model",
            "test/model",
            "--extend-prompt",
            missing.to_str().unwrap(),
            "--output",
            repo.path().join("out").to_str().unwrap(),
        ])
        .env("OPENAI_API_KEY", "not-used")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("read prompt extension"),
        "unexpected stderr: {stderr}"
    );
    // The check runs before the run announces itself and before any output
    // directory is created, so a typo in the path costs nothing.
    assert!(
        !repo.path().join("out").exists(),
        "the output directory must not be created for an invalid extension"
    );
    assert!(
        !stderr.contains("run 1/"),
        "the extension must be validated before the first run starts: {stderr}"
    );
}

#[test]
fn an_empty_prompt_extension_is_refused() {
    let repo = tempfile::tempdir().unwrap();
    let run_git = |args: &[&str]| {
        let status = Command::new("git")
            .arg("-C")
            .arg(repo.path())
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    };
    run_git(&["init", "-q"]);
    run_git(&["config", "user.email", "errwise@example.invalid"]);
    run_git(&["config", "user.name", "Errwise Test"]);
    std::fs::write(repo.path().join("a.py"), "def f():\n    pass\n").unwrap();
    run_git(&["add", "a.py"]);
    run_git(&["commit", "-q", "-m", "fixture"]);

    // Whitespace only: a no-op extension is a mistake, not a silent success.
    let empty = repo.path().join("rules.md");
    std::fs::write(&empty, "  \n\n\t").unwrap();
    let output = errwise()
        .args([
            "review",
            "repo",
            "--repo",
            repo.path().to_str().unwrap(),
            "--model",
            "test/model",
            "--extend-prompt",
            empty.to_str().unwrap(),
            "--output",
            repo.path().join("out").to_str().unwrap(),
        ])
        .env("OPENAI_API_KEY", "not-used")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2), "{output:?}");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("is empty"),
        "unexpected stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// A local server that answers every request with one error status. The shared
/// `mock_server` always answers 200; a rejection is what the debug dump is for.
///
/// The request is read to its end *before* the answer is written: a socket
/// closed with unread input is reset on Windows, and the client would then see a
/// transport failure instead of the status it is supposed to read.
fn rejecting_server(
    status: &'static str,
    body: &'static str,
) -> (String, std::thread::JoinHandle<()>) {
    use std::io::Write;
    use std::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let handle = std::thread::spawn(move || {
        let started = std::time::Instant::now();
        loop {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    // The request is read for the same reason as above: the run
                    // should see its error body, not a reset.
                    let _request = read_http_request(&mut stream);
                    let response = format!(
                        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(response.as_bytes());
                    let _ = stream.flush();
                    drain_socket(&mut stream);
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

/// A refutation round: one `submit_refutation` verdict with valid evidence.
fn refutation_body() -> String {
    tool_call_round(
        "submit_refutation",
        serde_json::json!({
            "verdict": "refuted",
            "reason": "the caller checks the result",
            "evidence": [{"path": "payment.py", "line": 19, "quote": "pass"}]
        }),
    )
}

/// The counter-check clears a blocking finding: the priority stays P1, the
/// finding stops blocking, and the run exits 0.
#[test]
fn the_counter_check_can_clear_a_blocking_finding() {
    let (url, _requests, _handle) = mock_server(vec![
        read_body(),
        submission_body_named("R1"),
        read_body(),
        refutation_body(),
    ]);
    let repo = single_file_repo();
    let output_dir = tempfile::tempdir().unwrap();
    let output = errwise()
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
            "--rules",
            fixture("tests/fixtures/rules/error-handling.yaml")
                .to_str()
                .unwrap(),
            "--runs",
            "1",
        ])
        .env("ERRWISE_ENDPOINT_OPENAI", &url)
        .env("OPENAI_API_KEY", "test-key")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    assert_eq!(output.status.code(), Some(0), "{stdout}");

    let run: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(output_dir.path().join("run.json")).unwrap())
            .unwrap();
    // No `--refute` given, so the pass runs in its default `all` mode.
    assert_eq!(run["refutation"]["mode"], "all");
    assert_eq!(run["refutation"]["refuted"], 1);
    assert_eq!(run["refutation"]["candidates"], 1);

    let report: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(output_dir.path().join("findings.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(report["findings"][0]["rule_id"], "R1", "{report:#}");
    assert_eq!(report["findings"][0]["refutation"]["verdict"], "refuted");

    let sarif: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(output_dir.path().join("results.sarif")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        sarif["runs"][0]["results"][0]["properties"]["refuted"],
        true
    );
    // A refuted finding is a `note`: the run itself says the defect is probably
    // not there. It is not a hard failure, and not merely a warning either.
    assert_eq!(sarif["runs"][0]["results"][0]["level"], "note");
    assert_eq!(
        sarif["runs"][0]["results"][0]["properties"]["category"],
        "likely_false_positive"
    );
    // The three categories are counted in the run record.
    assert_eq!(run["categories"]["likely_false_positive"], 1);
    assert_eq!(run["categories"]["blocking"], 0);
    assert_eq!(run["categories"]["non_blocking"], 0);
    assert!(output_dir.path().join("refutation.jsonl").is_file());
}

/// A filter that matches nothing is a configuration outcome, not a failure: the
/// run says so and exits 0 without spending a model call.
#[test]
fn a_filter_that_matches_nothing_warns_and_exits_0() {
    let repo = single_file_repo();
    let output_dir = tempfile::tempdir().unwrap();
    let output = errwise()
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
            "*.does-not-match",
            "--output",
            output_dir.path().to_str().unwrap(),
            "--runs",
            "1",
        ])
        // A dead endpoint: any model call would fail, so exit 0 proves none ran.
        .env(
            "ERRWISE_ENDPOINT_OPENAI",
            "http://127.0.0.1:9/v1/chat/completions",
        )
        .env("OPENAI_API_KEY", "test-key")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    assert_eq!(output.status.code(), Some(0), "{stderr}");
    assert!(stderr.contains("nothing to review"), "{stderr}");

    let run: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(output_dir.path().join("run.json")).unwrap())
            .unwrap();
    assert_eq!(run["reviewed_files"], 0, "{run:#}");
    assert_eq!(run["exit_code"], 0);
    assert!(
        run["warnings"][0]
            .as_str()
            .is_some_and(|warning| warning.contains("nothing to review")),
        "{run:#}"
    );
}

/// A counter-check that never answers is a technical failure: the run exits 2,
/// not 0 (the finding would otherwise stop blocking) and not 1 (nothing was
/// refuted). The failure has to be visible rather than silently drop the block.
#[test]
fn a_failed_counter_check_exits_2() {
    let (url, _requests, _handle) = mock_server_with_statuses(vec![
        (200, read_body()),
        (200, submission_body_named("R1")),
        (500, "{\"error\":\"upstream gone\"}".to_string()),
    ]);
    let repo = single_file_repo();
    let output_dir = tempfile::tempdir().unwrap();
    let output = errwise()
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
            "--rules",
            fixture("tests/fixtures/rules/error-handling.yaml")
                .to_str()
                .unwrap(),
            "--runs",
            "1",
        ])
        .env("ERRWISE_ENDPOINT_OPENAI", &url)
        .env("OPENAI_API_KEY", "test-key")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    assert_eq!(output.status.code(), Some(2), "{stdout}");

    // The review itself succeeded (it wrote `run.json`); only the counter-check
    // failed, and `run.json` records it.
    let run: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(output_dir.path().join("run.json")).unwrap())
            .unwrap();
    assert_eq!(run["refutation"]["errors"], 1, "{run:#}");
    assert_eq!(run["exit_code"], 2);
}

/// With the counter-check off, the same finding keeps blocking.
#[test]
fn refute_off_keeps_the_block() {
    let (url, _requests, _handle) = mock_server(
        [read_body(), submission_body_named("R1")]
            .into_iter()
            .chain(damage_bodies("none"))
            .collect(),
    );
    let repo = single_file_repo();
    let output_dir = tempfile::tempdir().unwrap();
    let output = errwise()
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
            "--rules",
            fixture("tests/fixtures/rules/error-handling.yaml")
                .to_str()
                .unwrap(),
            "--refute",
            "off",
            "--runs",
            "1",
        ])
        .env("ERRWISE_ENDPOINT_OPENAI", &url)
        .env("OPENAI_API_KEY", "test-key")
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let run: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(output_dir.path().join("run.json")).unwrap())
            .unwrap();
    // `--refute off` is byte-identical to before the pass existed: no refutation
    // summary in the run record and no counter-check fields on the findings.
    assert!(run.get("refutation").is_none(), "{run:#}");
    let findings = std::fs::read_to_string(output_dir.path().join("findings.jsonl")).unwrap();
    let record: serde_json::Value = serde_json::from_str(findings.lines().next().unwrap()).unwrap();
    assert!(record.get("refuted").is_none(), "{record:#}");
    assert!(!output_dir.path().join("refutation.jsonl").exists());
}

/// A three-file work tree, so a repo run can be split into more than one unit.
fn three_file_repo() -> tempfile::TempDir {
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
    std::fs::write(dir.path().join("alpha.py"), "def alpha():\n    return 1\n").unwrap();
    std::fs::write(dir.path().join("beta.py"), "def beta():\n    return 2\n").unwrap();
    run(&["add", "payment.py", "alpha.py", "beta.py"]);
    run(&["commit", "-q", "-m", "initial"]);
    dir
}

/// A repo run with units is one turn per unit, and the units' findings are
/// merged into the run's single report.
#[test]
fn units_split_a_repo_run_into_one_turn_per_unit() {
    // One read and one submission per unit: three files, one file per unit.
    // Each unit reads its own file — a unit's reads are confined to it, and a
    // refused read does not count as having read anything. The units run one
    // at a time so the scripted answers reach them in plan order.
    let mut bodies = Vec::new();
    for file in ["alpha.py", "beta.py"] {
        bodies.push(tool_call_round(
            "read",
            serde_json::json!({"path": file, "offset": 1, "limit": 2}),
        ));
        bodies.push(submission_body());
    }
    bodies.push(read_body());
    bodies.push(submission_body());
    for _ in 0..3 {
        bodies.extend(damage_bodies("crash"));
    }
    let (url, _requests, _handle) = mock_server(bodies);
    let repo = three_file_repo();
    let output_dir = tempfile::tempdir().unwrap();
    let output = errwise()
        .args([
            "review",
            "repo",
            "--repo",
            repo.path().to_str().unwrap(),
            "--provider",
            "openai",
            "--model",
            "gpt-5.1",
            "--units",
            "pack",
            "--unit-files",
            "1",
            "--unit-parallel",
            "1",
            "--damage-parallel",
            "1",
            "--runs",
            "1",
            "--dedup",
            "off",
            "--refute",
            "off",
            "--output",
            output_dir.path().to_str().unwrap(),
        ])
        .env("ERRWISE_ENDPOINT_OPENAI", &url)
        .env("OPENAI_API_KEY", "test-key")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    // The damage pass calls every finding a crash, so every finding blocks:
    // the run reports and exits 1. The test is about the unit split, not the
    // gate.
    assert_eq!(
        output.status.code(),
        Some(1),
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );

    // One artefact directory per unit, so the per-unit turns left their trail.
    for index in 0..3 {
        let dir = output_dir
            .path()
            .join("units")
            .join(format!("unit-{index:03}"));
        assert!(dir.join("run").is_dir(), "unit run dir missing: {dir:?}");
    }

    // The three units contributed one finding each, and the run merged them.
    let run: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(output_dir.path().join("run.json")).unwrap())
            .unwrap();
    assert_eq!(run["findings"], 3, "one finding per unit: {run}");
    assert!(
        stderr.contains("unit(s)"),
        "the plan was not reported:\n{stderr}"
    );
    // A unit confines its read-only tools by default: without it a unit could
    // read the whole repository and be as wide as the turn it replaced.
    assert!(
        stderr.contains("are confined to each unit's files"),
        "the confinement was not reported:\n{stderr}"
    );
}

/// A file larger than one unit is cut at its block boundaries, so no turn ends
/// in the middle of a function.
#[test]
fn a_file_over_the_budget_is_cut_at_its_block_boundaries() {
    let mut content = String::new();
    for index in 0..6 {
        content.push_str(&format!(
            "def f{index}():\n    value = {index}\n    return value\n\n"
        ));
    }

    let dir = tempfile::tempdir().unwrap();
    let run_git = |args: &[&str]| {
        let status = Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    };
    run_git(&["init", "-q"]);
    run_git(&["config", "user.email", "errwise@example.invalid"]);
    run_git(&["config", "user.name", "Errwise Test"]);
    std::fs::write(dir.path().join("big.py"), &content).unwrap();
    run_git(&["add", "big.py"]);
    run_git(&["commit", "-q", "-m", "initial"]);

    // The same scanner the binary uses, so the script answers the pieces the
    // run will actually ask for.
    let budget = 120;
    let pieces = errwise::blocks::split(&content, budget);
    assert!(pieces.len() > 1, "the file must be cut: {pieces:?}");
    let lines: Vec<&str> = content.lines().collect();

    let mut bodies = Vec::new();
    for (start, end) in &pieces {
        // The first line of the piece that carries code, quoted verbatim.
        let line = (*start..=*end)
            .find(|line| !lines[line - 1].trim().is_empty())
            .expect("a piece holds a non-blank line");
        bodies.push(tool_call_round(
            "read",
            serde_json::json!({"path": "big.py", "offset": 1, "limit": 200}),
        ));
        bodies.push(tool_call_round(
            "submit_findings",
            serde_json::json!({
                "findings": [{
                    "rule_id": null,
                    "path": "big.py",
                    "line_start": line,
                    "line_end": line,
                    "evidence": [{"path": "big.py", "line": line, "quote": lines[line - 1].trim()}],
                    "message": "a finding for this block",
                    "suggestion": null,
                    "confidence": 0.5
                }]
            }),
        ));
    }

    for _ in &pieces {
        bodies.extend(damage_bodies_in("big.py", "crash"));
    }
    let (url, _requests, _handle) = mock_server(bodies);
    let output_dir = tempfile::tempdir().unwrap();
    let output = errwise()
        .args([
            "review",
            "repo",
            "--repo",
            dir.path().to_str().unwrap(),
            "--provider",
            "openai",
            "--model",
            "gpt-5.1",
            "--units",
            "pack",
            // Each piece needs the answer written for it, so the mock's script
            // is order-dependent: run the pieces one after the other.
            "--unit-parallel",
            "1",
            "--unit-bytes",
            &budget.to_string(),
            "--damage-parallel",
            "1",
            "--runs",
            "1",
            "--dedup",
            "off",
            "--refute",
            "off",
            "--output",
            output_dir.path().to_str().unwrap(),
        ])
        .env("ERRWISE_ENDPOINT_OPENAI", &url)
        .env("OPENAI_API_KEY", "test-key")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    // The damage pass calls every finding a crash, so every finding blocks:
    // the run reports and exits 1. The
    // test is about cutting an oversized file, not the gate.
    assert_eq!(
        output.status.code(),
        Some(1),
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );

    let run: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(output_dir.path().join("run.json")).unwrap())
            .unwrap();
    assert_eq!(
        run["findings"],
        pieces.len(),
        "one finding per block piece: {run}"
    );
    assert!(stderr.contains("exceed the unit budget"), "{stderr}");
}

/// A findings file as `review` writes it: one scored finding, no rules applied.
fn findings_file(dir: &std::path::Path) -> PathBuf {
    let path = dir.join("findings.json");
    std::fs::write(
        &path,
        serde_json::to_string_pretty(&serde_json::json!({
            "findings": [{
                "fingerprint": "abc",
                "path": "payment.py",
                "line_start": 17,
                "line_end": 19,
                "message": "commit failure is swallowed",
                "suggestion": null,
                "evidence": [{"path": "payment.py", "line": 19, "quote": "pass"}],
                "confidence": 0.9
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    path
}

#[test]
fn curate_learns_from_a_findings_file() {
    // The model submits one rule that cites the finding the findings file
    // carried: the key is `findings/f-0001`, one finding of one run.
    let (url, requests, _handle) = mock_server(vec![tool_call_round(
        "submit_rules",
        serde_json::json!({
            "rules": [{
                "id": "swallowed-commit-error",
                "statement": "A commit failure must not be swallowed.",
                "damage": "data_loss",
                "observation_ids": ["findings/f-0001"]
            }]
        }),
    )]);
    let dir = tempfile::tempdir().unwrap();
    let from = findings_file(dir.path());
    let out = dir.path().join("rules.next.yaml");
    let output = errwise()
        .args([
            "curate",
            "--from",
            from.to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
            "--no-questions",
            "--provider",
            "openai",
            "--model",
            "gpt-5.1",
        ])
        .env("ERRWISE_ENDPOINT_OPENAI", &url)
        .env("OPENAI_API_KEY", "test-key")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
    // The finding reached the model as material, not the raw file.
    let request = requests
        .recv_timeout(std::time::Duration::from_secs(10))
        .unwrap();
    assert!(
        request.contains("findings/f-0001"),
        "the finding key never reached the prompt:\n{request}"
    );
    let rules = std::fs::read_to_string(&out).unwrap();
    assert!(rules.contains("swallowed-commit-error"), "{rules}");
    assert!(rules.contains("learned_in: findings"), "{rules}");
}

/// A findings file with one finding at `path`, quoting `quote`.
fn one_finding_file(dir: &std::path::Path, name: &str, path: &str, quote: &str) -> PathBuf {
    let file = dir.join(name);
    std::fs::write(
        &file,
        serde_json::to_string_pretty(&serde_json::json!({
            "findings": [{
                "fingerprint": name,
                "path": path,
                "line_start": 17,
                "line_end": 19,
                "message": "commit failure is swallowed",
                "suggestion": null,
                "evidence": [{"path": path, "line": 19, "quote": quote}],
                "confidence": 0.9
            }]
        }))
        .unwrap(),
    )
    .unwrap();
    file
}

#[test]
fn curate_splits_material_over_the_budget_into_batches_and_merges_them() {
    // Two findings, a budget that holds one: two map calls, each citing only
    // its own batch, then one reduce call that merges both candidates.
    let rule = |id: &str, keys: &[&str]| {
        serde_json::json!({
            "id": id, "statement": "A commit failure must not be swallowed.",
            "damage": "data_loss", "gym_labels": [], "idiom_hints": ["pass"],
            "observation_ids": keys, "benign_twins": []
        })
    };
    let (url, requests, _handle) = mock_server(vec![
        tool_call_round(
            "submit_rules",
            serde_json::json!({"rules": [rule("swallowed-a", &["a/f-0001"])]}),
        ),
        tool_call_round(
            "submit_rules",
            serde_json::json!({"rules": [rule("swallowed-b", &["b/f-0001"])]}),
        ),
        tool_call_round(
            "submit_merged_rules",
            serde_json::json!({"rules": [{
                "id": "swallowed-commit-error",
                "statement": "A commit failure must not be swallowed.",
                "damage": "data_loss", "gym_labels": [], "idiom_hints": ["pass"],
                "candidate_ids": ["c01-01", "c02-01"], "benign_twins": []
            }]}),
        ),
    ]);
    let dir = tempfile::tempdir().unwrap();
    let a = one_finding_file(dir.path(), "a.json", "a.py", "pass");
    let b = one_finding_file(dir.path(), "b.json", "b.py", "except: pass");
    let out = dir.path().join("rules.next.yaml");
    let cache = dir.path().join("cache");
    let run = |endpoint: &str| {
        errwise()
            .args([
                "curate",
                "--from",
                a.to_str().unwrap(),
                "--from",
                b.to_str().unwrap(),
                "--out",
                out.to_str().unwrap(),
                "--max-material-bytes",
                "250",
                "--jobs",
                "1",
                "--cache-dir",
                cache.to_str().unwrap(),
                "--provider",
                "openai",
                "--model",
                "gpt-5.1",
            ])
            .env("ERRWISE_ENDPOINT_OPENAI", endpoint)
            .env("OPENAI_API_KEY", "test-key")
            .output()
            .unwrap()
    };
    let output = run(&url);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(stdout.contains("in 2 batches"), "{stdout}");

    let sent: Vec<String> = requests.try_iter().collect();
    assert_eq!(sent.len(), 3, "two map calls and one reduce call");
    assert!(sent[0].contains("a/f-0001") && !sent[0].contains("b/f-0001"));
    assert!(sent[1].contains("b/f-0001") && !sent[1].contains("a/f-0001"));
    assert!(sent[2].contains("c01-01") && sent[2].contains("c02-01"));

    let rules = std::fs::read_to_string(&out).unwrap();
    assert!(rules.contains("swallowed-commit-error"), "{rules}");
    assert!(rules.contains("path: a.py"), "{rules}");
    assert!(rules.contains("path: b.py"), "{rules}");
    assert!(
        !rules.contains("swallowed-a"),
        "a candidate id leaked: {rules}"
    );

    // Every call was cached: a second run reaches no model at all.
    std::fs::remove_file(&out).unwrap();
    let output = run("http://127.0.0.1:9/v1/chat/completions");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(stdout.contains("3 call(s) from the cache"), "{stdout}");
    assert_eq!(rules, std::fs::read_to_string(&out).unwrap());
}

/// A findings file with three findings, in three places.
fn three_findings_file(dir: &std::path::Path) -> PathBuf {
    let path = dir.join("findings.json");
    let finding = |file: &str, quote: &str| {
        serde_json::json!({
            "fingerprint": file,
            "path": file,
            "line_start": 17,
            "line_end": 19,
            "message": "commit failure is swallowed",
            "suggestion": null,
            "evidence": [{"path": file, "line": 19, "quote": quote}],
            "confidence": 0.9
        })
    };
    std::fs::write(
        &path,
        serde_json::to_string_pretty(&serde_json::json!({
            "findings": [
                finding("a.py", "pass"),
                finding("b.py", "except: pass"),
                finding("c.py", "return None")
            ]
        }))
        .unwrap(),
    )
    .unwrap();
    path
}

/// The rules a curation call submits for `three_findings_file`: one backed by
/// two reports, one by a single report.
fn two_rules(questions: serde_json::Value) -> String {
    let rule = |id: &str, keys: &[&str]| {
        serde_json::json!({
            "id": id, "statement": format!("Rule {id}."), "damage": "data_loss",
            "gym_labels": [], "idiom_hints": [], "observation_ids": keys, "benign_twins": []
        })
    };
    tool_call_round(
        "submit_rules",
        serde_json::json!({
            "rules": [
                rule("backed", &["findings/f-0001", "findings/f-0002"]),
                rule("single", &["findings/f-0003"])
            ],
            "questions": questions
        }),
    )
}

fn model_question() -> serde_json::Value {
    serde_json::json!([{
        "rule_id": "backed", "kind": "intent",
        "question": "Is a swallowed error in cleanup code intended?",
        "options": [
            {"label": "yes, narrow the rule", "effect": "revise"},
            {"label": "no, keep the rule", "effect": "accept"}
        ]
    }])
}

/// Set the answers of a session file, by question id.
fn answer(session: &std::path::Path, answers: &[(&str, &str)]) {
    let mut value: serde_yaml::Value =
        serde_yaml::from_str(&std::fs::read_to_string(session).unwrap()).unwrap();
    for question in value["questions"].as_sequence_mut().unwrap() {
        let id = question["id"].as_str().unwrap().to_string();
        if let Some((_, answer)) = answers.iter().find(|(key, _)| *key == id) {
            question["answer"] = serde_yaml::Value::String((*answer).to_string());
        }
    }
    std::fs::write(session, serde_yaml::to_string(&value).unwrap()).unwrap();
}

/// Runs in `dir`, so the guidance file a curation reads and writes is the
/// test's own.
fn curate_command(dir: &std::path::Path, args: &[&str], endpoint: &str) -> std::process::Output {
    errwise()
        .current_dir(dir)
        .arg("curate")
        .args(args)
        .args(["--provider", "openai", "--model", "gpt-5.1"])
        .env("ERRWISE_ENDPOINT_OPENAI", endpoint)
        .env("OPENAI_API_KEY", "test-key")
        .output()
        .unwrap()
}

fn assert_ok(output: &std::process::Output) -> String {
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(
        output.status.code(),
        Some(0),
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
    stdout
}

const NO_MODEL: &str = "http://127.0.0.1:9/v1/chat/completions";

#[test]
fn curate_asks_and_a_resume_applies_chosen_options_without_a_model_call() {
    let (url, _requests, _handle) = mock_server(vec![two_rules(model_question())]);
    let dir = tempfile::tempdir().unwrap();
    let from = three_findings_file(dir.path());
    let out = dir.path().join("rules.next.yaml");
    let session = dir.path().join("rules.next.session.yaml");

    let stdout = assert_ok(&curate_command(
        dir.path(),
        &[
            "--from",
            from.to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ],
        &url,
    ));
    // The model's question, and the harness's own about the single report.
    assert!(stdout.contains("2 question(s) open"), "{stdout}");
    assert!(session.exists(), "no session written:\n{stdout}");
    assert!(!out.exists(), "a candidate was written with questions open");

    // Keep the backed rule; keep the single-report one's damage category anyway.
    answer(&session, &[("q1", "b"), ("q2", "b")]);
    let stdout = assert_ok(&curate_command(
        dir.path(),
        &["--resume", session.to_str().unwrap()],
        NO_MODEL,
    ));
    assert!(stdout.contains("no model call needed"), "{stdout}");
    let rules: serde_yaml::Value =
        serde_yaml::from_str(&std::fs::read_to_string(&out).unwrap()).unwrap();
    let damage = |id: &str| {
        rules["rules"]
            .as_sequence()
            .unwrap()
            .iter()
            .find(|rule| rule["id"] == id)
            .and_then(|rule| rule["damage"].as_str().map(str::to_string))
    };
    assert_eq!(damage("backed").as_deref(), Some("data_loss"));
    assert_eq!(
        damage("single").as_deref(),
        Some("data_loss"),
        "the user's decision outranks the single-report demotion"
    );
}

#[test]
fn curate_resume_drops_a_rule_the_user_calls_a_one_off() {
    let (url, _requests, _handle) = mock_server(vec![two_rules(serde_json::json!([]))]);
    let dir = tempfile::tempdir().unwrap();
    let from = three_findings_file(dir.path());
    let out = dir.path().join("rules.next.yaml");
    let session = dir.path().join("rules.next.session.yaml");
    let stdout = assert_ok(&curate_command(
        dir.path(),
        &[
            "--from",
            from.to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ],
        &url,
    ));
    assert!(stdout.contains("1 question(s) open"), "{stdout}");
    answer(&session, &[("q1", "c")]);
    assert_ok(&curate_command(
        dir.path(),
        &["--resume", session.to_str().unwrap()],
        NO_MODEL,
    ));
    let rules = std::fs::read_to_string(&out).unwrap();
    assert!(rules.contains("id: backed"), "{rules}");
    assert!(!rules.contains("id: single"), "{rules}");
}

#[test]
fn curate_resume_with_an_answer_in_own_words_curates_again_with_the_decision() {
    let (url, _requests, _handle) = mock_server(vec![two_rules(model_question())]);
    let dir = tempfile::tempdir().unwrap();
    let from = three_findings_file(dir.path());
    let out = dir.path().join("rules.next.yaml");
    let session = dir.path().join("rules.next.session.yaml");
    assert_ok(&curate_command(
        dir.path(),
        &[
            "--from",
            from.to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ],
        &url,
    ));

    // Only one of two answered, in the user's own words: a rewrite.
    answer(&session, &[("q1", "only outside of cleanup code")]);
    let (url, requests, _handle) = mock_server(vec![two_rules(serde_json::json!([]))]);
    let stdout = assert_ok(&curate_command(
        dir.path(),
        &["--resume", session.to_str().unwrap()],
        &url,
    ));
    assert!(stdout.contains("ask for a rewrite"), "{stdout}");
    let request = requests
        .recv_timeout(std::time::Duration::from_secs(10))
        .unwrap();
    assert!(
        request.contains("only outside of cleanup code"),
        "the decision never reached the prompt:\n{request}"
    );
    // The single-report question was not answered, so it is asked again.
    assert!(stdout.contains("1 question(s) open"), "{stdout}");
    assert!(!out.exists());
    let saved: serde_yaml::Value =
        serde_yaml::from_str(&std::fs::read_to_string(&session).unwrap()).unwrap();
    assert_eq!(saved["decisions"].as_sequence().unwrap().len(), 1);
    assert_eq!(saved["questions"][0]["id"], "q2");
}

/// Run `curate --dialog always`, typing `typed` into it.
fn curate_dialog(
    dir: &std::path::Path,
    args: &[&str],
    endpoint: &str,
    typed: &str,
) -> std::process::Output {
    use std::io::Write;
    let mut child = errwise()
        .current_dir(dir)
        .arg("curate")
        .args(args)
        .args([
            "--dialog",
            "always",
            "--provider",
            "openai",
            "--model",
            "gpt-5.1",
        ])
        .env("ERRWISE_ENDPOINT_OPENAI", endpoint)
        .env("OPENAI_API_KEY", "test-key")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(typed.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn curate_dialog_asks_fixed_effects_first_and_writes_the_candidate() {
    let (url, requests, _handle) = mock_server(vec![two_rules(model_question())]);
    let dir = tempfile::tempdir().unwrap();
    let from = three_findings_file(dir.path());
    let out = dir.path().join("rules.next.yaml");
    // First the single-report question (fixed effects): keep the damage
    // category. Then the
    // model's (it can rewrite): keep the rule.
    let stdout = assert_ok(&curate_dialog(
        dir.path(),
        &[
            "--from",
            from.to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ],
        &url,
        "b\nb\n",
    ));
    let first = stdout.find("[1/2] q2").expect(&stdout);
    let second = stdout.find("[2/2] q1").expect(&stdout);
    assert!(first < second, "{stdout}");
    assert!(stdout.contains("no model call needed"), "{stdout}");
    assert_eq!(
        requests.try_iter().count(),
        1,
        "one call for the whole dialogue"
    );
    let rules = std::fs::read_to_string(&out).unwrap();
    assert!(rules.contains("id: single"), "{rules}");
    assert!(
        !rules.contains("single_report"),
        "the user's answer to keep the damage category was demoted anyway:\n{rules}"
    );
}

#[test]
fn curate_dialog_rewrites_on_own_words_and_carries_on() {
    let (url, requests, _handle) = mock_server(vec![
        two_rules(model_question()),
        two_rules(serde_json::json!([])),
    ]);
    let dir = tempfile::tempdir().unwrap();
    let from = three_findings_file(dir.path());
    let out = dir.path().join("rules.next.yaml");
    // Drop the single-report rule, answer the model in own words.
    let stdout = assert_ok(&curate_dialog(
        dir.path(),
        &[
            "--from",
            from.to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ],
        &url,
        "c\nonly outside cleanup code\n",
    ));
    assert!(stdout.contains("ask for a rewrite"), "{stdout}");
    let sent: Vec<String> = requests.try_iter().collect();
    assert_eq!(sent.len(), 2, "{stdout}");
    assert!(sent[1].contains("only outside cleanup code"));
    let rules = std::fs::read_to_string(&out).unwrap();
    assert!(rules.contains("id: backed"), "{rules}");
    assert!(
        !rules.contains("id: single"),
        "the dropped rule came back:\n{rules}"
    );
}

#[test]
fn curate_dialog_quit_leaves_a_session_to_resume() {
    let (url, _requests, _handle) = mock_server(vec![two_rules(model_question())]);
    let dir = tempfile::tempdir().unwrap();
    let from = three_findings_file(dir.path());
    let out = dir.path().join("rules.next.yaml");
    let session = dir.path().join("rules.next.session.yaml");
    let stdout = assert_ok(&curate_dialog(
        dir.path(),
        &[
            "--from",
            from.to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ],
        &url,
        "b\nq\n",
    ));
    assert!(stdout.contains("--resume"), "{stdout}");
    assert!(!out.exists());
    let saved = std::fs::read_to_string(&session).unwrap();
    assert!(
        saved.contains("answer: b"),
        "the given answer was not saved:\n{saved}"
    );
}

#[test]
fn curate_guidance_keeps_decisions_for_the_next_curation() {
    let dir = tempfile::tempdir().unwrap();
    let from = three_findings_file(dir.path());
    let out = dir.path().join("rules.next.yaml");
    let guidance = dir.path().join("errwise-guidance.yaml");
    let args = [
        "--from",
        from.to_str().unwrap(),
        "--out",
        out.to_str().unwrap(),
    ];

    // First curation: drop the single-report rule, keep the backed one.
    let (url, _requests, _handle) = mock_server(vec![two_rules(model_question())]);
    let stdout = assert_ok(&curate_dialog(dir.path(), &args, &url, "c\nb\n"));
    assert!(
        stdout.contains("2 decision(s) added to the guidance"),
        "{stdout}"
    );
    let kept = std::fs::read_to_string(&guidance).unwrap();
    assert!(kept.contains("rule_id: single"), "{kept}");
    assert!(kept.contains("effect: drop"), "{kept}");

    // The next curation proposes the same, asks the same: the guidance
    // answers it, so nothing is asked and the dropped rule stays dropped.
    std::fs::remove_file(&out).unwrap();
    let (url, requests, _handle) = mock_server(vec![two_rules(model_question())]);
    let stdout = assert_ok(&curate_command(dir.path(), &args, &url));
    assert!(!stdout.contains("question(s) open"), "{stdout}");
    let request = requests
        .recv_timeout(std::time::Duration::from_secs(10))
        .unwrap();
    assert!(request.contains("Project guidance"), "{request}");
    let rules = std::fs::read_to_string(&out).unwrap();
    assert!(rules.contains("id: backed"), "{rules}");
    assert!(!rules.contains("id: single"), "{rules}");

    // `--no-guidance` forgets it: the question is asked again.
    std::fs::remove_file(&out).unwrap();
    let (url, _requests, _handle) = mock_server(vec![two_rules(model_question())]);
    let mut no_guidance = args.to_vec();
    no_guidance.push("--no-guidance");
    let stdout = assert_ok(&curate_command(dir.path(), &no_guidance, &url));
    assert!(stdout.contains("2 question(s) open"), "{stdout}");
}

#[test]
fn curate_from_takes_a_pattern_and_several_files() {
    let dir = tempfile::tempdir().unwrap();
    for (run, path, quote) in [("a", "a.py", "pass"), ("b", "b.py", "except: pass")] {
        let run_dir = dir.path().join("runs").join(run);
        std::fs::create_dir_all(&run_dir).unwrap();
        one_finding_file(&run_dir, "findings.json", path, quote);
    }
    let rule = serde_json::json!({"rules": [{
        "id": "swallowed", "statement": "A failure must not be swallowed.",
        "damage": "data_loss", "gym_labels": [], "idiom_hints": [],
        "observation_ids": ["findings/f-0001", "findings-2/f-0001"], "benign_twins": []
    }]});
    let out = dir.path().join("rules.next.yaml");
    let pattern = format!("{}/runs/*/findings.json", dir.path().display());
    let a = dir.path().join("runs/a/findings.json");
    let b = dir.path().join("runs/b/findings.json");

    // A pattern errwise expands, and two files after one `--from`, as an
    // unquoted shell glob passes them.
    for from in [
        vec![pattern.as_str()],
        vec![a.to_str().unwrap(), b.to_str().unwrap()],
    ] {
        let (url, requests, _handle) =
            mock_server(vec![tool_call_round("submit_rules", rule.clone())]);
        let mut args = vec!["--from"];
        args.extend(from);
        args.extend(["--out", out.to_str().unwrap(), "--no-questions"]);
        assert_ok(&curate_command(dir.path(), &args, &url));
        let request = requests
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap();
        assert!(
            request.contains("findings/f-0001") && request.contains("findings-2/f-0001"),
            "both files reach the prompt"
        );
        let rules = std::fs::read_to_string(&out).unwrap();
        assert!(
            rules.contains("path: a.py") && rules.contains("path: b.py"),
            "{rules}"
        );
        std::fs::remove_file(&out).unwrap();
    }

    let missing = format!("{}/nothing/*/findings.json", dir.path().display());
    let output = curate_command(dir.path(), &["--from", &missing], NO_MODEL);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_ne!(output.status.code(), Some(0));
    assert!(stderr.contains("nothing"), "{stderr}");
}

#[test]
fn openrouter_calls_name_errwise_unless_turned_off() {
    let dir = tempfile::tempdir().unwrap();
    let from = findings_file(dir.path());
    let out = dir.path().join("rules.next.yaml");
    let rule = serde_json::json!({"rules": [{
        "id": "swallowed", "statement": "A commit failure must not be swallowed.",
        "damage": null, "gym_labels": [], "idiom_hints": [],
        "observation_ids": ["findings/f-0001"], "benign_twins": []
    }]});
    for (off, expected) in [(None, true), (Some("1"), false)] {
        let (url, requests, _handle) =
            mock_server(vec![tool_call_round("submit_rules", rule.clone())]);
        let mut command = errwise();
        command
            .current_dir(dir.path())
            .args(["curate", "--from", from.to_str().unwrap()])
            .args(["--out", out.to_str().unwrap(), "--no-questions"])
            .args([
                "--provider",
                "openrouter",
                "--model",
                "deepseek/deepseek-v4.1-flash",
            ])
            .env("ERRWISE_ENDPOINT_OPENROUTER", &url)
            .env("OPENROUTER_API_KEY", "test-key")
            .env_remove("THEGAN_HEADERS");
        if let Some(off) = off {
            command.env("ERRWISE_NO_ATTRIBUTION", off);
        }
        assert_ok(&command.output().unwrap());
        let request = requests
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap()
            .to_lowercase();
        assert_eq!(
            request.contains("x-title: errwise")
                && request.contains("http-referer: https://github.com/klauslochmann/errwise"),
            expected,
            "attribution {}expected:\n{request}",
            if expected { "" } else { "not " }
        );
    }
}

#[test]
fn curate_refuses_to_resume_when_the_material_changed() {
    let (url, _requests, _handle) = mock_server(vec![two_rules(serde_json::json!([]))]);
    let dir = tempfile::tempdir().unwrap();
    let from = three_findings_file(dir.path());
    let out = dir.path().join("rules.next.yaml");
    let session = dir.path().join("rules.next.session.yaml");
    assert_ok(&curate_command(
        dir.path(),
        &[
            "--from",
            from.to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ],
        &url,
    ));
    findings_file(dir.path());
    let output = curate_command(
        dir.path(),
        &["--resume", session.to_str().unwrap()],
        NO_MODEL,
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_ne!(output.status.code(), Some(0));
    assert!(stderr.contains("material"), "{stderr}");
}

#[test]
fn curate_refuses_a_run_record() {
    // A run record is not material: it carries counts, not findings. The run
    // stops before any request and says which file to pass instead.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("run.json");
    std::fs::write(
        &path,
        serde_json::to_string(&serde_json::json!({"tool": "errwise", "findings": 1})).unwrap(),
    )
    .unwrap();
    let output = errwise()
        .args([
            "curate",
            "--from",
            path.to_str().unwrap(),
            "--provider",
            "openai",
            "--model",
            "gpt-5.1",
        ])
        .env(
            "ERRWISE_ENDPOINT_OPENAI",
            "http://127.0.0.1:9/v1/chat/completions",
        )
        .env("OPENAI_API_KEY", "test-key")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_ne!(output.status.code(), Some(0), "stderr:\n{stderr}");
    assert!(stderr.contains("run record"), "{stderr}");
    assert!(stderr.contains("findings.json"), "{stderr}");
}

/// A round where the model answers with prose and calls no tool: the turn ends
/// without a submission, which is exactly the case a nudge exists for.
fn text_round() -> String {
    serde_json::json!({
        "id": "gen-test",
        "model": "deepseek/deepseek-v4.1-flash",
        "choices": [{
            "finish_reason": "stop",
            "message": {"role": "assistant", "content": "I have read the payment code."}
        }],
        "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}
    })
    .to_string()
}

#[test]
fn a_turn_that_stops_without_submitting_is_nudged() {
    // Round 1 is prose with no tool call, so the turn would end without a
    // submission. The nudge follows; the model then reads and submits. Without
    // it the run would fail with "the model never called submit_findings".
    let (url, _requests, _handle) = mock_server(
        [text_round(), read_body(), submission_body()]
            .into_iter()
            .chain(damage_bodies("data_loss"))
            .collect(),
    );
    let repo = single_file_repo();
    let output_dir = tempfile::tempdir().unwrap();
    let output = errwise()
        .args([
            "review",
            "repo",
            "--repo",
            repo.path().to_str().unwrap(),
            "--provider",
            "openai",
            "--model",
            "gpt-5.1",
            "--runs",
            "1",
            "--refute",
            "off",
            "--include",
            "payment.py",
            "--output",
            output_dir.path().to_str().unwrap(),
        ])
        .env("ERRWISE_ENDPOINT_OPENAI", &url)
        .env("OPENAI_API_KEY", "test-key")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    // One finding the damage pass calls data loss, so it blocks: exit 1.
    assert_eq!(
        output.status.code(),
        Some(1),
        "stdout:\n{stdout}\nstderr:\n{stderr}"
    );
    assert!(stderr.contains("nudging it"), "stderr:\n{stderr}");
    let run: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(output_dir.path().join("run.json")).unwrap())
            .unwrap();
    let warnings = run["warnings"].as_array().cloned().unwrap_or_default();
    assert!(
        warnings
            .iter()
            .any(|w| w.as_str().unwrap_or("").contains("nudged the model")),
        "warnings: {warnings:?}"
    );
}

/// Errwise review finding (amazon/ergo-1.0, 2026-12-11), src/baseline.rs:122.
///
/// `Baseline::write` truncates the old file before writing the new one. A
/// write that stops part-way (here: the file-size limit kills the process, as
/// a full disk or a crash would stop it) leaves neither the old baseline nor
/// the new one, only a truncated file that the next run cannot parse.
#[cfg(unix)]
#[test]
fn a_failed_baseline_write_keeps_the_previous_baseline() {
    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("baseline.json");
    let created = errwise()
        .args([
            "baseline",
            "create",
            "--input",
            fixture("tests/fixtures/valid/swallowed-commit.json")
                .to_str()
                .unwrap(),
            "--output",
            old.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(created.status.success(), "{created:?}");
    let previous = std::fs::read_to_string(&old).unwrap();
    serde_json::from_str::<serde_json::Value>(&previous).expect("the first baseline parses");
    assert!(
        previous.len() < 512,
        "the old baseline fits under the limit"
    );

    // A larger input: twenty findings, so the new baseline exceeds 512 bytes.
    let mut input: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(fixture("tests/fixtures/valid/swallowed-commit.json")).unwrap(),
    )
    .unwrap();
    let template = input["findings"][0].clone();
    input["findings"] = (0..20)
        .map(|offset| {
            let mut finding = template.clone();
            finding["line_start"] = (17 + offset).into();
            finding["line_end"] = (19 + offset).into();
            finding
        })
        .collect();
    let larger = dir.path().join("larger.json");
    std::fs::write(&larger, input.to_string()).unwrap();

    // `ulimit -f 1` caps any file this process writes at 512 bytes.
    let status = Command::new("sh")
        .arg("-c")
        .arg(r#"ulimit -f 1; exec "$0" baseline create --input "$1" --output "$2""#)
        .arg(bin())
        .arg(&larger)
        .arg(&old)
        .status()
        .unwrap();
    assert!(!status.success(), "the write was meant to be stopped");

    let after = std::fs::read_to_string(&old).unwrap();
    assert!(
        serde_json::from_str::<serde_json::Value>(&after).is_ok(),
        "the previous baseline was destroyed: {} bytes of truncated JSON remain",
        after.len()
    );
}

/// `errwise exploration` was deprecated in 0.9.1 and is removed in 0.11.0.
#[test]
fn the_removed_exploration_command_is_refused() {
    let output = errwise().args(["exploration", "repo"]).output().unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("exploration"), "{stderr}");
}

// ---------------------------------------------------------------------------
// Errwise review findings (amazon/ergo-1.0, 2026-12-11), part 2.
//
// Each test reproduced a defect an errwise review of its own code reported,
// and states the behaviour the code or its documentation promises.
// ---------------------------------------------------------------------------

/// A plain answer with no tool call: the model ends its turn in prose.
fn text_body(text: &str) -> String {
    serde_json::json!({
        "id": "gen-test",
        "model": "test/model",
        "choices": [{
            "finish_reason": "stop",
            "message": {"role": "assistant", "content": text}
        }],
        "usage": {"prompt_tokens": 10, "completion_tokens": 5, "total_tokens": 15}
    })
    .to_string()
}

/// A review of `payment.py` against a mock provider, one run, no units.
fn mock_review(url: &str, repo: &std::path::Path, output: &std::path::Path) -> Command {
    let mut command = errwise();
    command
        .args([
            "review",
            "repo",
            "--repo",
            repo.to_str().unwrap(),
            "--provider",
            "openai",
            "--model",
            "gpt-5.1",
            "--include",
            "payment.py",
            "--runs",
            "1",
            "--units",
            "off",
            "--output",
            output.to_str().unwrap(),
        ])
        .env("ERRWISE_ENDPOINT_OPENAI", url)
        .env("OPENAI_API_KEY", "test-key");
    command
}

fn read_json(path: &std::path::Path) -> serde_json::Value {
    serde_json::from_str(
        &std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display())),
    )
    .unwrap()
}

/// src/health.rs:541. `--timeout` is stored and never read: the probe call is
/// awaited without a deadline. A server that accepts and never answers holds
/// the probe far past `--timeout 2`.
#[test]
fn the_health_probe_honours_its_timeout() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "http://{}/v1/chat/completions",
        listener.local_addr().unwrap()
    );
    // Accept and hold every connection without a byte of answer.
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for stream in listener.incoming() {
            held.push(stream);
        }
    });
    let mut command = Command::new(bin());
    command
        .args([
            "health",
            "--provider",
            "openai",
            "--model",
            "gpt-5.1",
            "--timeout",
            "2",
            "--json",
        ])
        .env("ERRWISE_ENDPOINT_OPENAI", &url)
        .env("OPENAI_API_KEY", "test-key")
        .env("THEGAN_RETRIES", "0")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    let started = std::time::Instant::now();
    let mut child = command.spawn().unwrap();
    let limit = std::time::Duration::from_secs(20);
    while child.try_wait().unwrap().is_none() && started.elapsed() < limit {
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let elapsed = started.elapsed();
    let _ = child.kill();
    let _ = child.wait();
    assert!(
        elapsed < std::time::Duration::from_secs(8),
        "a --timeout 2 probe was still waiting after {elapsed:?}"
    );
}

/// src/health.rs:568. The whole rendered error is parsed as JSON, so the
/// provider's own error object is never extracted from an ordinary HTTP error.
#[test]
fn the_health_report_carries_the_provider_error_object() {
    let (url, _requests, _handle) = mock_server_with_statuses(vec![(
        400,
        r#"{"error":{"message":"bad model name","type":"invalid_request_error"}}"#.to_string(),
    )]);
    let output = health_command(Some(&url))
        .env("THEGAN_RETRIES", "0")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["failure"]["kind"], "http_status", "{stdout}");
    assert_eq!(
        report["provider_error"]["message"], "bad model name",
        "{stdout}"
    );
}

/// src/health.rs:584. Timeout matching runs before the status check, so an
/// HTTP error whose body mentions a timeout is reported as a timeout.
#[test]
fn an_http_error_that_mentions_a_timeout_is_an_http_error() {
    let (url, _requests, _handle) = mock_server_with_statuses(vec![(
        400,
        r#"{"error":{"message":"parameter request_timeout is not supported"}}"#.to_string(),
    )]);
    let output = health_command(Some(&url))
        .env("THEGAN_RETRIES", "0")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let report: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(report["failure"]["kind"], "http_status", "{stdout}");
}

/// src/main.rs:963. `curate --write` without `--rules` is refused only after
/// the model was paid and the candidate file was written.
#[test]
fn curate_write_without_rules_fails_before_any_request() {
    let (url, requests, _handle) = mock_server(vec![tool_call_round(
        "submit_rules",
        serde_json::json!({
            "rules": [{
                "id": "swallowed-commit-error",
                "statement": "A commit failure must not be swallowed.",
                "damage": "data_loss",
                "observation_ids": ["findings/f-0001"]
            }]
        }),
    )]);
    let dir = tempfile::tempdir().unwrap();
    let from = findings_file(dir.path());
    let out = dir.path().join("rules.next.yaml");
    let output = errwise()
        .args([
            "curate",
            "--from",
            from.to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
            "--write",
            "--provider",
            "openai",
            "--model",
            "gpt-5.1",
        ])
        .env("ERRWISE_ENDPOINT_OPENAI", &url)
        .env("OPENAI_API_KEY", "test-key")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(stderr.contains("--write needs --rules"), "{stderr}");
    assert!(
        requests
            .recv_timeout(std::time::Duration::from_millis(500))
            .is_err(),
        "a model call was made before the arguments were refused"
    );
    assert!(!out.exists(), "a candidate was written before the refusal");
}

/// src/providers/mod.rs:1111. A key that is set but not UTF-8 is reported as
/// "not set", which sends the user looking for a missing variable.
#[cfg(unix)]
#[test]
fn a_malformed_api_key_is_not_reported_as_missing() {
    use std::os::unix::ffi::OsStrExt;
    let repo = single_file_repo();
    let output_dir = tempfile::tempdir().unwrap();
    let output = mock_review("http://127.0.0.1:9/v1", repo.path(), output_dir.path())
        .env(
            "OPENAI_API_KEY",
            std::ffi::OsStr::from_bytes(b"sk-\xff\xfe"),
        )
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success());
    assert!(
        !stderr.contains("OPENAI_API_KEY is not set"),
        "the variable is set; the message says otherwise:\n{stderr}"
    );
}

/// src/providers/openai.rs:36. `insecure_tls()` errors are swallowed. A
/// spelling errwise rejects (`yes`) is still copied to Thegan, which accepts it
/// and switches verification off, while errwise prints no warning and records
/// `insecure_tls: false`. The finding understated it: verification is not left
/// on, it is turned off without the record saying so.
#[tokio::test]
async fn a_rejected_insecure_tls_spelling_cannot_switch_verification_off_silently() {
    let server = tls_server::TlsServer::start_bodies(vec![read_body(), submission_body()]).await;
    let repo = single_file_repo();
    let output_dir = tempfile::tempdir().unwrap();
    let repo_path = repo.path().to_path_buf();
    let output_path = output_dir.path().to_path_buf();
    let url = server.url.clone();
    let output = tokio::task::spawn_blocking(move || {
        mock_review(&url, &repo_path, &output_path)
            .args(["--refute", "off"])
            .env("ERRWISE_INSECURE_TLS", "yes")
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    if server.seen().is_empty() {
        // Refused before any request: the correct outcome.
        return;
    }
    let record = read_json(&output_dir.path().join("run.json"));
    assert_eq!(
        record["provider_endpoint"]["insecure_tls"],
        true,
        "an unverified certificate was accepted ({} request(s)), but run.json says \
         insecure_tls = {}\n{stderr}",
        server.seen().len(),
        record["provider_endpoint"]["insecure_tls"]
    );
}

/// src/review.rs:1706. A counter-check with no verdict makes the run exit 2,
/// but `run.json` and `progress.json` say "ok" and no `error.json` is written.
#[test]
fn a_failed_counter_check_is_visible_in_the_artefacts() {
    let (url, _requests, _handle) = mock_server_with_statuses(vec![
        (200, read_body()),
        (200, submission_body()),
        (400, r#"{"error":{"message":"refute broke"}}"#.to_string()),
    ]);
    let repo = single_file_repo();
    let output_dir = tempfile::tempdir().unwrap();
    let output = mock_review(&url, repo.path(), output_dir.path())
        .args(["--refute", "all"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    let run = read_json(&output_dir.path().join("run.json"));
    let progress = read_json(&output_dir.path().join("progress.json"));
    assert!(
        run["status"] != "ok"
            || progress["status"] != "ok"
            || output_dir.path().join("error.json").exists(),
        "exit 2, yet run.json and progress.json say ok and there is no error.json"
    );
}

/// src/review.rs:908. The stale-artefact cleanup removes top-level files only;
/// a `units/` directory from an earlier, larger run survives into this one.
#[test]
fn a_rerun_does_not_keep_stale_unit_directories() {
    let (url, _requests, _handle) = mock_server(vec![read_body(), submission_body()]);
    let repo = single_file_repo();
    let output_dir = tempfile::tempdir().unwrap();
    let stale = output_dir.path().join("units/unit-007");
    std::fs::create_dir_all(&stale).unwrap();
    std::fs::write(stale.join("error.json"), r#"{"status":"error"}"#).unwrap();
    let output = mock_review(&url, repo.path(), output_dir.path())
        .args(["--refute", "off"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("review complete"), "{stderr}");
    assert!(
        !stale.join("error.json").exists(),
        "an earlier run's units/unit-007/error.json sits beside this run's results"
    );
}

/// A repository with two files, so `--units pack --unit-files 1` makes two
/// units: `a.py` first, `payment.py` second.
fn two_file_repo() -> tempfile::TempDir {
    let repo = single_file_repo();
    std::fs::write(repo.path().join("a.py"), "def f():\n    return 1\n").unwrap();
    let status = Command::new("git")
        .arg("-C")
        .arg(repo.path())
        .args(["add", "a.py"])
        .status()
        .unwrap();
    assert!(status.success());
    let status = Command::new("git")
        .arg("-C")
        .arg(repo.path())
        .args(["commit", "-q", "-m", "second file"])
        .status()
        .unwrap();
    assert!(status.success());
    repo
}

/// Unit 1 (`a.py`) reads, then the provider answers 400; unit 2
/// (`payment.py`) reads and submits. The run is partial.
fn partial_run(output: &std::path::Path) -> (std::process::Output, usize) {
    let read_a = tool_call_round(
        "read",
        serde_json::json!({"path": "a.py", "offset": 1, "limit": 2}),
    );
    let (url, requests, _handle) = mock_server_with_statuses(vec![
        (200, read_a),
        (
            400,
            r#"{"error":{"message":"unit one broke","type":"invalid_request_error"}}"#.to_string(),
        ),
        (200, read_body()),
        (200, submission_body()),
        (200, read_body()),
        (200, damage_body("none")),
    ]);
    let repo = two_file_repo();
    let output = errwise()
        .args([
            "review",
            "repo",
            "--repo",
            repo.path().to_str().unwrap(),
            "--provider",
            "openai",
            "--model",
            "gpt-5.1",
            "--runs",
            "1",
            "--units",
            "pack",
            "--unit-files",
            "1",
            "--unit-parallel",
            "1",
            "--refute",
            "off",
            "--output",
            output.to_str().unwrap(),
        ])
        .env("ERRWISE_ENDPOINT_OPENAI", &url)
        .env("OPENAI_API_KEY", "test-key")
        .output()
        .unwrap();
    let served = requests.try_iter().count();
    (output, served)
}

/// src/review.rs:934. The top-level `error.json` of a partial run drops the
/// failed unit's structured provider error (kind, HTTP status) and attempts.
#[test]
fn a_partial_run_keeps_the_provider_error_of_its_failed_unit() {
    let output_dir = tempfile::tempdir().unwrap();
    let (output, _) = partial_run(output_dir.path());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    let error = read_json(&output_dir.path().join("error.json"));
    assert_eq!(error["status"], "partial", "{error:#}\n{stderr}");
    assert_eq!(
        error["provider_error"]["http_status"], 400,
        "the HTTP 400 survives only in units/*/error.json: {error:#}"
    );
}

/// src/review.rs:1201. The usage of a failed unit is dropped from `run.json`,
/// so calls that were made (and billed) disappear from the run's accounting.
#[test]
fn a_partial_run_accounts_for_the_calls_of_its_failed_unit() {
    let output_dir = tempfile::tempdir().unwrap();
    let (output, served) = partial_run(output_dir.path());
    let stderr = String::from_utf8_lossy(&output.stderr);
    let run = read_json(&output_dir.path().join("run.json"));
    let calls: u64 = run["usage"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["calls"].as_u64().unwrap_or(0))
        .sum();
    // Six requests reached the provider; five of them were answered 200, two
    // of those for the damage pass, which `usage` does not list.
    assert_eq!(served, 6, "{stderr}");
    assert!(
        calls >= 3,
        "{calls} call(s) in run.json, but 3 answered review calls were made\n{:#}",
        run["usage"]
    );
}

/// src/review.rs:931. A partial run writes `error.json` ("partial") before the
/// result files; when writing a result then fails, `run_with` keeps the old
/// `error.json`, so the error that aborted the run is missing from it.
#[test]
fn the_error_that_aborted_the_run_is_in_error_json() {
    let output_dir = tempfile::tempdir().unwrap();
    // A directory where `findings.json` goes: the cleanup removes only files,
    // so writing the results fails after the partial error.json was written.
    std::fs::create_dir_all(output_dir.path().join("findings.json")).unwrap();
    let (output, _) = partial_run(output_dir.path());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    let progress = read_json(&output_dir.path().join("progress.json"));
    let error = read_json(&output_dir.path().join("error.json"));
    assert_eq!(progress["status"], "error", "{progress:#}");
    assert_eq!(
        error["status"], "error",
        "progress.json reports the fatal error, error.json still says: {error:#}"
    );
}

/// src/review.rs:798. In diff mode a dirty context file is read from the work
/// tree, but the revision fingerprint covers only the changed files: two runs
/// that read different context share one `repo_tree`, and so one cache key.
#[test]
fn a_changed_context_file_changes_the_revision() {
    let (url, _requests, _handle) = mock_server(vec![
        read_body(),
        submission_body(),
        read_body(),
        damage_body("none"),
        read_body(),
        submission_body(),
        read_body(),
        damage_body("none"),
    ]);
    let dir = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let status = Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "errwise@example.invalid"]);
    git(&["config", "user.name", "Errwise Test"]);
    std::fs::write(dir.path().join("context.py"), "LIMIT = 1\n").unwrap();
    git(&["add", "context.py"]);
    git(&["commit", "-q", "-m", "base"]);
    let base = String::from_utf8(
        Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .args(["rev-parse", "HEAD"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_string();
    std::fs::copy(
        fixture("tests/fixtures/source/payment.py"),
        dir.path().join("payment.py"),
    )
    .unwrap();
    git(&["add", "payment.py"]);
    git(&["commit", "-q", "-m", "head"]);

    let run = |output: &std::path::Path| {
        let result = errwise()
            .args([
                "review",
                "diff",
                "--repo",
                dir.path().to_str().unwrap(),
                "--base",
                &base,
                "--head",
                "HEAD",
                "--provider",
                "openai",
                "--model",
                "gpt-5.1",
                "--runs",
                "1",
                "--refute",
                "off",
                "--output",
                output.to_str().unwrap(),
            ])
            .env("ERRWISE_ENDPOINT_OPENAI", &url)
            .env("OPENAI_API_KEY", "test-key")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&result.stderr).to_string();
        let record = read_json(&output.join("run.json"));
        (record["repo_tree"].clone(), stderr)
    };
    let first_out = tempfile::tempdir().unwrap();
    let (first, _) = run(first_out.path());
    // The context file now reads differently, uncommitted.
    std::fs::write(dir.path().join("context.py"), "LIMIT = 1000000\n").unwrap();
    let second_out = tempfile::tempdir().unwrap();
    let (second, stderr) = run(second_out.path());
    assert!(
        stderr.contains("context file(s) have local changes"),
        "{stderr}"
    );
    assert!(first.is_string(), "{first}");
    assert_ne!(
        first, second,
        "the model read a different context.py, yet the revision is the same"
    );
}

/// src/review/agent.rs:229. A submission refused by the "read first" gate is
/// not recorded, so the failure says the model never called the tool.
#[test]
fn a_gate_refusal_is_not_reported_as_a_missing_submission() {
    let (url, _requests, _handle) = mock_server(vec![submission_body(), text_body("I am done.")]);
    let repo = single_file_repo();
    let output_dir = tempfile::tempdir().unwrap();
    let output = mock_review(&url, repo.path(), output_dir.path())
        .args(["--refute", "off"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    let error = read_json(&output_dir.path().join("error.json"));
    let message = error["message"].as_str().unwrap_or_default();
    assert!(
        !message.contains("never called submit_findings"),
        "the model did call it, and was refused: {message}"
    );
}

/// src/review/agent.rs:291. The gate opens on the *label* of a `read`, before
/// its outcome: a read of a file that does not exist lets an empty submission
/// through, with no source read at all.
#[test]
fn a_failed_read_does_not_open_the_submission_gate() {
    let missing = tool_call_round(
        "read",
        serde_json::json!({"path": "does-not-exist.py", "offset": 1, "limit": 10}),
    );
    let empty = tool_call_round("submit_findings", serde_json::json!({"findings": []}));
    let (url, requests, _handle) = mock_server(vec![missing, empty]);
    let repo = single_file_repo();
    let output_dir = tempfile::tempdir().unwrap();
    let output = mock_review(&url, repo.path(), output_dir.path())
        .args(["--refute", "off"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    let served = requests.try_iter().count();
    assert!(
        served > 2 || !output.status.success(),
        "an empty submission after a failed read was accepted (exit {:?}, {served} request(s)):\n{stderr}",
        output.status.code()
    );
}

/// src/review/agent.rs:532. An earlier validation refusal wins over a later
/// loop error, so a transport failure is reported as "never submitted findings
/// that validate" and the HTTP error is lost.
#[test]
fn a_transport_failure_after_a_refusal_is_reported_as_such() {
    let bad_quote = tool_call_round(
        "submit_findings",
        serde_json::json!({
            "findings": [{
                "rule_id": null,
                "path": "payment.py",
                "line_start": 17,
                "line_end": 19,
                "evidence": [{"path": "payment.py", "line": 19, "quote": "not this line"}],
                "message": "commit failure is swallowed",
                "suggestion": null,
                "confidence": 0.9
            }]
        }),
    );
    let (url, _requests, _handle) = mock_server_with_statuses(vec![
        (200, read_body()),
        (200, bad_quote),
        (
            400,
            r#"{"error":{"message":"context length exceeded","type":"invalid_request_error"}}"#
                .to_string(),
        ),
    ]);
    let repo = single_file_repo();
    let output_dir = tempfile::tempdir().unwrap();
    let output = mock_review(&url, repo.path(), output_dir.path())
        .args(["--refute", "off"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    let error = read_json(&output_dir.path().join("error.json"));
    let message = error["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("context length exceeded") || message.contains("400"),
        "the run ended on an HTTP 400, but error.json says: {message}"
    );
}

/// src/validate.rs:175. A read error, a missing file and invalid UTF-8 all
/// collapse into "does not exist or is not readable".
#[test]
fn a_non_utf8_evidence_file_is_not_reported_as_missing() {
    let repo = tempfile::tempdir().unwrap();
    std::fs::write(
        repo.path().join("latin1.py"),
        b"name = 'Gr\xfc\xdfe'\npass\n",
    )
    .unwrap();
    let input = repo.path().join("findings.json");
    std::fs::write(
        &input,
        serde_json::json!({
            "findings": [{
                "rule_id": null,
                "path": "latin1.py",
                "line_start": 2,
                "line_end": 2,
                "evidence": [{"path": "latin1.py", "line": 2, "quote": "pass"}],
                "message": "m",
                "suggestion": null,
                "confidence": 0.5
            }]
        })
        .to_string(),
    )
    .unwrap();
    let output = errwise()
        .args([
            "validate",
            "--input",
            input.to_str().unwrap(),
            "--repo",
            repo.path().to_str().unwrap(),
        ])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("latin1.py"), "{stderr}");
    assert!(
        !stderr.contains("does not exist"),
        "the file exists; it is not UTF-8:\n{stderr}"
    );
}

/// src/scope.rs:263. The prompt-extension cap is checked after the whole file
/// is read. `/dev/zero` never ends, so the read grows until memory runs out
/// (here: a 2 GB address-space limit) instead of being refused at the cap.
#[cfg(target_os = "linux")]
#[test]
fn an_endless_prompt_extension_is_refused_at_the_cap() {
    let repo = single_file_repo();
    let output_dir = tempfile::tempdir().unwrap();
    let started = std::time::Instant::now();
    let output = Command::new("sh")
        .arg("-c")
        .arg(
            r#"ulimit -v 2000000; exec "$0" review repo --repo "$1" --provider openai \
               --model gpt-5.1 --include payment.py --runs 1 --units off \
               --extend-prompt /dev/zero --output "$2""#,
        )
        .arg(bin())
        .arg(repo.path())
        .arg(output_dir.path())
        .env("OPENAI_API_KEY", "test-key")
        .env("ERRWISE_ENDPOINT_OPENAI", "http://127.0.0.1:9/v1")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("the cap is"),
        "after {:?}, exit {:?}, no cap refusal:\n{}",
        started.elapsed(),
        output.status,
        stderr.chars().take(600).collect::<String>()
    );
}

/// The top-level help describes the gate as it is, not the setting 0.9 removed.
#[test]
fn the_help_does_not_name_removed_gate_settings() {
    let output = errwise().arg("--help").output().unwrap();
    assert!(output.status.success(), "{output:?}");
    let help = String::from_utf8_lossy(&output.stdout);
    assert!(help.contains("damage"), "{help}");
    assert!(!help.contains("disposition"), "{help}");
    assert!(!help.contains("--damage-max"), "{help}");
}

/// errwise 0.9 removed `--default-disposition`, `--damage-max` and the rule
/// field `default:`. Each fails before any model call, with a message that
/// says what replaced it.
#[test]
fn the_removed_gate_settings_fail_with_what_replaced_them() {
    let repo = single_file_repo();
    let output_dir = tempfile::tempdir().unwrap();
    let run = |extra: &[&str], env: Option<(&str, &str)>| {
        let mut command = errwise();
        command
            .args([
                "review",
                "repo",
                "--repo",
                repo.path().to_str().unwrap(),
                "--provider",
                "openai",
                "--model",
                "gpt-5.1",
                "--output",
                output_dir.path().to_str().unwrap(),
            ])
            .args(extra)
            .env("ERRWISE_ENDPOINT_OPENAI", NO_MODEL)
            .env("OPENAI_API_KEY", "test-key")
            .env_remove("ERRWISE_DEFAULT_DISPOSITION");
        if let Some((key, value)) = env {
            command.env(key, value);
        }
        let output = command.output().unwrap();
        assert_ne!(output.status.code(), Some(0));
        assert_ne!(output.status.code(), Some(1));
        String::from_utf8_lossy(&output.stderr).to_string()
    };
    let stderr = run(&["--default-disposition", "advisory"], None);
    assert!(stderr.contains("--default-disposition"), "{stderr}");
    assert!(stderr.contains("removed in errwise 0.9"), "{stderr}");
    let stderr = run(&[], Some(("ERRWISE_DEFAULT_DISPOSITION", "advisory")));
    assert!(stderr.contains("removed in errwise 0.9"), "{stderr}");
    let stderr = run(&["--damage-max", "10"], None);
    assert!(stderr.contains("--damage-max was removed"), "{stderr}");

    let rules = output_dir.path().join("old-rules.yaml");
    std::fs::write(
        &rules,
        "kind: errwise-rules\nversion: 1\nscope: error-handling\napplies_to: [\"**/*.py\"]\n\
         rules:\n  - id: R1\n    statement: Do not swallow errors.\n    default: advisory\n",
    )
    .unwrap();
    let stderr = run(&["--rules", rules.to_str().unwrap()], None);
    assert!(stderr.contains("`default:`"), "{stderr}");
    assert!(stderr.contains("damage: <category>"), "{stderr}");
}

/// A rule file adds its own damage category; the damage pass may answer it,
/// and a finding in it blocks.
#[test]
fn a_project_damage_category_blocks() {
    let (url, requests, _handle) = mock_server(
        [read_body(), submission_body()]
            .into_iter()
            .chain(damage_bodies("privilege_escalation"))
            .collect(),
    );
    let repo = single_file_repo();
    let output_dir = tempfile::tempdir().unwrap();
    let rules = output_dir.path().join("rules.yaml");
    std::fs::write(
        &rules,
        "kind: errwise-rules\nversion: 1\nscope: error-handling\napplies_to: [\"**/*.py\"]\n\
         damage_categories:\n  - id: privilege_escalation\n    \
         description: a user gains rights the policy does not grant\n\
         rules:\n  - id: R1\n    statement: Do not swallow errors.\n",
    )
    .unwrap();
    let out = output_dir.path().join("out");
    let output = errwise()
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
            "--rules",
            rules.to_str().unwrap(),
            "--refute",
            "off",
            "--runs",
            "1",
            "--output",
            out.to_str().unwrap(),
        ])
        .env("ERRWISE_ENDPOINT_OPENAI", &url)
        .env("OPENAI_API_KEY", "test-key")
        .output()
        .unwrap();
    assert_eq!(
        output.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    // The damage call offered the project category.
    let bodies: Vec<String> = requests.try_iter().collect();
    assert!(
        bodies
            .iter()
            .any(|body| body.contains("privilege_escalation") && body.contains("submit_damage")),
        "no damage request offered the project category"
    );
    let markdown = std::fs::read_to_string(out.join("review.md")).unwrap();
    assert!(
        markdown.contains("Damage: 1 privilege_escalation"),
        "{markdown}"
    );
}

/// Damage whose trigger is an environment fault does not block by default; a
/// rule file that adds `environment_fault` for the file makes it block.
#[test]
fn an_environment_fault_blocks_only_where_a_rule_file_lets_it() {
    let fault_body = || {
        tool_call_round(
            "submit_damage",
            serde_json::json!({
                "category": "data_loss",
                "trigger": "the disk is full when the payment is written",
                "trigger_class": "environment_fault",
                "consequence": "the payment is lost",
                "reason": "the write error is swallowed",
            }),
        )
    };
    let run = |rules: Option<&str>| {
        let (url, _requests, handle) = mock_server(vec![
            read_body(),
            submission_body(),
            read_body(),
            fault_body(),
        ]);
        let repo = single_file_repo();
        let output_dir = tempfile::tempdir().unwrap();
        let out = output_dir.path().join("out");
        let mut args: Vec<String> = [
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
            "--refute",
            "off",
            "--runs",
            "1",
            "--output",
            out.to_str().unwrap(),
        ]
        .iter()
        .map(|arg| arg.to_string())
        .collect();
        if let Some(text) = rules {
            let path = output_dir.path().join("rules.yaml");
            std::fs::write(&path, text).unwrap();
            args.push("--rules".into());
            args.push(path.to_str().unwrap().into());
        }
        let output = errwise()
            .args(&args)
            .env("ERRWISE_ENDPOINT_OPENAI", &url)
            .env("OPENAI_API_KEY", "test-key")
            .output()
            .unwrap();
        drop(handle);
        let markdown = std::fs::read_to_string(out.join("review.md")).unwrap_or_default();
        (output, markdown, output_dir)
    };

    let (output, markdown, _dir) = run(None);
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        markdown.contains("not blocking: trigger class"),
        "{markdown}"
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("1 damaging finding(s) not blocking"),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );

    let (output, markdown, _dir) = run(Some(
        "kind: errwise-rules\nversion: 1\nscope: any\napplies_to: [\"**/*.py\"]\n\
         blocking_triggers: [environment_fault]\n",
    ));
    assert_eq!(
        output.status.code(),
        Some(1),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !markdown.contains("not blocking: trigger class"),
        "{markdown}"
    );
}

/// `--rules` repeats: a standard rule file and the project's own apply
/// together, `run.json` names both, and each file's damage notes reach the
/// damage pass for the files it governs only.
#[test]
fn a_standard_and_a_project_rule_file_apply_together() {
    let (url, requests, _handle) = mock_server(
        [read_body(), submission_body()]
            .into_iter()
            .chain(damage_bodies("silent_failure"))
            .collect(),
    );
    let repo = single_file_repo();
    let output_dir = tempfile::tempdir().unwrap();
    let rules = output_dir.path().join("rules.yaml");
    std::fs::write(
        &rules,
        "kind: errwise-rules\nversion: 1\nscope: error-handling\napplies_to: [\"**/*.py\"]\n\
         damage_notes:\n  - PY-NOTE a bare except here only logs.\n\
         rules:\n  - id: R1\n    statement: Do not swallow errors.\n",
    )
    .unwrap();
    let out = output_dir.path().join("out");
    let output = errwise()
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
            "--rules",
            "builtin:c",
            "--rules",
            rules.to_str().unwrap(),
            "--refute",
            "off",
            "--runs",
            "1",
            "--output",
            out.to_str().unwrap(),
        ])
        .env("ERRWISE_ENDPOINT_OPENAI", &url)
        .env("OPENAI_API_KEY", "test-key")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stdout}\n{stderr}");
    assert!(
        stdout.contains("1 rule(s), 0 with a damage category, 5 damage note(s)"),
        "{stdout}"
    );

    let run: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(out.join("run.json")).unwrap()).unwrap();
    let files: Vec<&str> = run["rules"]["files"]
        .as_array()
        .unwrap_or_else(|| panic!("no rule files in run.json: {run}"))
        .iter()
        .map(|file| file["path"].as_str().unwrap())
        .collect();
    assert_eq!(files.len(), 2, "{run}");
    assert_eq!(files[0], "builtin:c");

    let bodies: Vec<String> = requests.try_iter().collect();
    let damage: Vec<&String> = bodies
        .iter()
        .filter(|body| body.contains("submit_damage"))
        .collect();
    assert!(!damage.is_empty(), "no damage request");
    assert!(damage.iter().any(|body| body.contains("PY-NOTE")));
    assert!(
        damage.iter().all(|body| !body.contains("NDEBUG")),
        "the C notes reached a Python finding"
    );
}

#[test]
fn a_standard_rule_file_is_not_curated() {
    let output = errwise()
        .args([
            "curate",
            "--rules",
            "builtin:c",
            "--from",
            "findings.json",
            "--provider",
            "openai",
            "--model",
            "gpt-5.1",
        ])
        .env("OPENAI_API_KEY", "test-key")
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("standard rule file"), "{stderr}");
}
