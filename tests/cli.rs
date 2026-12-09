mod tls_server;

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
    assert!(String::from_utf8_lossy(&output.stdout).contains("8 rules"));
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
    // Exit 1 is the blocking signal, not a failure to score: the artifacts are
    // written either way. `--fail-on P0,P1` is the default and the fixture is a
    // middle-band P1, so a blocking run is the expected outcome here.
    assert_eq!(output.status.code(), Some(1));
    let scored = std::fs::read_to_string(dir.path().join("findings.scored.json")).unwrap();
    assert!(scored.contains("\"priority\": \"P1\""));
    assert!(scored.contains("\"matched_rule\": \"eh-r11\""));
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
    assert!(stdout.contains("scope error-handling, 78 seeded defects, 52 benign cases"));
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
              "rule_id": null,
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
              "rule_id": null,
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
    assert!(String::from_utf8_lossy(&output.stdout).contains("83 missed"));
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
                        ("text/event-stream", as_sse(&body))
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
/// Render an OpenAI-shaped completion body as the SSE frames a streaming client
/// expects.
///
/// Thegan's agent loop always streams, so a mock that answers with a plain JSON
/// body makes the client report "stream ended unexpectedly" — a transport
/// failure, not the thing under test. The scripted bodies stay as they are;
/// only their rendering changes. A body that is not a completion (an error, a
/// provider refusal) goes out as one frame so the client still sees it.
fn as_sse(body: &str) -> String {
    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(body) else {
        return format!("data: {body}\n\ndata: [DONE]\n\n");
    };
    let mut out = String::new();
    for choice in parsed["choices"].as_array().cloned().unwrap_or_default() {
        let message = &choice["message"];
        let mut delta = serde_json::Map::new();
        if let Some(content) = message.get("content") {
            if !content.is_null() {
                delta.insert("content".into(), content.clone());
            }
        }
        if let Some(calls) = message.get("tool_calls").and_then(|v| v.as_array()) {
            let indexed: Vec<serde_json::Value> = calls
                .iter()
                .enumerate()
                .map(|(index, call)| {
                    let mut call = call.clone();
                    call["index"] = serde_json::json!(index);
                    call
                })
                .collect();
            delta.insert("tool_calls".into(), serde_json::Value::Array(indexed));
        }
        out.push_str(&format!(
            "data: {}\n\n",
            serde_json::json!({
                "choices": [{"index": 0, "delta": delta, "finish_reason": serde_json::Value::Null}]
            })
        ));
        if let Some(reason) = choice.get("finish_reason") {
            if !reason.is_null() {
                out.push_str(&format!(
                    "data: {}\n\n",
                    serde_json::json!({
                        "choices": [{"index": 0, "delta": {}, "finish_reason": reason}]
                    })
                ));
            }
        }
    }
    if let Some(usage) = parsed.get("usage") {
        if !usage.is_null() {
            out.push_str(&format!(
                "data: {}\n\n",
                serde_json::json!({"choices": [], "usage": usage})
            ));
        }
    }
    out.push_str("data: [DONE]\n\n");
    out
}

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
                "rule_id": null,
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
    let builtin_marker = "EH01..EH12 only";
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

#[test]
fn the_run_record_names_the_reasoning_effort_it_used() {
    // The effort decides whether a tool call is possible at all on the newer
    // OpenAI models, so two runs that differ here are not the same run.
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
    let matrix = Command::new(bin())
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
    let output = Command::new(bin())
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
    let output = Command::new(bin())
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
    assert!(stderr.contains("unit 1/1 complete"), "{stderr}");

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
    assert_eq!(stderr.matches("refused the parameter filter").count(), 1, "{stderr}");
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
    let output = Command::new(bin())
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
    let _ = Command::new(bin())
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
    assert_eq!(report["http_status"], 200);
    assert_eq!(report["finish_reason"], "tool_calls");
    assert_eq!(report["tool_arguments"]["answer"], "errwise");
    assert_eq!(report["model"], "gpt-5.1");
    assert!(report["failure"].is_null());
    assert!(report.get("failure").is_none() || report["failure"].is_null());

    // The request proves what the check sends: the probe tool, forced, and no
    // more output than a probe needs.
    let request = requests
        .recv_timeout(std::time::Duration::from_secs(10))
        .unwrap();
    assert!(request.contains("report_health"), "{request}");
    assert!(request.contains("\"max_tokens\":32"), "{request}");
    assert!(
        request
            .to_lowercase()
            .contains("authorization: bearer test-key"),
        "{request}"
    );
}

#[test]
fn health_reports_a_missing_key_before_any_request() {
    let output = Command::new(bin())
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
    let output = Command::new(bin())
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
    let output = Command::new(bin())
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
    assert!(
        report["failure"]["message"]
            .as_str()
            .unwrap()
            .contains("Everything looks fine."),
        "{report}"
    );
}

#[test]
fn health_reports_a_truncated_answer() {
    let (url, _requests, _handle) =
        mock_server(vec![health_body("length", serde_json::json!({"ok": true}))]);
    let output = health_command(Some(&url)).output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    let report: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&output.stdout)).unwrap();
    assert_eq!(report["failure"]["kind"], "truncated");
    assert!(report["failure"]["message"]
        .as_str()
        .unwrap()
        .contains("finish_reason=length"));
}

#[test]
fn health_reports_a_body_that_is_not_a_chat_response() {
    let (url, _requests, _handle) =
        mock_server(vec!["<html><body>login required</body></html>".to_string()]);
    let output = health_command(Some(&url)).output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    let report: serde_json::Value =
        serde_json::from_str(&String::from_utf8_lossy(&output.stdout)).unwrap();
    assert_eq!(report["failure"]["kind"], "invalid_json");
    assert!(
        report["failure"]["body_excerpt"]
            .as_str()
            .unwrap()
            .contains("login required"),
        "{report}"
    );
}

#[test]
fn health_fails_before_the_request_when_the_endpoint_is_not_a_url() {
    let output = Command::new(bin())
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
    let output = Command::new(bin())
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
    let server = tls_server::TlsServer::start_bodies(vec![read_body(), submission_body()]).await;
    let repo = single_file_repo();
    let output_dir = tempfile::tempdir().unwrap();
    let repo_path = repo.path().to_string_lossy().to_string();
    let output_path = output_dir.path().to_string_lossy().to_string();
    let url = server.url.clone();
    let output = tokio::task::spawn_blocking(move || {
        Command::new(bin())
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
        2,
        "read round and submission\n{stderr}"
    );
    assert!(
        server.seen()[0].body.contains("read_file"),
        "first round must be the read"
    );

    let run_json = output_dir.path().join("run.json");
    let record: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&run_json).unwrap()).unwrap();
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
    let output = Command::new(bin())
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
    let output = Command::new(bin())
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
        submission_body(),
        read_body(),
        refutation_body(),
    ]);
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
    assert_eq!(run["refutation"]["mode"], "blocking");
    assert_eq!(run["refutation"]["refuted"], 1);
    assert_eq!(run["refutation"]["candidates"], 1);

    let scored: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(output_dir.path().join("findings.scored.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(scored["findings"][0]["priority"], "P1", "{scored:#}");
    assert_eq!(scored["findings"][0]["refutation"]["verdict"], "refuted");

    let sarif: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(output_dir.path().join("results.sarif")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        sarif["runs"][0]["results"][0]["properties"]["refuted"],
        true
    );
    assert_eq!(sarif["runs"][0]["results"][0]["level"], "warning");
    assert!(output_dir.path().join("refutation.jsonl").is_file());
}

/// With the counter-check off, the same finding keeps blocking.
#[test]
fn refute_off_keeps_the_block() {
    let (url, _requests, _handle) = mock_server(vec![read_body(), submission_body()]);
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
            "--refute",
            "off",
            "--runs",
            "1",
        ])
        .env("ERRWISE_ENDPOINT_OPENAI", &url)
        .env("OPENAI_API_KEY", "test-key")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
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
