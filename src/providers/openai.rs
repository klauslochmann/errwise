use anyhow::Result;
use serde_json::Value;

use super::{
    api_key, build_exploration_request, build_request_for, build_request_with, endpoint,
    extract_payload, extract_tool_payload, http_client, Completion, ProviderError, ReviewProvider,
    SamplingOptions, ToolContract, SYSTEM_PROMPT,
};
use crate::model::ProviderKind;

pub struct OpenAiCompatible {
    http: reqwest::Client,
    endpoint: String,
    api_key: String,
    model: String,
    kind: ProviderKind,
    max_output_tokens: u32,
    sampling: SamplingOptions,
}

impl OpenAiCompatible {
    pub fn new(
        kind: ProviderKind,
        model: String,
        max_output_tokens: u32,
        sampling: SamplingOptions,
    ) -> Result<Self> {
        Ok(Self {
            http: http_client()?,
            endpoint: endpoint(kind),
            api_key: api_key(kind)?,
            model,
            kind,
            max_output_tokens,
            sampling,
        })
    }

    async fn submit_inner(&self, user_prompt: &str) -> Result<Completion, ProviderError> {
        let body = build_request_with(
            self.kind,
            &self.model,
            SYSTEM_PROMPT,
            user_prompt,
            self.max_output_tokens,
            Some(&self.sampling),
        )
        .map_err(|error| ProviderError::request(format!("build request: {error:#}")))?;
        self.send(body).await
    }

    /// Run one call under an arbitrary tool contract. The same transport, key
    /// and sampling policy as a review call, but a different system prompt and
    /// tool: this is how the dedup adjudication reaches the model without ever
    /// gaining the ability to submit a finding.
    ///
    /// Deliberately not named `submit_contract`: that is the trait method, and
    /// an inherent method would shadow the trait only for concrete calls, not
    /// for calls through `&dyn ReviewProvider`.
    async fn submit_via_contract(
        &self,
        contract: &ToolContract,
        user_prompt: &str,
    ) -> Result<Completion, ProviderError> {
        let body = build_request_for(
            self.kind,
            &self.model,
            contract,
            user_prompt,
            self.max_output_tokens,
            Some(&self.sampling),
        )
        .map_err(|error| ProviderError::request(format!("build request: {error:#}")))?;
        let value = self.post(body).await?;
        let payload = extract_tool_payload(&value, contract.tool_name)?;
        Ok(Self::completion(value, payload, &self.model))
    }

    async fn send(&self, body: Value) -> Result<Completion, ProviderError> {
        let value = self.post(body).await?;
        let payload = extract_payload(&value)?;
        Ok(Self::completion(value, payload, &self.model))
    }

    /// One exploration round. The response is *not* parsed here: the caller
    /// dispatches on the tool name, because this request legitimately offers
    /// more than one tool. Only the transport and the usage accounting are
    /// shared with a review call.
    async fn explore_round(&self, messages: &[Value]) -> Result<Completion, ProviderError> {
        let body = build_exploration_request(
            self.kind,
            &self.model,
            messages,
            self.max_output_tokens,
            Some(&self.sampling),
        )
        .map_err(|error| ProviderError::request(format!("build request: {error:#}")))?;
        let value = self.post(body).await?;
        Ok(Self::completion(value, Value::Null, &self.model))
    }

    async fn post(&self, body: Value) -> Result<Value, ProviderError> {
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
        serde_json::from_str(&text).map_err(|error| ProviderError::invalid_json(text, error))
    }

    fn completion(value: Value, payload: Value, fallback_model: &str) -> Completion {
        Completion {
            payload,
            usage: value.get("usage").cloned(),
            model: value
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or(fallback_model)
                .to_string(),
            metadata: super::ResponseMetadata::from_response(&value),
            raw_response: value,
        }
    }
}

#[async_trait::async_trait]
impl ReviewProvider for OpenAiCompatible {
    async fn submit(&self, user_prompt: &str) -> Result<Completion, ProviderError> {
        self.submit_inner(user_prompt).await
    }

    async fn submit_contract(
        &self,
        contract: &ToolContract,
        user_prompt: &str,
    ) -> Result<Completion, ProviderError> {
        self.submit_via_contract(contract, user_prompt).await
    }

    async fn explore(&self, messages: &[Value]) -> Result<Completion, ProviderError> {
        self.explore_round(messages).await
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
