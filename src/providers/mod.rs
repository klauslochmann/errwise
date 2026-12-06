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
const MAX_ERROR_TEXT_CHARS: usize = 262_144;

#[derive(Debug, Clone)]
pub struct Completion {
    pub payload: Value,
    pub usage: Option<Value>,
    pub model: String,
    /// Complete provider response, retained so a failed review can be
    /// diagnosed without repeating the paid request.
    pub raw_response: Value,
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
}

impl ProviderError {
    pub fn request(message: impl Into<String>) -> Self {
        Self {
            kind: ProviderErrorKind::Request,
            message: message.into(),
            http_status: None,
            response: None,
            response_text: None,
        }
    }

    pub fn http(status: u16, body: String) -> Self {
        Self {
            kind: ProviderErrorKind::HttpStatus,
            message: format!("provider returned HTTP {status}"),
            http_status: Some(status),
            response: None,
            response_text: Some(cap_text(body)),
        }
    }

    pub fn invalid_json(body: String, error: impl fmt::Display) -> Self {
        Self {
            kind: ProviderErrorKind::InvalidJson,
            message: format!("provider response is not valid JSON: {error}"),
            http_status: None,
            response: None,
            response_text: Some(cap_text(body)),
        }
    }

    pub fn invalid_response(response: &Value, message: impl Into<String>) -> Self {
        Self {
            kind: ProviderErrorKind::InvalidResponse,
            message: message.into(),
            http_status: None,
            response: Some(response.clone()),
            response_text: None,
        }
    }

    pub fn missing_tool_call(response: &Value) -> Self {
        Self {
            kind: ProviderErrorKind::MissingToolCall,
            message: format!(
                "provider did not call {TOOL_NAME}; refusing to parse free-form output"
            ),
            http_status: None,
            response: Some(response.clone()),
            response_text: None,
        }
    }

    pub fn invalid_tool_arguments(response: &Value, message: impl Into<String>) -> Self {
        Self {
            kind: ProviderErrorKind::InvalidToolArguments,
            message: message.into(),
            http_status: None,
            response: Some(response.clone()),
            response_text: None,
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
}

pub fn tool_parameters() -> Result<Value> {
    let mut schema: Value = serde_json::from_str(FINDING_SCHEMA)?;
    if let Some(object) = schema.as_object_mut() {
        object.remove("$schema");
        object.remove("title");
    }
    Ok(schema)
}

pub fn openai_tools() -> Result<Value> {
    Ok(json!([{
        "type": "function",
        "function": {
            "name": TOOL_NAME,
            "description": "Submit evidence-backed error-handling findings. Never assign severity.",
            "strict": true,
            "parameters": tool_parameters()?
        }
    }]))
}

pub fn forced_tool_choice() -> Value {
    json!({"type": "function", "function": {"name": TOOL_NAME}})
}

pub fn extract_payload(response: &Value) -> Result<Value, ProviderError> {
    let message = response.pointer("/choices/0/message").ok_or_else(|| {
        ProviderError::invalid_response(response, "provider response has no choices[0].message")
    })?;
    if let Some(tool_calls) = message.get("tool_calls").and_then(Value::as_array) {
        for call in tool_calls {
            if call.pointer("/function/name").and_then(Value::as_str) == Some(TOOL_NAME) {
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
    Err(ProviderError::missing_tool_call(response))
}

pub fn build_request(
    kind: ProviderKind,
    model: &str,
    system_prompt: &str,
    user_prompt: &str,
    max_output_tokens: u32,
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
            // the deprecated max_tokens. temperature is deliberately omitted:
            // several current models only accept their default sampling value.
            request["max_completion_tokens"] = json!(max_output_tokens);
        }
        ProviderKind::Openrouter => {
            // OpenRouter accepts max_tokens across its provider pool and routes
            // to providers that declare support for the parameters we send.
            request["max_tokens"] = json!(max_output_tokens);
            request["temperature"] = json!(0);
            request["provider"] = json!({"require_parameters": true});
        }
    }
    Ok(request)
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
) -> Result<OpenAiCompatible> {
    match kind {
        ProviderKind::Openai => OpenAiCompatible::new(kind, model, max_output_tokens),
        ProviderKind::Openrouter => openrouter::make(model, max_output_tokens),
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
        assert_eq!(request["temperature"], 0);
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
