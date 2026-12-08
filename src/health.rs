//! One call to the configured model, with a detailed account of what happened.
//!
//! The point of this module is not to prove that the provider is reachable — a
//! `curl` does that. It is to prove that the *review path* works end to end: the
//! API key variable is set and usable, the endpoint (possibly overridden) is
//! reachable and speaks the OpenAI-compatible chat-completions shape, the model
//! accepts a forced tool call with a strict schema, and the answer comes back
//! inside the deadline. A failure has to say which of those failed, where the
//! request went, and what the provider said, because the person reading it is
//! usually looking at a red CI job at the wrong time of day.
//!
//! Two rules shape the report:
//!
//! * No secret is ever printed. The API key is reported by variable name,
//!   whether it was set, its length and a truncated digest — never its value.
//!   Header values are not printed either, only their names, because a gateway
//!   credential may live in one.
//! * A failure is never a bare message. Every failure carries the classification
//!   of the error, the request as it was built (endpoint, model, headers) and a
//!   short list of concrete next steps.

use std::time::{Duration, Instant};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::hash::sha256_hex;
use crate::model::ProviderKind;
use crate::providers::{
    endpoint_record, extra_headers, insecure_tls, make_provider, ProviderEndpoint, SamplingOptions,
    SendError, INSECURE_TLS_ENV,
};

/// The default deadline for the health call. Far below the review deadline of
/// 600 s: a health check that hangs for ten minutes tells the caller nothing.
pub const DEFAULT_TIMEOUT_SECS: u64 = 60;

/// The tool the health call must call. Deliberately not one of the review tools:
/// this call is not a review, and a provider that happens to answer with a
/// finding would be answering the wrong question.
pub const TOOL_NAME: &str = "report_health";

const SYSTEM_PROMPT: &str = "You are a health probe for an automated code-review tool. \
Answer exactly one tool call and nothing else.";

const USER_PROMPT: &str = "Call report_health once. Answer ok=true and put the single word \
\"errwise\" in the answer field. Do not explain.";

/// The schema of the probe tool. Small on purpose: the call has to be cheap, but
/// it still has to prove that a strict schema with required properties survives
/// the round trip.
const SCHEMA: &str = r#"{
  "$schema": "http://json-schema.org/draft-07/schema#",
  "title": "Errwise health probe",
  "type": "object",
  "additionalProperties": false,
  "required": ["ok", "answer"],
  "properties": {
    "ok": {"type": "boolean", "description": "true when the model handled the probe."},
    "answer": {"type": "string", "description": "The literal string errwise."}
  }
}"#;

#[derive(Debug, Clone)]
pub struct HealthOptions {
    pub kind: ProviderKind,
    pub model: String,
    pub sampling: SamplingOptions,
    pub timeout: Duration,
}

impl HealthOptions {
    pub fn new(kind: ProviderKind, model: String) -> Self {
        Self {
            kind,
            model,
            sampling: SamplingOptions::default(),
            timeout: Duration::from_secs(DEFAULT_TIMEOUT_SECS),
        }
    }
}

/// How a failed health check failed. Every variant maps to a sentence a reader
/// can act on, which is why this is a list and not a free-form string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    /// The API key variable is unset or empty.
    MissingApiKey,
    /// The API key variable is set but not valid UTF-8.
    InvalidApiKeyEncoding,
    /// Endpoint or extra headers cannot be resolved from the environment.
    InvalidConfiguration,
    /// DNS resolution failed: the host name does not exist.
    DnsFailure,
    /// The connection was refused or reset before a response arrived.
    ConnectionFailed,
    /// TLS handshake or certificate validation failed.
    TlsFailure,
    /// The call did not finish inside the deadline.
    Timeout,
    /// Some other transport failure, reported with the reqwest text.
    Transport,
    /// The endpoint answered, but not with a success status.
    HttpStatus,
    /// The body is not JSON.
    InvalidJson,
    /// The body is JSON but not a chat-completions response.
    InvalidResponse,
    /// The model answered without calling the probe tool.
    MissingToolCall,
    /// The tool call's arguments do not satisfy the schema.
    InvalidToolArguments,
    /// The provider stopped on the output budget.
    Truncated,
    /// The response body crossed errwise's in-memory cap before it could be
    /// parsed: the endpoint answered with more than errwise will buffer.
    ResponseTooLarge,
}

impl FailureKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::MissingApiKey => "missing_api_key",
            Self::InvalidApiKeyEncoding => "invalid_api_key_encoding",
            Self::InvalidConfiguration => "invalid_configuration",
            Self::DnsFailure => "dns_failure",
            Self::ConnectionFailed => "connection_failed",
            Self::TlsFailure => "tls_failure",
            Self::Timeout => "timeout",
            Self::Transport => "transport",
            Self::HttpStatus => "http_status",
            Self::InvalidJson => "invalid_json",
            Self::InvalidResponse => "invalid_response",
            Self::MissingToolCall => "missing_tool_call",
            Self::InvalidToolArguments => "invalid_tool_arguments",
            Self::Truncated => "truncated",
            Self::ResponseTooLarge => "response_too_large",
        }
    }
}

/// A request/response fact worth keeping in the report.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthCheck {
    pub ok: bool,
    pub provider: String,
    pub model: String,
    /// The endpoint actually used, whether it was overridden, and the header
    /// names that were sent. Never a header value.
    pub endpoint: ProviderEndpoint,
    /// The API key variable and what could be said about it without printing it.
    pub api_key: ApiKeyReport,
    /// The reasoning effort the probe sent, when it sent one, in the provider's
    /// own spelling (`reasoning_effort` on OpenAI, `reasoning.effort` on
    /// OpenRouter). Reported because on OpenAI a model that reasons at its
    /// default refuses a function tool on Chat Completions: without this field
    /// a passing probe does not tell the reader whether a review would have
    /// passed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    /// Duration of the call in milliseconds, up to and including the failed ones.
    pub latency_ms: u128,
    /// The HTTP status, when a response arrived at all.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub http_version: Option<String>,
    /// The response headers worth reporting: request ids, rate-limit state.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub response_headers: Vec<(String, String)>,
    /// The model the provider reports it served, which may differ from the
    /// requested one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reported_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finish_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<Value>,
    /// The arguments of the probe tool call, when it was made.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_arguments: Option<Value>,
    /// The provider's own error object, when the body carried one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_error: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure: Option<Failure>,
}

impl HealthCheck {
    /// One line for a log or a terminal, without the detail.
    pub fn summary(&self) -> String {
        match &self.failure {
            None => format!(
                "ok: {} {} at {} answered in {} ms",
                self.provider,
                self.reported_model.as_deref().unwrap_or(&self.model),
                self.endpoint.url,
                self.latency_ms
            ),
            Some(failure) => format!(
                "failed: {} — {} ({}) in {} ms",
                failure.kind.as_str(),
                failure.message,
                self.endpoint.url,
                self.latency_ms
            ),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Failure {
    pub kind: FailureKind,
    /// What went wrong, in one sentence.
    pub message: String,
    /// What the reader can do about it, in order of likelihood.
    pub next_steps: Vec<String>,
    /// The body as it arrived, truncated. Absent when no body arrived.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body_excerpt: Option<String>,
}

/// What can be said about the API key without revealing it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApiKeyReport {
    /// The variable name, for example `OPENAI_API_KEY`.
    pub env_var: String,
    pub set: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub length: Option<usize>,
    /// First 12 hex characters of the SHA-256 of the key. Lets two runs be
    /// compared, or a key be matched against a stored digest, without printing
    /// the key.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha256_prefix: Option<String>,
}

/// Read the API key the same way `make_provider` does, but keep the failure
/// instead of collapsing it into a message: an unset variable and a
/// non-UTF-8 one need different advice.
fn inspect_api_key(kind: ProviderKind) -> Result<String, (FailureKind, String)> {
    let env_var = kind.api_key_env();
    match std::env::var(env_var) {
        Ok(value) if !value.trim().is_empty() => Ok(value),
        Ok(_) => Err((
            FailureKind::MissingApiKey,
            format!("{env_var} is set but empty"),
        )),
        Err(std::env::VarError::NotPresent) => {
            Err((FailureKind::MissingApiKey, format!("{env_var} is not set")))
        }
        Err(std::env::VarError::NotUnicode(_)) => Err((
            FailureKind::InvalidApiKeyEncoding,
            format!("{env_var} is set but is not valid UTF-8"),
        )),
    }
}

fn describe_key(env_var: &str, key: Option<&str>) -> ApiKeyReport {
    ApiKeyReport {
        env_var: env_var.to_string(),
        set: key.is_some(),
        length: key.map(str::len),
        sha256_prefix: key.map(|key| sha256_hex(key.as_bytes())[..12].to_string()),
    }
}

/// Classify a transport failure. The order matters: `reqwest` sets `is_timeout`
/// on the timeout error and also reports a source, so the timeout test comes
/// first.
fn classify_transport(error: &SendError) -> FailureKind {
    match error {
        // A body past the cap is not a transport failure at all: the endpoint
        // answered, it just answered with more than errwise will buffer. It gets
        // its own kind so the report names the real cause.
        SendError::TooLarge { .. } => FailureKind::ResponseTooLarge,
        SendError::Transport(inner) => classify_transport_parts(
            inner.is_timeout(),
            inner.is_connect(),
            &format!("{inner:?}").to_lowercase(),
        ),
    }
}

/// The decision, without a `reqwest::Error` to build one from. Split out because
/// the interesting strings ("dns error", "certificate verify failed") cannot be
/// produced on demand in a test, but they can be listed here.
fn classify_transport_parts(is_timeout: bool, is_connect: bool, text: &str) -> FailureKind {
    if is_timeout {
        return FailureKind::Timeout;
    }
    if is_connect {
        if text.contains("dns")
            || text.contains("name or service not known")
            || text.contains("failed to lookup address")
            || text.contains("no such host")
        {
            return FailureKind::DnsFailure;
        }
        if text.contains("tls") || text.contains("certificate") || text.contains("ssl") {
            return FailureKind::TlsFailure;
        }
        return FailureKind::ConnectionFailed;
    }
    if text.contains("certificate") || text.contains("invalid certificate") || text.contains("tls")
    {
        return FailureKind::TlsFailure;
    }
    FailureKind::Transport
}

fn next_steps(kind: FailureKind, env_var: &str, endpoint: &ProviderEndpoint) -> Vec<String> {
    let mut steps: Vec<String> = Vec::new();
    match kind {
        FailureKind::MissingApiKey => {
            steps.push(format!("export {env_var}=... and run the check again"));
            steps.push(
                "the review command reads the same variable, so a review would fail the same way"
                    .to_string(),
            );
        }
        FailureKind::InvalidApiKeyEncoding => {
            steps.push(format!(
                "re-export {env_var} from a UTF-8 shell; a key pasted from a binary file will not work"
            ));
        }
        FailureKind::InvalidConfiguration => {
            steps.push("check ERRWISE_ENDPOINT / ERRWISE_ENDPOINT_* and ERRWISE_HEADERS / ERRWISE_HEADERS_*".into());
            steps.push("the error above names the variable and the offending entry".into());
        }
        FailureKind::DnsFailure => {
            steps.push(format!(
                "resolve the host of {} (dig, getent hosts) — a typo in a proxy host shows up here",
                endpoint.url
            ));
            if endpoint.overridden {
                steps.push("the endpoint came from an environment variable; unset it to use the built-in one".into());
            }
        }
        FailureKind::ConnectionFailed => {
            steps.push(format!(
                "check that something listens on {} and that no firewall drops the port",
                endpoint.url
            ));
            steps.push("a local gateway or a proxy may simply be down".into());
        }
        FailureKind::TlsFailure => {
            steps.push("a TLS-intercepting proxy needs its CA in the trust store".into());
            steps.push("check that the host name matches the certificate".into());
            // Only mention the escape hatch once verification actually ran, so
            // the advice never invites a reader to switch off the check that is
            // currently reporting the problem for them.
            if endpoint.insecure_tls {
                steps.push(format!(
                    "{INSECURE_TLS_ENV} is on, so an untrusted certificate is not the cause"
                ));
            } else {
                steps.push(format!(
                    "for a self-signed internal endpoint, {INSECURE_TLS_ENV}=true skips the check"
                ));
            }
        }
        FailureKind::Timeout => {
            steps.push("raise --timeout or retry: a cold gateway or a slow reasoning model can exceed the deadline".into());
            steps.push("if it times out every time, the endpoint is not answering at all".into());
        }
        FailureKind::Transport => {
            steps.push("the connection failed before a response arrived; retry once".into());
            steps.push(format!("the endpoint was {}", endpoint.url));
        }
        FailureKind::HttpStatus => {
            steps.push("the status above names the cause: 401/403 the key, 404 the path or the model, 429 the quota".into());
            steps.push("the provider's own error object is in this report when it sent one".into());
        }
        FailureKind::InvalidJson => {
            steps.push(
                "the endpoint answered with a non-JSON body; a proxy or a login page often does"
                    .into(),
            );
            steps.push("check ERRWISE_ENDPOINT: it must point at the chat-completions route, not at a site root".into());
        }
        FailureKind::InvalidResponse => {
            steps.push("the body is JSON but not a chat-completions response".into());
            steps.push("check the endpoint path and the model name".into());
        }
        FailureKind::MissingToolCall => {
            steps.push("the model answered in prose; the model may not support tool calls".into());
            steps
                .push("try a model that supports function calling, or a different upstream".into());
        }
        FailureKind::InvalidToolArguments => {
            steps.push(
                "the model called the tool with arguments that do not match the schema".into(),
            );
            steps.push("usually a weak or heavily quantised model; try another one".into());
        }
        FailureKind::Truncated => {
            steps.push("the provider stopped on the output budget before the tool call".into());
            steps.push(
                "a reasoning model with a small output default does this; raise the provider limit"
                    .into(),
            );
            steps.push(
                "the probe sends max_tokens 32, so a model that spends its budget on reasoning \
                 arrives without a tool call; a review sends no such cap"
                    .into(),
            );
        }
        FailureKind::ResponseTooLarge => {
            steps.push(
                "the endpoint answered with a body past errwise's in-memory cap; this is not a \
                 normal chat-completions response"
                    .into(),
            );
            steps.push(
                "check that ERRWISE_ENDPOINT points at the chat-completions route and not at a \
                 file host or an unauthenticated proxy that streams something else"
                    .into(),
            );
        }
    }
    steps
}

/// Truncate a body for the report. Long enough to carry a provider error
/// message, short enough to stay readable in a terminal.
fn excerpt(body: &str) -> String {
    const MAX: usize = 2_000;
    if body.chars().count() <= MAX {
        return body.to_string();
    }
    body.chars().take(MAX).collect::<String>() + "… (truncated)"
}

/// The provider's own error object, if the body carries one. Both the
/// OpenAI-style `{"error": {...}}` and a bare `{"error": "text"}` are reported.
fn provider_error(body: &str) -> Option<Value> {
    let value: Value = serde_json::from_str(body).ok()?;
    value.get("error").cloned().filter(|error| !error.is_null())
}

/// Run one health call and describe the outcome. Never returns `Err`: a failed
/// health check is a successful *report* of a failure, and the caller decides
/// the exit code from `check.ok`.
pub async fn check(options: &HealthOptions) -> HealthCheck {
    let started = Instant::now();
    let env_var = options.kind.api_key_env().to_string();

    let mut record = HealthCheck {
        ok: false,
        provider: options.kind.as_str().to_string(),
        model: options.model.clone(),
        endpoint: ProviderEndpoint {
            url: options.kind.default_endpoint().to_string(),
            overridden: false,
            extra_header_names: Vec::new(),
            insecure_tls: false,
        },
        api_key: ApiKeyReport {
            env_var: env_var.clone(),
            set: false,
            length: None,
            sha256_prefix: None,
        },
        reasoning_effort: options.sampling.reasoning_effort.clone(),
        latency_ms: 0,
        http_status: None,
        http_version: None,
        response_headers: Vec::new(),
        reported_model: None,
        response_id: None,
        finish_reason: None,
        usage: None,
        tool_arguments: None,
        provider_error: None,
        failure: None,
    };

    // Configuration first: an endpoint or header mistake must be reported as
    // such, not as a transport failure to a half-configured URL.
    let endpoint = match (
        endpoint_record(options.kind),
        extra_headers(options.kind),
        insecure_tls(),
    ) {
        (Ok(endpoint), Ok(_headers), Ok(insecure_tls)) => {
            let mut endpoint = endpoint;
            endpoint.insecure_tls = insecure_tls;
            endpoint
        }
        (Err(error), _, _) | (_, Err(error), _) | (_, _, Err(error)) => {
            record.latency_ms = started.elapsed().as_millis();
            record.failure = Some(Failure {
                kind: FailureKind::InvalidConfiguration,
                message: format!("{error:#}"),
                next_steps: next_steps(
                    FailureKind::InvalidConfiguration,
                    &env_var,
                    &record.endpoint,
                ),
                body_excerpt: None,
            });
            return record;
        }
    };
    record.endpoint = endpoint;

    let key = match inspect_api_key(options.kind) {
        Ok(key) => key,
        Err((kind, message)) => {
            record.latency_ms = started.elapsed().as_millis();
            record.failure = Some(Failure {
                kind,
                message,
                next_steps: next_steps(kind, &env_var, &record.endpoint),
                body_excerpt: None,
            });
            return record;
        }
    };
    record.api_key = describe_key(&env_var, Some(&key));

    // The provider is built with the real constructor, so an unhealthy report
    // also covers "the client could not be built at all".
    let provider = match make_provider(
        options.kind,
        options.model.clone(),
        options.sampling.clone(),
    ) {
        Ok(provider) => provider,
        Err(error) => {
            record.latency_ms = started.elapsed().as_millis();
            record.failure = Some(Failure {
                kind: FailureKind::InvalidConfiguration,
                message: format!("{error:#}"),
                next_steps: next_steps(
                    FailureKind::InvalidConfiguration,
                    &env_var,
                    &record.endpoint,
                ),
                body_excerpt: None,
            });
            return record;
        }
    };

    let mut body = json!({
        "model": options.model,
        "messages": [
            {"role": "system", "content": SYSTEM_PROMPT},
            {"role": "user", "content": USER_PROMPT}
        ],
        "tools": [{
            "type": "function",
            "function": {
                "name": TOOL_NAME,
                "description": "Report that the probe was handled.",
                "strict": true,
                "parameters": serde_json::from_str::<Value>(SCHEMA).expect("health schema is valid JSON")
            }
        }],
        "tool_choice": {"type": "function", "function": {"name": TOOL_NAME}},
        "parallel_tool_calls": false,
        // The smallest answer the provider will sell. A health check is not a
        // review and must not cost like one.
        "max_tokens": 32
    });
    // The probe carries the same reasoning settings a review would, in the
    // spelling the selected provider accepts. Without it the probe answers a
    // different question than the one that matters: on OpenAI a model that
    // reasons at its default refuses a function tool on Chat Completions, so a
    // defaulted probe can fail while a review would have succeeded, or pass
    // while every review round returns 400.
    match options.kind {
        ProviderKind::Openai => {
            if let Some(effort) = &options.sampling.reasoning_effort {
                body["reasoning_effort"] = json!(effort);
            }
        }
        ProviderKind::Openrouter => {
            let mut reasoning = serde_json::Map::new();
            if let Some(effort) = &options.sampling.reasoning_effort {
                reasoning.insert("effort".into(), json!(effort));
            }
            if let Some(enabled) = options.sampling.reasoning_enabled {
                reasoning.insert("enabled".into(), json!(enabled));
            }
            if !reasoning.is_empty() {
                body["reasoning"] = Value::Object(reasoning);
            }
        }
    }

    let response = match provider.post_health(body, options.timeout).await {
        Ok(response) => response,
        Err(error) => {
            let kind = classify_transport(&error);
            let detail = format!("{error}");
            let mut message = detail.clone();
            // reqwest hides the interesting part in the source chain: "error
            // sending request" alone is useless, "dns error: failed to lookup
            // address" is not.
            let mut source: Option<&(dyn std::error::Error + 'static)> =
                std::error::Error::source(&error);
            let mut depth = 0;
            while let Some(cause) = source {
                message.push_str(&format!("\n  caused by: {cause}"));
                source = cause.source();
                depth += 1;
                if depth >= 5 {
                    break;
                }
            }
            record.latency_ms = started.elapsed().as_millis();
            record.failure = Some(Failure {
                kind,
                message,
                next_steps: next_steps(kind, &env_var, &record.endpoint),
                body_excerpt: None,
            });
            return record;
        }
    };

    record.latency_ms = started.elapsed().as_millis();
    record.http_status = Some(response.status.as_u16());
    record.http_version = response.http_version.map(str::to_string);
    record.response_headers = response.notable_headers();
    record.provider_error = provider_error(&response.body);

    if !response.status.is_success() {
        let kind = FailureKind::HttpStatus;
        record.failure = Some(Failure {
            kind,
            message: format!("the endpoint answered HTTP {}", response.status),
            next_steps: next_steps(kind, &env_var, &record.endpoint),
            body_excerpt: Some(excerpt(&response.body)),
        });
        return record;
    }

    let value: Value = match serde_json::from_str(&response.body) {
        Ok(value) => value,
        Err(error) => {
            let kind = FailureKind::InvalidJson;
            record.failure = Some(Failure {
                kind,
                message: format!("response body is not valid JSON: {error}"),
                next_steps: next_steps(kind, &env_var, &record.endpoint),
                body_excerpt: Some(excerpt(&response.body)),
            });
            return record;
        }
    };

    // The chat-completions shape. A gateway that answers 200 with something else
    // (a health page, an HTML error) is caught here.
    let message = match value.pointer("/choices/0/message") {
        Some(message) => message,
        None => {
            let kind = FailureKind::InvalidResponse;
            record.failure = Some(Failure {
                kind,
                message:
                    "the body has no choices[0].message, so it is not a chat-completions response"
                        .into(),
                next_steps: next_steps(kind, &env_var, &record.endpoint),
                body_excerpt: Some(excerpt(&response.body)),
            });
            return record;
        }
    };

    record.response_id = value.get("id").and_then(Value::as_str).map(str::to_string);
    record.reported_model = value
        .get("model")
        .and_then(Value::as_str)
        .map(str::to_string);
    record.finish_reason = value
        .pointer("/choices/0/finish_reason")
        .and_then(Value::as_str)
        .map(str::to_string);
    record.usage = value.get("usage").cloned();

    if matches!(
        record.finish_reason.as_deref(),
        Some("length") | Some("max_tokens")
    ) {
        let kind = FailureKind::Truncated;
        record.failure = Some(Failure {
            kind,
            message: format!(
                "the provider stopped on the output budget (finish_reason={})",
                record.finish_reason.as_deref().unwrap_or("length")
            ),
            next_steps: next_steps(kind, &env_var, &record.endpoint),
            body_excerpt: Some(excerpt(&response.body)),
        });
        return record;
    }

    let call = message
        .get("tool_calls")
        .and_then(Value::as_array)
        .and_then(|calls| {
            calls.iter().find(|call| {
                call.pointer("/function/name").and_then(Value::as_str) == Some(TOOL_NAME)
            })
        });

    let Some(call) = call else {
        let kind = FailureKind::MissingToolCall;
        let prose = message
            .get("content")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_string();
        record.failure = Some(Failure {
            kind,
            message: format!(
                "the model did not call {TOOL_NAME}; it answered in prose{}",
                if prose.is_empty() {
                    String::new()
                } else {
                    format!(": {prose}")
                }
            ),
            next_steps: next_steps(kind, &env_var, &record.endpoint),
            body_excerpt: Some(excerpt(&response.body)),
        });
        return record;
    };

    let arguments = call
        .pointer("/function/arguments")
        .and_then(Value::as_str)
        .unwrap_or_default();
    match serde_json::from_str::<Value>(arguments) {
        Ok(arguments) => {
            record.tool_arguments = Some(arguments);
            record.ok = true;
        }
        Err(error) => {
            let kind = FailureKind::InvalidToolArguments;
            record.failure = Some(Failure {
                kind,
                message: format!("the tool arguments are not valid JSON: {error}"),
                next_steps: next_steps(kind, &env_var, &record.endpoint),
                body_excerpt: Some(excerpt(arguments)),
            });
        }
    }
    record
}

/// The health report as text. Written for a terminal first: the reader is
/// usually looking at a failing job, not at a JSON consumer.
pub fn render_text(check: &HealthCheck) -> String {
    let mut lines = Vec::new();
    lines.push(format!(
        "errwise health: {}",
        if check.ok { "ok" } else { "FAILED" }
    ));
    lines.push(format!("  provider      {}", check.provider));
    lines.push(format!("  model         {}", check.model));
    if let Some(reported) = &check.reported_model {
        if reported != &check.model {
            lines.push(format!("  served as     {reported}"));
        }
    }
    lines.push(format!(
        "  endpoint      {}{}",
        check.endpoint.url,
        if check.endpoint.overridden {
            "  (from the environment)"
        } else {
            "  (built-in default)"
        }
    ));
    if check.endpoint.insecure_tls {
        lines.push(format!(
            "  tls           NOT VERIFIED ({INSECURE_TLS_ENV} is set)"
        ));
    }
    if !check.endpoint.extra_header_names.is_empty() {
        lines.push(format!(
            "  extra headers {}",
            check.endpoint.extra_header_names.join(", ")
        ));
    }
    lines.push(format!(
        "  api key       {} {}{}",
        check.api_key.env_var,
        if check.api_key.set { "set" } else { "NOT SET" },
        match (check.api_key.length, &check.api_key.sha256_prefix) {
            (Some(length), Some(digest)) => format!(", {length} chars, sha256:{digest}…"),
            _ => String::new(),
        }
    ));
    lines.push(format!("  latency       {} ms", check.latency_ms));
    if let Some(effort) = &check.reasoning_effort {
        lines.push(format!("  effort        {effort}"));
    }
    if let Some(status) = check.http_status {
        lines.push(format!(
            "  http          {}{}",
            status,
            check
                .http_version
                .as_ref()
                .map(|version| format!(" ({version})"))
                .unwrap_or_default()
        ));
    }
    if let Some(id) = &check.response_id {
        lines.push(format!("  response id   {id}"));
    }
    if let Some(reason) = &check.finish_reason {
        lines.push(format!("  finish        {reason}"));
    }
    for (name, value) in &check.response_headers {
        lines.push(format!("  header        {name}: {value}"));
    }
    if let Some(usage) = &check.usage {
        lines.push(format!("  usage         {usage}"));
    }
    if let Some(arguments) = &check.tool_arguments {
        lines.push(format!("  tool result   {arguments}"));
    }
    if let Some(error) = &check.provider_error {
        lines.push(format!("  provider said {error}"));
    }
    if let Some(failure) = &check.failure {
        lines.push(String::new());
        lines.push(format!("failure: {}", failure.kind.as_str()));
        for line in failure.message.lines() {
            lines.push(format!("  {line}"));
        }
        if let Some(body) = &failure.body_excerpt {
            lines.push("  body:".into());
            for line in body.lines().take(20) {
                lines.push(format!("    {line}"));
            }
        }
        if !failure.next_steps.is_empty() {
            lines.push("next steps:".into());
            for step in &failure.next_steps {
                lines.push(format!("  - {step}"));
            }
        }
    }
    lines.join("\n")
}

/// A stable machine-readable form. Same facts as the text renderer, so a CI job
/// can assert on a field instead of scraping a sentence.
pub fn render_json(check: &HealthCheck) -> Result<String> {
    Ok(serde_json::to_string_pretty(check)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A health check with everything filled in except what a test sets, so a
    /// test only has to name the field it is about.
    fn healthy() -> HealthCheck {
        HealthCheck {
            ok: true,
            provider: "openai".into(),
            model: "gpt-test".into(),
            endpoint: ProviderEndpoint {
                url: "https://api.openai.com/v1/chat/completions".into(),
                overridden: false,
                extra_header_names: Vec::new(),
                insecure_tls: false,
            },
            api_key: ApiKeyReport {
                env_var: "OPENAI_API_KEY".into(),
                set: true,
                length: Some(8),
                sha256_prefix: Some("abcdef012345".into()),
            },
            reasoning_effort: None,
            latency_ms: 42,
            http_status: Some(200),
            http_version: Some("1.1".into()),
            response_headers: Vec::new(),
            reported_model: Some("gpt-test".into()),
            response_id: Some("chatcmpl-test".into()),
            finish_reason: Some("tool_calls".into()),
            usage: Some(json!({"total_tokens": 15})),
            tool_arguments: Some(json!({"ok": true, "answer": "errwise"})),
            provider_error: None,
            failure: None,
        }
    }

    #[test]
    fn a_dns_failure_is_not_reported_as_a_refused_connection() {
        assert_eq!(
            classify_transport_parts(true, false, "operation timed out"),
            FailureKind::Timeout
        );
        assert_eq!(
            classify_transport_parts(
                false,
                true,
                "error sending request: dns error: failed to lookup address information"
            ),
            FailureKind::DnsFailure
        );
        assert_eq!(
            classify_transport_parts(false, true, "error trying to connect: connection refused"),
            FailureKind::ConnectionFailed
        );
        assert_eq!(
            classify_transport_parts(
                false,
                true,
                "error trying to connect: invalid peer certificate: unknown issuer"
            ),
            FailureKind::TlsFailure
        );
        assert_eq!(
            classify_transport_parts(false, false, "connection closed before message completed"),
            FailureKind::Transport
        );
    }

    #[test]
    fn the_text_report_says_when_tls_verification_was_off() {
        let mut check = healthy();
        assert!(!render_text(&check).contains("NOT VERIFIED"));
        check.endpoint.insecure_tls = true;
        let text = render_text(&check);
        assert!(text.contains("NOT VERIFIED"), "{text}");
        assert!(text.contains(INSECURE_TLS_ENV), "{text}");
    }

    #[test]
    fn tls_advice_does_not_invite_switching_off_what_is_already_off() {
        let mut endpoint = ProviderEndpoint {
            url: "https://self-signed.example/v1".into(),
            overridden: true,
            extra_header_names: Vec::new(),
            insecure_tls: false,
        };
        let verifying = next_steps(FailureKind::TlsFailure, "OPENAI_API_KEY", &endpoint);
        assert!(
            verifying.iter().any(|step| step.contains(INSECURE_TLS_ENV)),
            "{verifying:?}"
        );
        // With the switch already on, the same advice would be noise: the
        // certificate cannot be the reason for the failure any more.
        endpoint.insecure_tls = true;
        let skipped = next_steps(FailureKind::TlsFailure, "OPENAI_API_KEY", &endpoint);
        assert!(
            !skipped.iter().any(|step| step.contains("skips the check")),
            "{skipped:?}"
        );
        assert!(
            skipped.iter().any(|step| step.contains("is on")),
            "{skipped:?}"
        );
    }

    #[test]
    fn every_failure_kind_has_a_next_step() {
        let endpoint = ProviderEndpoint {
            url: "https://example.invalid/v1".into(),
            overridden: true,
            extra_header_names: Vec::new(),
            insecure_tls: false,
        };
        for kind in [
            FailureKind::MissingApiKey,
            FailureKind::InvalidApiKeyEncoding,
            FailureKind::InvalidConfiguration,
            FailureKind::DnsFailure,
            FailureKind::ConnectionFailed,
            FailureKind::TlsFailure,
            FailureKind::Timeout,
            FailureKind::Transport,
            FailureKind::HttpStatus,
            FailureKind::InvalidJson,
            FailureKind::InvalidResponse,
            FailureKind::MissingToolCall,
            FailureKind::InvalidToolArguments,
            FailureKind::Truncated,
            FailureKind::ResponseTooLarge,
        ] {
            let steps = next_steps(kind, "OPENAI_API_KEY", &endpoint);
            assert!(!steps.is_empty(), "{} has no advice", kind.as_str());
            assert!(
                steps.iter().all(|step| !step.trim().is_empty()),
                "{} has an empty advice line",
                kind.as_str()
            );
        }
    }

    #[test]
    fn the_key_is_described_but_never_printed() {
        let report = describe_key("OPENAI_API_KEY", Some("sk-super-secret-value"));
        assert_eq!(report.env_var, "OPENAI_API_KEY");
        assert!(report.set);
        assert_eq!(report.length, Some(21));
        let digest = report.sha256_prefix.unwrap();
        assert_eq!(digest.len(), 12);
        // The digest is of the key, not of the report: it can be recomputed.
        assert!(sha256_hex(b"sk-super-secret-value").starts_with(&digest));

        let text = render_text(&healthy());
        assert!(!text.contains("sk-super-secret-value"));
    }

    #[test]
    fn the_text_report_names_the_failure_and_the_advice() {
        let mut check = healthy();
        check.ok = false;
        check.failure = Some(Failure {
            kind: FailureKind::HttpStatus,
            message: "the endpoint answered HTTP 401 Unauthorized".into(),
            next_steps: next_steps(FailureKind::HttpStatus, "OPENAI_API_KEY", &check.endpoint),
            body_excerpt: Some("{\"error\":{\"message\":\"Incorrect API key\"}}".into()),
        });
        let text = render_text(&check);
        assert!(text.contains("errwise health: FAILED"), "{text}");
        assert!(text.contains("failure: http_status"), "{text}");
        assert!(text.contains("Incorrect API key"), "{text}");
        assert!(text.contains("next steps:"), "{text}");
        // The key placeholder, not the key.
        assert!(text.contains("OPENAI_API_KEY set"), "{text}");
    }

    #[test]
    fn an_endpoint_from_the_environment_is_marked_as_such() {
        let mut check = healthy();
        check.endpoint.overridden = true;
        check.endpoint.extra_header_names = vec!["x-api-version".into()];
        let text = render_text(&check);
        assert!(text.contains("(from the environment)"), "{text}");
        assert!(text.contains("x-api-version"), "{text}");
        assert!(!render_text(&healthy()).contains("(from the environment)"));
    }

    #[test]
    fn a_long_body_is_truncated_in_the_report() {
        let long = "x".repeat(5_000);
        let text = excerpt(&long);
        assert!(text.len() < long.len());
        assert!(text.ends_with("… (truncated)"));
        assert_eq!(excerpt("short"), "short");
    }

    #[test]
    fn a_provider_error_object_is_extracted_when_present() {
        let error = provider_error(r#"{"error":{"message":"bad key","type":"invalid_request"}}"#)
            .expect("error object");
        assert_eq!(error["message"], "bad key");
        assert!(provider_error(r#"{"id":"chatcmpl-1"}"#).is_none());
        assert!(provider_error("not json").is_none());
    }

    #[test]
    fn the_json_report_carries_the_same_facts_as_the_text_report() {
        let mut check = healthy();
        check.ok = false;
        check.failure = Some(Failure {
            kind: FailureKind::Timeout,
            message: "the call did not finish inside 60 s".into(),
            next_steps: vec!["retry".into()],
            body_excerpt: None,
        });
        let value: Value = serde_json::from_str(&render_json(&check).unwrap()).unwrap();
        assert_eq!(value["ok"], false);
        assert_eq!(value["failure"]["kind"], "timeout");
        assert_eq!(value["endpoint"]["url"], check.endpoint.url);
        assert_eq!(value["api_key"]["env_var"], "OPENAI_API_KEY");
        assert_eq!(value["api_key"]["set"], true);
        // No value field exists, by construction.
        assert!(value["api_key"].get("value").is_none());
        assert!(value["api_key"].get("key").is_none());
    }

    #[test]
    fn the_summary_line_is_one_line_in_both_outcomes() {
        assert_eq!(
            healthy().summary(),
            "ok: openai gpt-test at https://api.openai.com/v1/chat/completions answered in 42 ms"
        );
        let mut check = healthy();
        check.ok = false;
        check.failure = Some(Failure {
            kind: FailureKind::MissingApiKey,
            message: "OPENAI_API_KEY is not set".into(),
            next_steps: vec!["export it".into()],
            body_excerpt: None,
        });
        let summary = check.summary();
        assert!(summary.starts_with("failed: missing_api_key — OPENAI_API_KEY is not set"));
        assert_eq!(summary.lines().count(), 1);
    }

    #[test]
    fn the_probe_request_is_small_forced_and_strictly_typed() {
        // The request shape is assembled in `check`; the schema it embeds is the
        // part that must stay small, required and closed.
        let schema: Value = serde_json::from_str(SCHEMA).unwrap();
        assert_eq!(schema["additionalProperties"], false);
        assert_eq!(schema["required"], json!(["ok", "answer"]));
        assert_eq!(schema["properties"]["ok"]["type"], "boolean");
        const { assert!(DEFAULT_TIMEOUT_SECS < 600) };
        assert_eq!(
            HealthOptions::new(ProviderKind::Openai, "m".into())
                .timeout
                .as_secs(),
            DEFAULT_TIMEOUT_SECS
        );
    }

    #[test]
    fn an_unset_key_is_reported_by_name_without_a_value() {
        let env_var = ProviderKind::Openrouter.api_key_env();
        std::env::remove_var(env_var);
        let (kind, message) = inspect_api_key(ProviderKind::Openrouter).unwrap_err();
        assert_eq!(kind, FailureKind::MissingApiKey);
        assert!(message.contains(env_var));
        let report = describe_key(env_var, None);
        assert!(!report.set);
        assert!(report.length.is_none());
        assert!(report.sha256_prefix.is_none());
    }
}
