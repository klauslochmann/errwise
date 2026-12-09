use anyhow::Result;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use super::{
    api_key, bridge_provider_env, build_agentic_request, build_request_for,
    build_review_request_for_profile, debug_dir, extra_headers, extract_tool_payload,
    http_client_for, insecure_tls, parameter_filter_rejected, relax_parameter_filter,
    requests_parameter_filter, thegan_api, Completion, ProviderEndpoint, ProviderError,
    ReviewProfile, ReviewProvider, ReviewScope, SamplingOptions, SendError, ToolContract,
    MAX_RESPONSE_BYTES,
};
use crate::model::ProviderKind;
use reqwest::header::HeaderMap;

/// Read a response body into a `String`, refusing to buffer past `max` bytes.
///
/// `Response::text` collects the whole body before anyone can look at it, so a
/// misbehaving endpoint can make the process grow without bound and be killed
/// before it can report why. This reads chunk by chunk and stops the moment the
/// cap is crossed, so at most one chunk over the limit is ever held. The chunk
/// boundaries are `&[u8]`, so a valid UTF-8 body whose character spans two
/// chunks is reassembled before decoding.
async fn read_body_capped(
    mut response: reqwest::Response,
    max: usize,
) -> Result<String, SendError> {
    let mut buffer: Vec<u8> = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => push_capped(&mut buffer, &chunk, max)?,
            Ok(None) => break,
            Err(error) => return Err(SendError::Transport(error)),
        }
    }
    // `Response::text` decodes lossily and `String::from_utf8_lossy` matches it,
    // so a body with a stray byte behaves exactly as it did before: the JSON
    // parse reports the real problem instead of a second decoding error.
    Ok(String::from_utf8_lossy(&buffer).into_owned())
}

/// Append one chunk, or fail once the buffer would pass `max` bytes.
///
/// Split out from [`read_body_capped`] so the bound is pinned by a unit test
/// without a 32 MB response: the cap is arithmetic, not I/O.
fn push_capped(buffer: &mut Vec<u8>, chunk: &[u8], max: usize) -> Result<(), SendError> {
    if buffer.len() + chunk.len() > max {
        return Err(SendError::TooLarge {
            limit: max,
            received: buffer.len() + chunk.len(),
        });
    }
    buffer.extend_from_slice(chunk);
    Ok(())
}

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

/// Classify a failure that produced no usable response body. A deadline is
/// reported as `Timeout` and is not retried: the same request would spend the
/// same minutes again. Everything else (DNS, connect, reset, a body that stopped
/// mid-stream) stays `Transport`, which the review loop may replay. A body past
/// the memory cap is neither: the response did arrive, and replaying it would
/// download the same oversized body, so it becomes its own kind.
fn transport_error(endpoint: &str, error: SendError) -> ProviderError {
    match error {
        SendError::Transport(inner) => {
            let message = format!("POST {endpoint}: {inner}");
            if inner.is_timeout() {
                ProviderError::timeout(message)
            } else {
                ProviderError::transport(message)
            }
        }
        SendError::TooLarge { limit, received } => {
            let mut error = ProviderError::response_too_large(limit, received);
            error.message = format!("POST {endpoint}: {}", error.message);
            error
        }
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
    /// Where to dump every request and its response, or `None` for the normal
    /// run that dumps nothing. See `ERRWISE_DEBUG_DIR`.
    debug_dir: Option<PathBuf>,
    /// Counter behind the dump file names, so a run's dumps are ordered and
    /// never overwrite each other.
    debug_seq: AtomicUsize,
    /// Whether the parameter-filter warning has been printed. A review makes one
    /// request per round, so warning every time would repeat the same sentence
    /// fifty times in one run and bury the rounds it belongs to.
    warned_parameter_filter: std::sync::atomic::AtomicBool,
}

impl OpenAiCompatible {
    pub fn new(kind: ProviderKind, model: String, sampling: SamplingOptions) -> Result<Self> {
        let (http, endpoint_record) = http_client_for(kind, insecure_tls()?)?;
        Ok(Self {
            http,
            endpoint: endpoint_record.url.clone(),
            endpoint_record,
            extra_headers: extra_headers(kind)?,
            api_key: api_key(kind)?,
            model,
            kind,
            sampling,
            debug_dir: debug_dir()?,
            debug_seq: AtomicUsize::new(0),
            warned_parameter_filter: std::sync::atomic::AtomicBool::new(false),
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
        self.post_round(body).await
    }

    async fn agentic_round_inner(
        &self,
        system_prompt: &str,
        tools: &Value,
        messages: &[Value],
    ) -> Result<Completion, ProviderError> {
        let body = build_agentic_request(
            self.kind,
            &self.model,
            system_prompt,
            tools,
            messages,
            Some(&self.sampling),
        )
        .map_err(|error| ProviderError::request(format!("build request: {error:#}")))?;
        self.post_round(body).await
    }

    /// POST a review-shaped body and turn the response into a `Completion`.
    /// Shared by a review round and a refutation round: the request differs,
    /// the transport and truncation handling do not.
    ///
    /// Truncation is detected here. A reasoning round can exhaust the provider's
    /// output default before it emits the tool call, and OpenRouter may then
    /// return a body that is not even valid JSON. Both cases become a typed
    /// `Truncated` error so the loop can react instead of replaying the same
    /// request. Errwise sends no completion cap, so this guards against the
    /// provider's own default, not ours.
    async fn post_round(&self, body: Value) -> Result<Completion, ProviderError> {
        let (status, text, sent) = self.post_raw_with_fallback(body, None).await?;
        if !status.is_success() {
            return Err(ProviderError::http(status.as_u16(), text).with_body(&sent));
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

    /// The single point every request leaves through: review rounds, tool
    /// contracts, the dedup adjudication and the health probe alike. The debug
    /// dump sits here so no call path can miss it.
    async fn send(
        &self,
        body: Value,
        timeout: Option<std::time::Duration>,
    ) -> Result<RawResponse, SendError> {
        let mut request = self.request_for(&body);
        if let Some(timeout) = timeout {
            request = request.timeout(timeout);
        }
        let id = self.debug_request(&body);
        match request.send().await {
            Ok(response) => {
                let status = response.status();
                let http_version = http_version(response.version());
                let headers = response.headers().clone();
                let body = match read_body_capped(response, MAX_RESPONSE_BYTES).await {
                    Ok(body) => body,
                    Err(error) => {
                        self.debug_send_error(id, status.as_u16(), &error);
                        return Err(error);
                    }
                };
                self.debug_response(id, status.as_u16(), http_version, &headers, &body);
                Ok(RawResponse {
                    status,
                    headers,
                    body,
                    http_version,
                })
            }
            Err(error) => {
                self.debug_failure(id, &error);
                Err(SendError::Transport(error))
            }
        }
    }

    /// Write why a response arrived but could not be used. Only the cap
    /// violation lands here today; a transport failure has its own dump.
    fn debug_send_error(&self, id: Option<usize>, status: u16, error: &SendError) {
        let (Some(dir), Some(id)) = (self.debug_dir.as_ref(), id) else {
            return;
        };
        let entry = serde_json::json!({
            "status": status,
            "transport_error": error.to_string(),
            "response_too_large": error.transport().is_none(),
        });
        write_dump(dir, &format!("{id:04}-read-error.json"), &pretty(&entry));
    }

    /// The request this client would send for `body`, without sending it. The
    /// bearer token is the normal case; when the environment already supplies an
    /// `Authorization` header, that one wins, because a gateway may expect a
    /// different credential format than a plain bearer token.
    fn request_for(&self, body: &Value) -> reqwest::RequestBuilder {
        let mut request = self.http.post(&self.endpoint).json(body);
        if !self
            .extra_headers
            .contains_key(reqwest::header::AUTHORIZATION)
        {
            request = request.bearer_auth(&self.api_key);
        }
        request
    }

    /// POST with a one-shot fallback for the parameter filter.
    ///
    /// OpenRouter rejects the whole pool when `require_parameters` is on and no
    /// endpoint advertises every parameter in the request. That is a routing
    /// refusal, not a bad request: every endpoint is filtered out before a model
    /// sees anything. Models whose endpoints omit a parameter errwise sends
    /// anyway — every gpt-6-sol endpoint omits `temperature` and
    /// `parallel_tool_calls` — are unreachable this way, and until now the only
    /// way through was to know that pinning an upstream happens to switch the
    /// filter off.
    ///
    /// So: the same request once without the filter, and only when the provider
    /// says that is what happened. A 404 for a misspelled model matches neither
    /// marker and is returned unchanged. The retry is reported on stderr because
    /// the run is no longer the one that was asked for: the provider may now
    /// drop a parameter the caller pinned.
    ///
    /// Returns the body actually sent last, so a caller can record what the
    /// accepted request looked like.
    async fn post_raw_with_fallback(
        &self,
        body: Value,
        timeout: Option<std::time::Duration>,
    ) -> Result<(reqwest::StatusCode, String, Value), ProviderError> {
        let sent = body.clone();
        let response = self
            .send(body, timeout)
            .await
            .map_err(|error| transport_error(&self.endpoint, error))?;
        if response.status.is_success()
            || !requests_parameter_filter(&sent)
            || !parameter_filter_rejected(&response.body)
        {
            return Ok((response.status, response.body, sent));
        }
        let mut relaxed = sent.clone();
        relax_parameter_filter(&mut relaxed);
        if !self.warned_parameter_filter.swap(true, Ordering::Relaxed) {
            eprintln!(
                "errwise: warning: {} refused the request because no endpoint advertises every \
                 parameter it carries; retrying once per request with the parameter filter off, \
                 so the provider may drop a parameter that was pinned. This is reported once \
                 per run.",
                self.endpoint
            );
        }
        let response = self
            .send(relaxed.clone(), timeout)
            .await
            .map_err(|error| transport_error(&self.endpoint, error))?;
        Ok((response.status, response.body, relaxed))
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
    ) -> Result<RawResponse, SendError> {
        self.send(body, Some(timeout)).await
    }

    /// Write the request about to be sent and return its dump id, or `None`
    /// when no dump was asked for.
    ///
    /// The dump carries the URL, the body and the header *names*, never a
    /// credential: the bearer token and an `Authorization` header from the
    /// environment are both replaced by a note. So a dump directory can be
    /// attached to a bug report without leaking a key.
    fn debug_request(&self, body: &Value) -> Option<usize> {
        let dir = self.debug_dir.as_ref()?;
        let id = self.debug_seq.fetch_add(1, Ordering::Relaxed) + 1;
        let authorization = if self
            .extra_headers
            .contains_key(reqwest::header::AUTHORIZATION)
        {
            "<redacted: from the environment>"
        } else {
            "<redacted: bearer token>"
        };
        let entry = serde_json::json!({
            "url": self.endpoint,
            "method": "POST",
            "authorization": authorization,
            "extra_header_names": header_names(&self.extra_headers),
            "body": body,
        });
        write_dump(dir, &format!("{id:04}-request.json"), &pretty(&entry));
        Some(id)
    }

    /// Write the response that arrived. A failed write is a warning to stderr:
    /// a debugging aid must never end a run.
    fn debug_response(
        &self,
        id: Option<usize>,
        status: u16,
        version: Option<&'static str>,
        headers: &HeaderMap,
        body: &str,
    ) {
        let (Some(dir), Some(id)) = (self.debug_dir.as_ref(), id) else {
            return;
        };
        // A rejection is exactly the body that has to be readable, and those are
        // JSON. Anything else is kept verbatim.
        let body = match serde_json::from_str::<Value>(body) {
            Ok(value) => value,
            Err(_) => Value::String(body.to_string()),
        };
        let entry = serde_json::json!({
            "status": status,
            "http_version": version,
            "headers": header_map_json(headers),
            "body": body,
        });
        write_dump(dir, &format!("{id:04}-response.json"), &pretty(&entry));
    }

    /// Write why the request never got an answer: a DNS failure, a refused
    /// connection, a timeout. Without this a dump directory would be silent
    /// exactly when a transport failure is what needs explaining.
    fn debug_failure(&self, id: Option<usize>, error: &reqwest::Error) {
        let (Some(dir), Some(id)) = (self.debug_dir.as_ref(), id) else {
            return;
        };
        let entry = serde_json::json!({
            "transport_error": format!("{error}"),
            "debug": format!("{error:?}"),
            "is_timeout": error.is_timeout(),
            "is_connect": error.is_connect(),
        });
        write_dump(
            dir,
            &format!("{id:04}-transport-error.json"),
            &pretty(&entry),
        );
    }

    async fn post(&self, body: Value) -> Result<Value, ProviderError> {
        let (status, text, sent) = self.post_raw_with_fallback(body, None).await?;
        if !status.is_success() {
            return Err(ProviderError::http(status.as_u16(), text).with_body(&sent));
        }
        serde_json::from_str(&text)
            .map_err(|error| ProviderError::invalid_json(text, error).with_body(&sent))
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

    async fn agentic_round(
        &self,
        system_prompt: &str,
        tools: &Value,
        messages: &[Value],
    ) -> Result<Completion, ProviderError> {
        self.agentic_round_inner(system_prompt, tools, messages)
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

    fn thegan_provider(&self) -> Option<thegan::agent::Provider> {
        bridge_provider_env(self.kind);
        // The reasoning choices are errwise's (`--reasoning-effort`,
        // `--no-reasoning`); Thegan reads its own variables, so they are handed
        // over here, at the one moment the provider is built.
        if let Some(effort) = &self.sampling.reasoning_effort {
            std::env::set_var(thegan::agent::REASONING_EFFORT_ENV, effort);
        }
        match self.sampling.reasoning_enabled {
            Some(false) => std::env::set_var(thegan::agent::REASONING_ENV, "off"),
            Some(true) => std::env::set_var(thegan::agent::REASONING_ENV, "on"),
            None => {}
        }
        Some(thegan::agent::Provider::new(
            thegan_api(self.kind),
            &self.api_key,
            &self.model,
        ))
    }
}

/// The HTTP version as a number: `1.1` or `2`. A proxy that downgrades HTTP/2 is
/// worth seeing, and the status code does not carry it.
fn http_version(version: reqwest::Version) -> Option<&'static str> {
    match version {
        reqwest::Version::HTTP_09 => Some("0.9"),
        reqwest::Version::HTTP_10 => Some("1.0"),
        reqwest::Version::HTTP_11 => Some("1.1"),
        reqwest::Version::HTTP_2 => Some("2"),
        reqwest::Version::HTTP_3 => Some("3"),
        _ => None,
    }
}

/// Pretty JSON with a trailing newline, so a dump file is a text file rather
/// than one long line.
fn pretty(value: &Value) -> String {
    let mut text = serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string());
    text.push('\n');
    text
}

/// Sorted, lowercased header names. The shape is the one `run.json` already
/// records for the extra headers: a dump names a header but never shows a value.
fn header_names(headers: &HeaderMap) -> Vec<String> {
    let mut names: Vec<String> = headers
        .keys()
        .map(|name| name.as_str().to_string())
        .collect();
    names.sort();
    names.dedup();
    names
}

/// Every response header. A response header is a server's answer, not a
/// credential the client sent, so these are kept in full — a gateway usually
/// explains itself in one of them.
fn header_map_json(headers: &HeaderMap) -> Value {
    let mut object = serde_json::Map::new();
    for (name, value) in headers {
        let value = value.to_str().unwrap_or("<not valid UTF-8>").to_string();
        match object.get_mut(name.as_str()) {
            // A repeated header (a proxy chain) becomes a list rather than the
            // last value silently winning.
            Some(existing) => {
                let list = match existing {
                    Value::Array(list) => list,
                    other => {
                        let first = other.take();
                        *other = Value::Array(vec![first]);
                        other.as_array_mut().expect("just made an array")
                    }
                };
                list.push(Value::String(value));
            }
            None => {
                object.insert(name.as_str().to_string(), Value::String(value));
            }
        }
    }
    Value::Object(object)
}

/// Write one dump file, creating the directory on first use.
///
/// A dump that cannot be written warns and is otherwise ignored: the flag is a
/// diagnostic, so a full disk or a typo in the path must not turn a review into
/// a failed run.
fn write_dump(dir: &Path, name: &str, text: &str) {
    if let Err(error) = std::fs::create_dir_all(dir) {
        eprintln!("errwise: warning: cannot create {}: {error}", dir.display());
        return;
    }
    let path = dir.join(name);
    if let Err(error) = std::fs::write(&path, text) {
        eprintln!("errwise: warning: cannot write {}: {error}", path.display());
    }
}

#[cfg(test)]
mod tests {
    use super::{push_capped, SendError};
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

    #[test]
    fn a_body_past_the_cap_is_stopped_rather_than_buffered() {
        // The cap is arithmetic, so it is pinned without a 32 MB response: a
        // chunk that would cross the limit is refused, and the buffer keeps
        // whatever arrived before it.
        let mut buffer = b"1234".to_vec();
        let error = push_capped(&mut buffer, b"56789", 8).unwrap_err();
        assert_eq!(buffer, b"1234");
        assert!(
            matches!(
                error,
                SendError::TooLarge {
                    limit: 8,
                    received: 9
                }
            ),
            "unexpected error: {error}"
        );
        // A chunk that lands exactly on the limit is accepted: the bound is
        // inclusive.
        push_capped(&mut buffer, b"5678", 8).unwrap();
        assert_eq!(buffer, b"12345678");
    }

    #[test]
    fn a_capped_body_is_not_reported_as_a_transport_failure() {
        // Retrying a body past the cap would download the same oversized body,
        // so it must not be classified as retryable `Transport`; and it is not
        // a malformed body either.
        let error = SendError::TooLarge {
            limit: 100,
            received: 101,
        };
        assert!(!error.is_timeout());
        assert!(!error.is_connect());
        assert!(error.transport().is_none());
        assert!(error.to_string().contains("100-byte cap"));
    }
}
