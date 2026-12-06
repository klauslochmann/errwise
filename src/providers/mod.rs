mod openai;
mod openrouter;

pub use openai::OpenAiCompatible;

use std::fmt;
use std::time::Duration;

use anyhow::Result;
use serde::Serialize;
use serde_json::{json, Value};

use crate::model::ProviderKind;
use crate::validate::FINDING_SCHEMA;

pub const TOOL_NAME: &str = "submit_findings";
pub const SYSTEM_PROMPT: &str = include_str!("../../prompts/system.md");
/// The second, independent model contract: identity of two findings, never
/// severity. Kept in its own tool so a dedup call can never submit a finding.
pub const DEDUP_TOOL_NAME: &str = "submit_verdicts";
pub const DEDUP_SYSTEM_PROMPT: &str = include_str!("../../prompts/dedup.md");
pub const DEDUP_SCHEMA: &str = include_str!("../../schemas/dedup.schema.json");
const MAX_ERROR_TEXT_CHARS: usize = 262_144;

#[derive(Debug, Clone)]
pub struct Completion {
    pub payload: Value,
    pub usage: Option<Value>,
    pub model: String,
    /// Transport-level facts about this call. Does not influence scoring.
    pub metadata: ResponseMetadata,
    /// Complete provider response, retained so a failed review can be
    /// diagnosed without repeating the paid request.
    pub raw_response: Value,
}

/// Transport-level facts about a single provider call that are needed to
/// explain run-to-run variation: which upstream served the request, whether
/// the response was truncated, and what the provider called the answer.
///
/// None of these fields are allowed to influence scoring. They are recorded so
/// that a stability experiment can separate "the model changed its mind" from
/// "a different backend answered".
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct ResponseMetadata {
    /// Identifier assigned by the provider (`id` on the response body).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_id: Option<String>,
    /// OpenRouter's `provider` field, i.e. the upstream that served this call.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub serving_provider: Option<String>,
    /// Model identifier reported by the provider for this call.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reported_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finish_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native_finish_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system_fingerprint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created: Option<i64>,
}

impl ResponseMetadata {
    /// Extract the transport facts from a raw provider response. Missing fields
    /// stay `None` instead of being guessed: an absent `system_fingerprint`
    /// means the backend does not report one, not that nothing changed.
    pub fn from_response(response: &Value) -> Self {
        let choice = response.pointer("/choices/0");
        let text = |pointer: &str| -> Option<String> {
            response
                .pointer(pointer)
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
        };
        Self {
            response_id: text("/id"),
            serving_provider: text("/provider"),
            reported_model: text("/model"),
            finish_reason: choice
                .and_then(|choice| choice.get("finish_reason"))
                .and_then(Value::as_str)
                .map(ToOwned::to_owned),
            native_finish_reason: choice
                .and_then(|choice| choice.get("native_finish_reason"))
                .and_then(Value::as_str)
                .map(ToOwned::to_owned),
            system_fingerprint: text("/system_fingerprint"),
            created: response.get("created").and_then(Value::as_i64),
        }
    }

    /// `true` when the provider stopped because it ran out of output budget
    /// rather than because it finished the answer.
    pub fn truncated(&self) -> bool {
        matches!(
            self.finish_reason.as_deref(),
            Some("length") | Some("max_tokens")
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderErrorKind {
    Request,
    HttpStatus,
    InvalidJson,
    InvalidResponse,
    MissingToolCall,
    InvalidToolArguments,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProviderError {
    pub kind: ProviderErrorKind,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response_text: Option<String>,
    /// Usage reported by the provider for a failed call. Some failures (for
    /// example a truncated tool call) are still billed, so the tokens and cost
    /// must not be dropped just because the payload was unusable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<Box<Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Box<ResponseMetadata>>,
}

impl ProviderError {
    pub fn request(message: impl Into<String>) -> Self {
        Self {
            kind: ProviderErrorKind::Request,
            message: message.into(),
            http_status: None,
            response: None,
            response_text: None,
            usage: None,
            metadata: None,
        }
    }

    pub fn http(status: u16, body: String) -> Self {
        Self {
            kind: ProviderErrorKind::HttpStatus,
            message: format!("provider returned HTTP {status}"),
            http_status: Some(status),
            response: None,
            response_text: Some(cap_text(body)),
            usage: None,
            metadata: None,
        }
    }

    pub fn invalid_json(body: String, error: impl fmt::Display) -> Self {
        Self {
            kind: ProviderErrorKind::InvalidJson,
            message: format!("provider response is not valid JSON: {error}"),
            http_status: None,
            response: None,
            response_text: Some(cap_text(body)),
            usage: None,
            metadata: None,
        }
    }

    pub fn invalid_response(response: &Value, message: impl Into<String>) -> Self {
        Self {
            kind: ProviderErrorKind::InvalidResponse,
            message: message.into(),
            http_status: None,
            response: Some(response.clone()),
            response_text: None,
            usage: response.get("usage").cloned().map(Box::new),
            metadata: Some(Box::new(ResponseMetadata::from_response(response))),
        }
    }

    pub fn missing_tool_call(response: &Value) -> Self {
        Self::missing_tool_call_for(response, TOOL_NAME)
    }

    pub fn missing_tool_call_for(response: &Value, tool_name: &str) -> Self {
        Self {
            kind: ProviderErrorKind::MissingToolCall,
            message: format!(
                "provider did not call {tool_name}; refusing to parse free-form output"
            ),
            http_status: None,
            response: Some(response.clone()),
            response_text: None,
            usage: response.get("usage").cloned().map(Box::new),
            metadata: Some(Box::new(ResponseMetadata::from_response(response))),
        }
    }

    pub fn invalid_tool_arguments(response: &Value, message: impl Into<String>) -> Self {
        Self {
            kind: ProviderErrorKind::InvalidToolArguments,
            message: message.into(),
            http_status: None,
            response: Some(response.clone()),
            response_text: None,
            usage: response.get("usage").cloned().map(Box::new),
            metadata: Some(Box::new(ResponseMetadata::from_response(response))),
        }
    }
}

impl fmt::Display for ProviderError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for ProviderError {}

fn cap_text(value: String) -> String {
    if value.chars().count() <= MAX_ERROR_TEXT_CHARS {
        return value;
    }
    value.chars().take(MAX_ERROR_TEXT_CHARS).collect::<String>() + "…"
}

#[async_trait::async_trait]
pub trait ReviewProvider: Send + Sync {
    async fn submit(&self, user_prompt: &str) -> Result<Completion, ProviderError>;
    fn name(&self) -> &'static str;
    fn model(&self) -> &str;

    /// Run one call under an explicit tool contract. Providers that only know
    /// the finding submission tool keep the default, which fails loudly rather
    /// than silently reusing the wrong tool.
    async fn submit_contract(
        &self,
        contract: &ToolContract,
        user_prompt: &str,
    ) -> Result<Completion, ProviderError> {
        let _ = (contract, user_prompt);
        Err(ProviderError::request(format!(
            "provider {} does not support the {} contract",
            self.name(),
            contract.tool_name
        )))
    }
}

pub fn tool_parameters() -> Result<Value> {
    schema_parameters(FINDING_SCHEMA)
}

/// Strip the documentation-only keys from an embedded JSON schema so it can be
/// used as the `parameters` object of a tool definition.
fn schema_parameters(schema_text: &str) -> Result<Value> {
    let mut schema: Value = serde_json::from_str(schema_text)?;
    if let Some(object) = schema.as_object_mut() {
        object.remove("$schema");
        object.remove("title");
    }
    Ok(schema)
}

/// One tool call, fully described: which system prompt frames it, which tool the
/// model must call, and the schema its arguments must satisfy.
///
/// A contract is data, not behaviour, so the same provider can serve the finding
/// submission and the dedup adjudication without either borrowing the other's
/// tool. A dedup call cannot submit a finding because the finding tool is not in
/// its request at all.
#[derive(Debug, Clone)]
pub struct ToolContract {
    pub system_prompt: &'static str,
    pub tool_name: &'static str,
    pub description: &'static str,
    pub parameters: Value,
}

pub fn findings_contract() -> Result<ToolContract> {
    Ok(ToolContract {
        system_prompt: SYSTEM_PROMPT,
        tool_name: TOOL_NAME,
        description: "Submit evidence-backed error-handling findings. Never assign severity.",
        parameters: tool_parameters()?,
    })
}

pub fn dedup_contract() -> Result<ToolContract> {
    Ok(ToolContract {
        system_prompt: DEDUP_SYSTEM_PROMPT,
        tool_name: DEDUP_TOOL_NAME,
        description: "Report one identity verdict per finding pair. Never assign severity.",
        parameters: schema_parameters(DEDUP_SCHEMA)?,
    })
}

fn tools_for(contract: &ToolContract) -> Value {
    json!([{
        "type": "function",
        "function": {
            "name": contract.tool_name,
            "description": contract.description,
            "strict": true,
            "parameters": contract.parameters.clone()
        }
    }])
}

fn forced_tool_choice_for(contract: &ToolContract) -> Value {
    json!({"type": "function", "function": {"name": contract.tool_name}})
}

pub fn openai_tools() -> Result<Value> {
    Ok(tools_for(&findings_contract()?))
}

pub fn forced_tool_choice() -> Value {
    json!({"type": "function", "function": {"name": TOOL_NAME}})
}

pub fn extract_payload(response: &Value) -> Result<Value, ProviderError> {
    extract_tool_payload(response, TOOL_NAME)
}

/// Pull the arguments of the named tool call out of a response. Any other tool
/// call is ignored, so a provider that answers with the wrong tool is a typed
/// `MissingToolCall` error rather than silently accepted output.
pub fn extract_tool_payload(response: &Value, tool_name: &str) -> Result<Value, ProviderError> {
    let message = response.pointer("/choices/0/message").ok_or_else(|| {
        ProviderError::invalid_response(response, "provider response has no choices[0].message")
    })?;
    if let Some(tool_calls) = message.get("tool_calls").and_then(Value::as_array) {
        for call in tool_calls {
            if call.pointer("/function/name").and_then(Value::as_str) == Some(tool_name) {
                let arguments = call
                    .pointer("/function/arguments")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        ProviderError::invalid_tool_arguments(
                            response,
                            "tool call has no string arguments",
                        )
                    })?;
                return serde_json::from_str(arguments).map_err(|error| {
                    ProviderError::invalid_tool_arguments(
                        response,
                        format!("tool arguments are not valid JSON: {error}"),
                    )
                });
            }
        }
    }
    Err(ProviderError::missing_tool_call_for(response, tool_name))
}

pub fn build_request(
    kind: ProviderKind,
    model: &str,
    system_prompt: &str,
    user_prompt: &str,
    max_output_tokens: u32,
) -> Result<Value> {
    build_request_with(
        kind,
        model,
        system_prompt,
        user_prompt,
        max_output_tokens,
        None,
    )
}

/// Build a request for an explicit tool contract, so a second kind of call
/// (dedup adjudication) can reuse the provider without inheriting the finding
/// submission tool.
pub fn build_request_for(
    kind: ProviderKind,
    model: &str,
    contract: &ToolContract,
    user_prompt: &str,
    max_output_tokens: u32,
    sampling: Option<&SamplingOptions>,
) -> Result<Value> {
    let mut request = json!({
        "model": model,
        "messages": [
            {"role": "system", "content": contract.system_prompt},
            {"role": "user", "content": user_prompt}
        ],
        "tools": tools_for(contract),
        "tool_choice": forced_tool_choice_for(contract),
        "parallel_tool_calls": false,
    });
    match kind {
        ProviderKind::Openai => {
            request["max_completion_tokens"] = json!(max_output_tokens);
            if let Some(sampling) = sampling {
                apply_sampling(&mut request, sampling, false);
            }
        }
        ProviderKind::Openrouter => {
            request["max_tokens"] = json!(max_output_tokens);
            // `require_parameters` deliberates between a 404 and a silently
            // dropped parameter. It is set here only as the pool-wide default:
            // apply_sampling turns it off when the caller pins a single
            // upstream, because then routing is already decided and the filter
            // could only reject the one endpoint that was asked for.
            request["provider"] = json!({"require_parameters": true});
            if let Some(sampling) = sampling {
                apply_sampling(&mut request, sampling, true);
            }
        }
    }
    Ok(request)
}

/// Sampling and routing controls that a stability experiment needs to hold
/// constant. `temperature` stays at the provider's default when the caller does
/// not ask for anything else.
#[derive(Debug, Clone, Default)]
pub struct SamplingOptions {
    pub temperature: Option<f64>,
    /// OpenRouter provider slug. Pins the request to one upstream.
    pub provider_slug: Option<String>,
    /// Ask the provider to omit reasoning tokens from the answer. Unset leaves
    /// the provider default (DeepSeek reasons by default).
    pub reasoning_enabled: Option<bool>,
}

pub fn build_request_with(
    kind: ProviderKind,
    model: &str,
    system_prompt: &str,
    user_prompt: &str,
    max_output_tokens: u32,
    sampling: Option<&SamplingOptions>,
) -> Result<Value> {
    let mut request = json!({
        "model": model,
        "messages": [
            {"role": "system", "content": system_prompt},
            {"role": "user", "content": user_prompt}
        ],
        "tools": openai_tools()?,
        "tool_choice": forced_tool_choice(),
        "parallel_tool_calls": false,
    });
    match kind {
        ProviderKind::Openai => {
            // Chat Completions reasoning models require this name and may reject
            // the deprecated max_tokens. temperature is deliberately omitted
            // unless the caller pins it: several current models only accept
            // their default sampling value.
            request["max_completion_tokens"] = json!(max_output_tokens);
            if let Some(sampling) = sampling {
                apply_sampling(&mut request, sampling, false);
            }
        }
        ProviderKind::Openrouter => {
            // OpenRouter accepts max_tokens across its provider pool and routes
            // to providers that declare support for the parameters we send.
            request["max_tokens"] = json!(max_output_tokens);
            request["provider"] = json!({"require_parameters": true});
            if let Some(sampling) = sampling {
                apply_sampling(&mut request, sampling, true);
            }
        }
    }
    Ok(request)
}

fn apply_sampling(request: &mut Value, sampling: &SamplingOptions, openrouter: bool) {
    // An omitted temperature means "whatever the provider defaults to". It is
    // never assumed to be 0: reasoning models reject a non-default value or
    // collapse their several reasoning paths into one greedy one, and several
    // upstreams do not list the parameter at all, so a silent 0 would record a
    // sampling value the recorded run never actually used.
    if let Some(temperature) = sampling.temperature {
        request["temperature"] = json!(temperature);
    }
    if let Some(enabled) = sampling.reasoning_enabled {
        // OpenRouter speaks "reasoning": {"enabled": bool}; the OpenAI-compatible
        // reasoning field is "reasoning_effort". Only the portable form is used.
        request["reasoning"] = json!({"enabled": enabled});
    }
    if openrouter {
        if let Some(slug) = &sampling.provider_slug {
            let mut provider = request
                .get("provider")
                .cloned()
                .unwrap_or_else(|| json!({}));
            provider["only"] = json!([slug]);
            provider["allow_fallbacks"] = json!(false);
            // `only` plus disabled fallbacks already fix a single upstream, so
            // `require_parameters` can no longer protect anything: it only
            // rejects endpoints that do not advertise every parameter in the
            // request. Models whose endpoint omits a harmless one (Ergo on
            // Bedrock does not list `temperature`) would 404 with it set.
            provider["require_parameters"] = json!(false);
            request["provider"] = provider;
        }
    }
}

pub fn http_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(180))
        .user_agent(concat!("errwise/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(Into::into)
}

pub fn make_provider(
    kind: ProviderKind,
    model: String,
    max_output_tokens: u32,
    sampling: SamplingOptions,
) -> Result<OpenAiCompatible> {
    match kind {
        ProviderKind::Openai => OpenAiCompatible::new(kind, model, max_output_tokens, sampling),
        ProviderKind::Openrouter => openrouter::make(model, max_output_tokens, sampling),
    }
}

pub fn api_key(kind: ProviderKind) -> Result<String> {
    let var = kind.api_key_env();
    std::env::var(var).map_err(|_| anyhow::anyhow!("{var} is not set"))
}

pub fn endpoint(kind: ProviderKind) -> String {
    std::env::var("ERRWISE_ENDPOINT").unwrap_or_else(|_| kind.default_endpoint().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn openai_request_forces_the_submission_tool_without_legacy_sampling() {
        let request = build_request(ProviderKind::Openai, "gpt-test", "s", "u", 100).unwrap();
        assert_eq!(request["tool_choice"]["function"]["name"], TOOL_NAME);
        assert_eq!(request["tools"][0]["function"]["strict"], true);
        assert_eq!(
            request["tools"][0]["function"]["parameters"]["additionalProperties"],
            false
        );
        assert!(request["tools"][0]["function"]["parameters"]
            .get("$schema")
            .is_none());
        assert_eq!(request["max_completion_tokens"], 100);
        assert!(request.get("max_tokens").is_none());
        assert!(request.get("temperature").is_none());
        assert_eq!(request["parallel_tool_calls"], false);
        assert!(request.get("provider").is_none());
    }

    #[test]
    fn openrouter_uses_portable_parameters() {
        let request =
            build_request(ProviderKind::Openrouter, "openai/test", "s", "u", 100).unwrap();
        assert_eq!(request["provider"]["require_parameters"], true);
        assert_eq!(request["max_tokens"], 100);
        assert!(request.get("max_completion_tokens").is_none());
        // No temperature is sent by default: the provider default applies, and
        // the run record must not claim a sampling value the request never
        // carried.
        assert!(request.get("temperature").is_none());
    }

    #[test]
    fn an_explicit_temperature_survives_to_the_request() {
        let sampling = SamplingOptions {
            temperature: Some(0.0),
            ..SamplingOptions::default()
        };
        let request = build_request_with(
            ProviderKind::Openrouter,
            "openai/test",
            "s",
            "u",
            100,
            Some(&sampling),
        )
        .unwrap();
        assert_eq!(request["temperature"], 0.0);
    }

    #[test]
    fn openrouter_pins_a_single_upstream_when_asked() {
        let sampling = SamplingOptions {
            temperature: Some(0.0),
            provider_slug: Some("cohere".into()),
            reasoning_enabled: Some(false),
        };
        let request = build_request_with(
            ProviderKind::Openrouter,
            "deepseek/test",
            "s",
            "u",
            100,
            Some(&sampling),
        )
        .unwrap();
        assert_eq!(request["provider"]["only"], serde_json::json!(["cohere"]));
        assert_eq!(request["provider"]["allow_fallbacks"], false);
        // Pinning the upstream already decides routing, so parameter filtering
        // is turned off: it would only reject an endpoint that omits a
        // parameter we do not need.
        assert_eq!(request["provider"]["require_parameters"], false);
        assert_eq!(request["reasoning"]["enabled"], false);
    }

    #[test]
    fn the_dedup_contract_replaces_the_submission_tool_entirely() {
        let contract = dedup_contract().unwrap();
        assert_eq!(contract.tool_name, DEDUP_TOOL_NAME);
        assert_ne!(contract.tool_name, TOOL_NAME);
        let request = build_request_for(
            ProviderKind::Openrouter,
            "deepseek/test",
            &contract,
            "u",
            100,
            None,
        )
        .unwrap();
        // The finding tool must not be reachable from a dedup call: the model
        // gets exactly one tool, and it is the verdict tool.
        assert_eq!(request["tools"].as_array().unwrap().len(), 1);
        assert_eq!(request["tools"][0]["function"]["name"], DEDUP_TOOL_NAME);
        assert_eq!(request["tool_choice"]["function"]["name"], DEDUP_TOOL_NAME);
        // The system prompt is the dedup one, not the finding one.
        assert_ne!(
            request["messages"][0]["content"].as_str().unwrap(),
            SYSTEM_PROMPT
        );
        assert!(request["tools"][0]["function"]["parameters"]
            .get("$schema")
            .is_none());
        assert_eq!(
            request["tools"][0]["function"]["parameters"]["properties"]["verdicts"]["type"],
            "array"
        );
    }

    #[test]
    fn a_dedup_call_extracts_its_own_tool_and_ignores_the_finding_tool() {
        // A provider that answers a dedup call with the finding tool is wrong:
        // the arguments of the other tool must never be accepted as verdicts.
        let response = serde_json::json!({
            "choices": [{"message": {"tool_calls": [
                {"function": {"name": TOOL_NAME, "arguments": "{\"findings\":[]}"}}
            ]}}]
        });
        let error = extract_tool_payload(&response, DEDUP_TOOL_NAME).unwrap_err();
        assert_eq!(error.kind, ProviderErrorKind::MissingToolCall);
        assert!(error.message.contains(DEDUP_TOOL_NAME));

        let response = serde_json::json!({
            "choices": [{"message": {"tool_calls": [
                {"function": {"name": DEDUP_TOOL_NAME, "arguments": "{\"verdicts\":[]}"}}
            ]}}]
        });
        assert_eq!(
            extract_tool_payload(&response, DEDUP_TOOL_NAME).unwrap(),
            serde_json::json!({"verdicts": []})
        );
    }

    #[test]
    fn openai_request_never_pins_an_openrouter_upstream() {
        let sampling = SamplingOptions {
            temperature: Some(0.3),
            provider_slug: Some("cohere".into()),
            reasoning_enabled: None,
        };
        let request = build_request_with(
            ProviderKind::Openai,
            "gpt-test",
            "s",
            "u",
            100,
            Some(&sampling),
        )
        .unwrap();
        assert_eq!(request["temperature"], 0.3);
        assert!(request.get("provider").is_none());
        assert!(request.get("reasoning").is_none());
    }

    #[test]
    fn response_metadata_records_the_serving_upstream_and_truncation() {
        let response = serde_json::json!({
            "id": "gen-123",
            "model": "deepseek/deepseek-v4.1-flash",
            "provider": "Cohere",
            "system_fingerprint": "vllm-test",
            "created": 1_700_000_000,
            "choices": [{
                "finish_reason": "length",
                "native_finish_reason": "length",
                "message": {"content": "truncated"}
            }]
        });
        let metadata = ResponseMetadata::from_response(&response);
        assert_eq!(metadata.serving_provider.as_deref(), Some("Cohere"));
        assert_eq!(metadata.response_id.as_deref(), Some("gen-123"));
        assert_eq!(metadata.system_fingerprint.as_deref(), Some("vllm-test"));
        assert_eq!(metadata.finish_reason.as_deref(), Some("length"));
        assert_eq!(metadata.created, Some(1_700_000_000));
        assert!(metadata.truncated());
    }

    #[test]
    fn failed_calls_keep_usage_and_transport_metadata() {
        let response = serde_json::json!({
            "id": "gen-truncated",
            "provider": "BaseTen",
            "usage": {"completion_tokens": 16000, "cost": 0.02},
            "choices": [{
                "finish_reason": "length",
                "message": {"content": "no tool call"}
            }]
        });
        let error = extract_payload(&response).unwrap_err();
        assert_eq!(error.kind, ProviderErrorKind::MissingToolCall);
        assert_eq!(error.usage.as_ref().unwrap()["completion_tokens"], 16000);
        assert_eq!(
            error.metadata.as_ref().unwrap().serving_provider.as_deref(),
            Some("BaseTen")
        );
        assert!(error.metadata.as_ref().unwrap().truncated());
    }

    #[test]
    fn extracts_only_the_tool_call() {
        let response = serde_json::json!({
            "choices": [{"message": {"tool_calls": [
                {"function": {"name": "submit_findings", "arguments": "{\"findings\":[]}"}}
            ]}}]
        });
        assert_eq!(
            extract_payload(&response).unwrap(),
            serde_json::json!({"findings": []})
        );
    }

    #[test]
    fn refuses_free_form_content_and_keeps_the_raw_response() {
        let response = serde_json::json!({
            "id": "gen-test",
            "model": "deepseek/test",
            "choices": [{"message": {"content": "{\"findings\":[]}"}}]
        });
        let error = extract_payload(&response).unwrap_err();
        assert_eq!(error.kind, ProviderErrorKind::MissingToolCall);
        assert_eq!(error.response.as_ref(), Some(&response));
        let serialized = serde_json::to_value(&error).unwrap();
        assert_eq!(serialized["kind"], "missing_tool_call");
        assert_eq!(
            serialized["response"]["choices"][0]["message"]["content"],
            "{\"findings\":[]}"
        );
    }

    #[test]
    fn invalid_tool_arguments_are_a_typed_error() {
        let response = serde_json::json!({
            "choices": [{"message": {"tool_calls": [
                {"function": {"name": "submit_findings", "arguments": "not json"}}
            ]}}]
        });
        let error = extract_payload(&response).unwrap_err();
        assert_eq!(error.kind, ProviderErrorKind::InvalidToolArguments);
        assert!(error.message.contains("not valid JSON"));
        assert!(error.response.is_some());
    }

    #[test]
    fn http_errors_keep_status_and_body() {
        let error = ProviderError::http(429, "rate limited".into());
        assert_eq!(error.kind, ProviderErrorKind::HttpStatus);
        assert_eq!(error.http_status, Some(429));
        assert_eq!(error.response_text.as_deref(), Some("rate limited"));
    }
}
