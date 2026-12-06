use anyhow::Result;
use serde_json::Value;

use super::{
    api_key, endpoint, extract_payload, http_client, Completion, ProviderError, ReviewProvider,
    SYSTEM_PROMPT,
};
use crate::model::ProviderKind;

pub struct OpenAiCompatible {
    http: reqwest::Client,
    endpoint: String,
    api_key: String,
    model: String,
    kind: ProviderKind,
    max_output_tokens: u32,
}

impl OpenAiCompatible {
    pub fn new(kind: ProviderKind, model: String, max_output_tokens: u32) -> Result<Self> {
        Ok(Self {
            http: http_client()?,
            endpoint: endpoint(kind),
            api_key: api_key(kind)?,
            model,
            kind,
            max_output_tokens,
        })
    }

    async fn submit_inner(&self, user_prompt: &str) -> Result<Completion, ProviderError> {
        let body = super::build_request(
            self.kind,
            &self.model,
            SYSTEM_PROMPT,
            user_prompt,
            self.max_output_tokens,
        )
        .map_err(|error| ProviderError::request(format!("build request: {error:#}")))?;
        let response = self
            .http
            .post(&self.endpoint)
            .bearer_auth(&self.api_key)
            .json(&body)
            .send()
            .await
            .map_err(|error| ProviderError::request(format!("POST {}: {error}", self.endpoint)))?;
        let status = response.status();
        let text = response
            .text()
            .await
            .map_err(|error| ProviderError::request(format!("read provider response: {error}")))?;
        if !status.is_success() {
            return Err(ProviderError::http(status.as_u16(), text));
        }
        let value: Value = serde_json::from_str(&text)
            .map_err(|error| ProviderError::invalid_json(text, error))?;
        let payload = extract_payload(&value)?;
        Ok(Completion {
            payload,
            usage: value.get("usage").cloned(),
            model: value
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or(&self.model)
                .to_string(),
            raw_response: value,
        })
    }
}

#[async_trait::async_trait]
impl ReviewProvider for OpenAiCompatible {
    async fn submit(&self, user_prompt: &str) -> Result<Completion, ProviderError> {
        self.submit_inner(user_prompt).await
    }

    fn name(&self) -> &'static str {
        self.kind.as_str()
    }

    fn model(&self) -> &str {
        &self.model
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_type_is_used_for_missing_tool_calls() {
        let response = serde_json::json!({
            "choices": [{"message": {"content": "{\"findings\":[]}"}}]
        });
        let error = extract_payload(&response).unwrap_err();
        assert_eq!(error.kind, super::super::ProviderErrorKind::MissingToolCall);
        assert!(error.response.is_some());
    }
}
