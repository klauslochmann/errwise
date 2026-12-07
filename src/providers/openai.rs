use anyhow::Result;
use serde_json::Value;

use super::{
    api_key, build_request_for, build_review_request_for_profile, endpoint_record, extra_headers,
    extract_tool_payload, http_client_for, Completion, ProviderEndpoint, ProviderError,
    ReviewProfile, ReviewProvider, ReviewScope, SamplingOptions, ToolContract,
};
use crate::model::ProviderKind;
use reqwest::header::HeaderMap;

/// One response as it arrived, before any interpretation. `reqwest::StatusCode`
/// keeps the numeric code, the reason phrase and the HTTP version available
/// without a second parse of the raw bytes.
#[derive(Debug, Clone)]
pub struct RawResponse {
    pub status: reqwest::StatusCode,
    pub headers: HeaderMap,
    pub body: String,
    /// HTTP version as a number: 1.1 or 2. A proxy that downgrades HTTP/2 is
    /// worth seeing in a health report, and the status code does not carry it.
    pub http_version: Option<&'static str>,
}

impl RawResponse {
    /// The first value of a response header, if present. Used for the
    /// diagnostics a gateway attaches: `x-request-id`, `retry-after`, `cf-ray`.
    pub fn header(&self, name: &str) -> Option<String> {
        self.headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string)
    }

    /// The response headers that are worth reporting: request ids and rate-limit
    /// state. Everything else is noise in an error message.
    pub fn notable_headers(&self) -> Vec<(String, String)> {
        const NAMES: [&str; 10] = [
            "x-request-id",
            "request-id",
            "x-amzn-requestid",
            "cf-ray",
            "x-ratelimit-limit-requests",
            "x-ratelimit-remaining-requests",
            "x-ratelimit-reset-requests",
            "retry-after",
            "www-authenticate",
            "server",
        ];
        let mut found: Vec<(String, String)> = Vec::new();
        for name in NAMES {
            if let Some(value) = self.header(name) {
                found.push((name.to_string(), value));
            }
        }
        found
    }
}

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
/// which the review loop may replay.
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
    /// Endpoint and header-name record of this client, for `run.json`. Header
    /// *values* are deliberately not part of it.
    endpoint_record: ProviderEndpoint,
    /// The extra headers themselves, so `post_raw` can tell whether the caller
    /// supplied their own `Authorization`. Values never leave this struct.
    extra_headers: HeaderMap,
    api_key: String,
    model: String,
    kind: ProviderKind,
    sampling: SamplingOptions,
}

impl OpenAiCompatible {
    pub fn new(kind: ProviderKind, model: String, sampling: SamplingOptions) -> Result<Self> {
        let endpoint_record = endpoint_record(kind)?;
        Ok(Self {
            http: http_client_for(kind)?,
            endpoint: endpoint_record.url.clone(),
            endpoint_record,
            extra_headers: extra_headers(kind)?,
            api_key: api_key(kind)?,
            model,
            kind,
            sampling,
        })
    }

    /// Where this client sends its requests and which extra headers it will
    /// carry. Used to record a run; never exposes a header value.
    pub fn endpoint_record(&self) -> &ProviderEndpoint {
        &self.endpoint_record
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

    /// One review round. The response is *not* parsed here: the caller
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
    async fn review_round_inner(&self, messages: &[Value]) -> Result<Completion, ProviderError> {
        self.review_round_with_profile_inner(messages, &ReviewScope::default().profile())
            .await
    }

    async fn review_round_with_profile_inner(
        &self,
        messages: &[Value],
        profile: &ReviewProfile,
    ) -> Result<Completion, ProviderError> {
        let body = build_review_request_for_profile(
            self.kind,
            &self.model,
            messages,
            Some(&self.sampling),
            profile,
        )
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
                    "finish_reason={} on a review round",
                    metadata.finish_reason.as_deref().unwrap_or("length")
                ),
            ));
        }
        Ok(Self::completion(value, Value::Null, &self.model))
    }

    /// The request this client would send for `body`, without sending it. The
    /// bearer token is the normal case; when the environment already supplies
    /// an `Authorization` header, that one wins, because a gateway may expect a
    /// different credential format than a plain bearer token.
    fn request_for(&self, body: Value) -> reqwest::RequestBuilder {
        let mut request = self.http.post(&self.endpoint).json(&body);
        if !self
            .extra_headers
            .contains_key(reqwest::header::AUTHORIZATION)
        {
            request = request.bearer_auth(&self.api_key);
        }
        request
    }

    async fn post_raw(&self, body: Value) -> Result<(reqwest::StatusCode, String), ProviderError> {
        let response =
            self.request_for(body).send().await.map_err(|error| {
                transport_error(format!("POST {}: {error}", self.endpoint), &error)
            })?;
        let status = response.status();
        let text = response
            .text()
            .await
            .map_err(|error| transport_error(format!("read provider response: {error}"), &error))?;
        Ok((status, text))
    }

    /// One request, returned as it arrived: status, response headers and body,
    /// with nothing interpreted.
    ///
    /// This is what the health check needs. `post_raw` folds a transport failure
    /// into a typed `ProviderError`, which loses the `reqwest` error that
    /// distinguishes a DNS failure from a refused connection from a TLS
    /// problem; the health report has to name that difference. The timeout is
    /// per request and deliberately shorter than the review deadline: a health
    /// check that hangs for ten minutes is not a health check.
    pub async fn post_health(
        &self,
        body: Value,
        timeout: std::time::Duration,
    ) -> Result<RawResponse, reqwest::Error> {
        let response = self.request_for(body).timeout(timeout).send().await?;
        let status = response.status();
        let http_version = match response.version() {
            reqwest::Version::HTTP_09 => Some("0.9"),
            reqwest::Version::HTTP_10 => Some("1.0"),
            reqwest::Version::HTTP_11 => Some("1.1"),
            reqwest::Version::HTTP_2 => Some("2"),
            reqwest::Version::HTTP_3 => Some("3"),
            _ => None,
        };
        let headers = response.headers().clone();
        let body = response.text().await?;
        Ok(RawResponse {
            status,
            headers,
            body,
            http_version,
        })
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
    async fn submit_contract(
        &self,
        contract: &ToolContract,
        user_prompt: &str,
    ) -> Result<Completion, ProviderError> {
        self.submit_via_contract(contract, user_prompt).await
    }

    async fn review_round(&self, messages: &[Value]) -> Result<Completion, ProviderError> {
        self.review_round_inner(messages).await
    }

    async fn review_round_with_profile(
        &self,
        messages: &[Value],
        profile: &ReviewProfile,
    ) -> Result<Completion, ProviderError> {
        self.review_round_with_profile_inner(messages, profile)
            .await
    }

    fn name(&self) -> &'static str {
        self.kind.as_str()
    }

    fn model(&self) -> &str {
        &self.model
    }

    fn endpoint_record(&self) -> Option<&ProviderEndpoint> {
        Some(&self.endpoint_record)
    }
}

#[cfg(test)]
mod tests {
    use crate::providers::extract_any_tool_call;

    #[test]
    fn error_type_is_used_for_missing_tool_calls() {
        let response = serde_json::json!({
            "choices": [{"message": {"content": "{\"findings\":[]}"}}]
        });
        let error = extract_any_tool_call(&response).unwrap_err();
        assert_eq!(error.kind, super::super::ProviderErrorKind::MissingToolCall);
        assert!(error.response.is_some());
    }
}
