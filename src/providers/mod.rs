mod openai;
mod openrouter;

pub use openai::OpenAiCompatible;

use std::time::Duration;

use anyhow::Result;
use serde_json::{json, Value};

use crate::model::ProviderKind;
use crate::validate::FINDING_SCHEMA;

pub const TOOL_NAME: &str = "submit_findings";
pub const SYSTEM_PROMPT: &str = include_str!("../../prompts/system.md");

#[derive(Debug, Clone)]
pub struct Completion {
    pub payload: Value,
    pub usage: Option<Value>,
    pub model: String,
}

#[async_trait::async_trait]
pub trait ReviewProvider: Send + Sync {
    async fn submit(&self, user_prompt: &str) -> Result<Completion>;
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

pub fn extract_payload(response: &Value) -> Result<Value> {
    let message = response
        .pointer("/choices/0/message")
        .ok_or_else(|| anyhow::anyhow!("provider response has no choices[0].message"))?;
    if let Some(tool_calls) = message.get("tool_calls").and_then(Value::as_array) {
        for call in tool_calls {
            if call.pointer("/function/name").and_then(Value::as_str) == Some(TOOL_NAME) {
                let arguments = call
                    .pointer("/function/arguments")
                    .and_then(Value::as_str)
                    .ok_or_else(|| anyhow::anyhow!("tool call has no string arguments"))?;
                return serde_json::from_str(arguments).map_err(|error| {
                    anyhow::anyhow!("tool arguments are not valid JSON: {error}")
                });
            }
        }
    }
    Err(anyhow::anyhow!(
        "provider did not call {TOOL_NAME}; refusing to parse free-form output"
    ))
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
    fn refuses_free_form_content() {
        let response = serde_json::json!({
            "choices": [{"message": {"content": "{\"findings\":[]}"}}]
        });
        assert!(extract_payload(&response).is_err());
    }
}
