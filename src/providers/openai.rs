use anyhow::Result;
use serde_json::Value;

use super::{
    api_key, build_exploration_request, build_request_for, build_request_with, endpoint,
    extract_payload, extract_tool_payload, http_client, Completion, ProviderError, ReviewProvider,
    SamplingOptions, ToolContract, SYSTEM_PROMPT,
};
use crate::model::ProviderKind;

/// Heuristic: a JSON body that does not parse and does not end like a completed
/// object (no closing brace, or an unterminated string) is a cut-off response
/// rather than a provider that speaks a different shape. Used only to pick
/// between the `Truncated` and `InvalidJson` error kinds; both fail the round.
fn looks_truncated(body: &str) -> bool {
    let trimmed = body.trim_end();
    if trimmed.is_empty() {
        return true;
    }
    let balanced_braces = trimmed.matches('{').count() == trimmed.matches('}').count();
    let odd_quotes = trimmed.matches('"').count() % 2 != 0;
    !balanced_braces || odd_quotes
}

/// Classify a reqwest failure. A deadline is reported as `Timeout` and is not
/// retried: the same request would spend the same minutes again. Everything
/// else (DNS, connect, reset, a body that stopped mid-stream) stays `Transport`,
/// which the agentic loop may replay.
fn transport_error(message: String, error: &reqwest::Error) -> ProviderError {
    if error.is_timeout() {
        ProviderError::timeout(message)
    } else {
        ProviderError::transport(message)
    }
}

/// Test-only re-export so the truncation heuristic can be exercised from the
/// review module without widening the public surface.
#[cfg(test)]
pub(crate) fn looks_truncated_for_test(body: &str) -> bool {
    looks_truncated(body)
}

pub struct OpenAiCompatible {
    http: reqwest::Client,
    endpoint: String,
    api_key: String,
    model: String,
    kind: ProviderKind,
    sampling: SamplingOptions,
}

impl OpenAiCompatible {
    pub fn new(kind: ProviderKind, model: String, sampling: SamplingOptions) -> Result<Self> {
        Ok(Self {
            http: http_client()?,
            endpoint: endpoint(kind),
            api_key: api_key(kind)?,
            model,
            kind,
            sampling,
        })
    }

    async fn submit_inner(&self, user_prompt: &str) -> Result<Completion, ProviderError> {
        let body = build_request_with(
            self.kind,
            &self.model,
            SYSTEM_PROMPT,
            user_prompt,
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
    ///
    /// Truncation is detected here. A reasoning round can exhaust the provider's
    /// output default before it emits the tool call, and OpenRouter may then
    /// return a body that is not even valid JSON. Both cases become a typed
    /// `Truncated` error so the loop can react instead of replaying the same
    /// request. Errwise sends no completion cap, so this guards against the
    /// provider's own default, not ours.
    async fn explore_round(&self, messages: &[Value]) -> Result<Completion, ProviderError> {
        let body =
            build_exploration_request(self.kind, &self.model, messages, Some(&self.sampling))
                .map_err(|error| ProviderError::request(format!("build request: {error:#}")))?;
        let (status, text) = self.post_raw(body).await?;
        if !status.is_success() {
            return Err(ProviderError::http(status.as_u16(), text));
        }
        let value: Value = match serde_json::from_str(&text) {
            Ok(value) => value,
            Err(error) => {
                // A cut-off response cannot be parsed. If the stream stopped at
                // the output budget, the body is a prefix of a JSON object; if
                // it stopped early for another reason, the buffer is short too.
                // Either way the caller has nothing to dispatch on.
                if looks_truncated(&text) {
                    return Err(ProviderError::truncated(
                        &Value::Null,
                        format!("response body did not parse and looks cut off: {error}"),
                    ));
                }
                return Err(ProviderError::invalid_json(text, error));
            }
        };
        let metadata = super::ResponseMetadata::from_response(&value);
        if metadata.truncated() {
            return Err(ProviderError::truncated(
                &value,
                format!(
                    "finish_reason={} on an exploration round",
                    metadata.finish_reason.as_deref().unwrap_or("length")
                ),
            ));
        }
        Ok(Self::completion(value, Value::Null, &self.model))
    }

    async fn post_raw(&self, body: Value) -> Result<(reqwest::StatusCode, String), ProviderError> {
        let response = self
            .http
            .post(&self.endpoint)
            .bearer_auth(&self.api_key)
            .json(&body)
            .send()
            .await
            .map_err(|error| transport_error(format!("POST {}: {error}", self.endpoint), &error))?;
        let status = response.status();
        let text = response
            .text()
            .await
            .map_err(|error| transport_error(format!("read provider response: {error}"), &error))?;
        Ok((status, text))
    }

    async fn post(&self, body: Value) -> Result<Value, ProviderError> {
        let (status, text) = self.post_raw(body).await?;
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
