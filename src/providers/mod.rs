mod openai;
mod openrouter;

pub use openai::OpenAiCompatible;

use std::fmt;
use std::time::Duration;

use anyhow::{bail, Result};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::model::ProviderKind;
use crate::scope::{ReviewProfile, ReviewScope};

pub const TOOL_NAME: &str = "submit_findings";
/// The second, independent model contract: identity of two findings, never
/// severity. Kept in its own tool so a dedup call can never submit a finding.
pub const DEDUP_TOOL_NAME: &str = "submit_verdicts";
pub const DEDUP_SYSTEM_PROMPT: &str = include_str!("../../prompts/dedup.md");
pub const DEDUP_SCHEMA: &str = include_str!("../../schemas/dedup.schema.json");
/// The schema a curation call submits its rule set against.
pub const CURATION_SCHEMA: &str = include_str!("../../schemas/rules.schema.json");
/// The schema the reduce step of a batched curation submits against: rules
/// that cite candidate rules, never observations.
pub const CURATION_REDUCE_SCHEMA: &str = include_str!("../../schemas/curation-reduce.schema.json");
/// The `questions` property of a call that writes the final rule set.
pub const CURATION_QUESTIONS_SCHEMA: &str =
    include_str!("../../schemas/curation-questions.schema.json");
/// The third, independent model contract: the adversarial counter-check of a
/// blocking finding. Kept in its own tool so a refutation call can never submit
/// a finding or a severity.
pub const REFUTE_TOOL_NAME: &str = "submit_refutation";
pub const REFUTE_SYSTEM_PROMPT: &str = include_str!("../../prompts/refute.md");
pub const REFUTE_SCHEMA: &str = include_str!("../../schemas/refutation.schema.json");
/// The damage classification of one finding: which of a few fixed kinds of
/// harm it does in normal use. Its own tool, so the call can never submit a
/// finding, a verdict or a severity.
pub const DAMAGE_TOOL_NAME: &str = "submit_damage";
pub const DAMAGE_SYSTEM_PROMPT: &str = include_str!("../../prompts/damage.md");
pub const DAMAGE_SCHEMA: &str = include_str!("../../schemas/damage.schema.json");
pub const VERIFY_TOOL_NAME: &str = "submit_verification";
pub const VERIFY_SYSTEM_PROMPT: &str = include_str!("../../prompts/verify.md");
pub const INTEGRATE_SYSTEM_PROMPT: &str = include_str!("../../prompts/integrate.md");
pub const VERIFY_SCHEMA: &str = include_str!("../../schemas/verification.schema.json");

// The one prompt without a scope suffix: grouping a repository's files does not
// vary with the error-handling/reliability vocabulary.
pub const UNITS_SCHEMA: &str = include_str!("../../schemas/units.schema.json");
/// The read-only tools of a review round. They are deliberately three separate
/// tools with flat, required arguments: a model that
/// has to fill a line range can be validated against a schema, while a free
/// "query" string would need an interpreter and could not be bounded.
pub const READ_FILE_TOOL_NAME: &str = "read_file";
pub const LIST_FILES_TOOL_NAME: &str = "list_files";
pub const SEARCH_TOOL_NAME: &str = "search";
/// The default error-handling prompt. Kept under this name because older
/// callers and tests use it; scope-specific code goes through `ReviewProfile`.
pub const REVIEW_SYSTEM_PROMPT: &str = include_str!("../../prompts/review-error-handling.md");
pub const READ_FILE_SCHEMA: &str = include_str!("../../schemas/read-file.schema.json");
pub const LIST_FILES_SCHEMA: &str = include_str!("../../schemas/list-files.schema.json");
pub const SEARCH_SCHEMA: &str = include_str!("../../schemas/search.schema.json");
const MAX_ERROR_TEXT_CHARS: usize = 262_144;

/// The largest provider response body errwise will buffer.
///
/// A chat completion is a few kilobytes; a reasoning model with a large tool
/// call reaches a few hundred kilobytes. Anything near this bound is a
/// misbehaving or hostile endpoint, and buffering it unbounded would let the
/// process be killed by an OOM before it could report why the call failed. The
/// read is aborted the moment the cap is crossed, so at most one chunk over the
/// limit is ever held.
pub const MAX_RESPONSE_BYTES: usize = 32 * 1024 * 1024;

/// Why [`OpenAiCompatible::send`] produced no usable response.
///
/// The body cap is noticed while reading the stream, and `reqwest::Error` has no
/// public constructor, so the cap violation cannot be shaped as one. This type
/// carries either a transport failure or the cap violation, so the two callers
/// can translate it the way they need: the health check keeps the underlying
/// `reqwest::Error` for its DNS/TLS classification, and the review path turns a
/// cap violation into [`ProviderErrorKind::ResponseTooLarge`].
#[derive(Debug)]
pub enum SendError {
    /// The request never produced a usable response: connect, TLS, the
    /// connection broke mid-body, or the deadline passed.
    Transport(reqwest::Error),
    /// The body crossed [`MAX_RESPONSE_BYTES`] and the read was stopped.
    TooLarge { limit: usize, received: usize },
}

impl SendError {
    /// Whether the underlying transport failure was a deadline. A cap violation
    /// is never a timeout.
    pub fn is_timeout(&self) -> bool {
        matches!(self, Self::Transport(error) if error.is_timeout())
    }

    /// Whether the transport failed while establishing the connection.
    pub fn is_connect(&self) -> bool {
        matches!(self, Self::Transport(error) if error.is_connect())
    }

    /// The transport failure, when there was one. `None` for a cap violation,
    /// which is not a transport problem.
    pub fn transport(&self) -> Option<&reqwest::Error> {
        match self {
            Self::Transport(error) => Some(error),
            Self::TooLarge { .. } => None,
        }
    }
}

impl fmt::Display for SendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            // The transport text is reported verbatim, exactly as a bare
            // `reqwest::Error` was before, so live-log lines do not change.
            Self::Transport(error) => write!(f, "{error}"),
            Self::TooLarge { limit, received } => write!(
                f,
                "response body exceeded the {limit}-byte cap ({received} bytes read before the read was stopped)"
            ),
        }
    }
}

impl std::error::Error for SendError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Transport(error) => Some(error),
            Self::TooLarge { .. } => None,
        }
    }
}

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
    /// The call never produced a response: the connection failed, the body
    /// could not be read, or the body did not decode. Unlike `Request` (a
    /// request this program built wrong) or `InvalidJson` (a body the provider
    /// sent wrong), this says nothing about the request: the identical request
    /// may well succeed on the next attempt, so the loop is allowed to retry it
    /// instead of failing a review that may already have read twenty files.
    Transport,
    /// The call produced no answer within the client deadline. A reasoning
    /// model can spend minutes on one round, so this is reported separately
    /// from a broken connection and is deliberately *not* retried: replaying
    /// the identical request would burn the same deadline again.
    Timeout,
    HttpStatus,
    InvalidJson,
    InvalidResponse,
    MissingToolCall,
    InvalidToolArguments,
    /// The provider stopped because the output budget ran out. A reasoning
    /// model can spend every completion token on reasoning and never reach the
    /// tool call, so the payload looks like a missing tool call but the cause is
    /// truncation. Kept distinct so the loop can react (shrink the conversation
    /// or raise the budget) instead of replaying the same doomed request.
    Truncated,
    /// The response body exceeded the in-memory cap before it could be parsed.
    /// Distinct from `Transport` because retrying would download the same
    /// oversized body again, and from `InvalidJson` because the body is not
    /// malformed — it is simply larger than errwise will buffer.
    ResponseTooLarge,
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
    /// The request body that produced this error, present only when
    /// `ERRWISE_DEBUG_DIR` asked for a dump. Never sent to a provider, and
    /// never written to `run.json`: the dump on disk already has it, and a run
    /// artifact must not grow by a payload because a diagnostic was on.
    #[serde(skip)]
    pub request_body: Option<Box<Value>>,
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
            request_body: None,
        }
    }

    pub fn transport(message: impl Into<String>) -> Self {
        Self {
            kind: ProviderErrorKind::Transport,
            message: message.into(),
            http_status: None,
            response: None,
            response_text: None,
            usage: None,
            metadata: None,
            request_body: None,
        }
    }

    pub fn timeout(message: impl Into<String>) -> Self {
        Self {
            kind: ProviderErrorKind::Timeout,
            message: message.into(),
            http_status: None,
            response: None,
            response_text: None,
            usage: None,
            metadata: None,
            request_body: None,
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
            request_body: None,
        }
    }

    /// The HTTP failure inside a Thegan loop error, which Thegan renders as
    /// `"<provider> <status> <reason>: <body>"`. `None` for anything else — a
    /// transport failure, a budget, a refusal — which has no status to report.
    pub fn from_thegan_error(text: &str) -> Option<Self> {
        let (_, rest) = text.split_once(' ')?;
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        if digits.len() != 3 {
            return None;
        }
        let status: u16 = digits.parse().ok()?;
        let body = rest.split_once(": ").map_or("", |(_, body)| body);
        Some(Self::http(status, body.to_string()))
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
            request_body: None,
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
            request_body: None,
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
            request_body: None,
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
            request_body: None,
        }
    }

    /// The response was cut off by the output budget. Carries the raw response
    /// and its usage so a billed truncation is still recorded.
    pub fn truncated(response: &Value, detail: impl fmt::Display) -> Self {
        Self {
            kind: ProviderErrorKind::Truncated,
            message: format!("provider stopped on the output budget: {detail}"),
            http_status: None,
            response: Some(response.clone()),
            response_text: None,
            usage: response.get("usage").cloned().map(Box::new),
            metadata: Some(Box::new(ResponseMetadata::from_response(response))),
            request_body: None,
        }
    }

    /// The response body grew past the in-memory cap and errwise stopped
    /// reading. Kept distinct from `Transport` (retrying would re-download the
    /// same oversized body) and from `InvalidJson` (the body is not wrong, it is
    /// simply too big to buffer): a memory bound is not a transport glitch.
    pub fn response_too_large(limit: usize, received: usize) -> Self {
        Self {
            kind: ProviderErrorKind::ResponseTooLarge,
            message: format!(
                "provider response exceeded the {limit}-byte cap ({received} bytes read); \
                 refusing to buffer it, so the body was not parsed"
            ),
            http_status: None,
            response: None,
            response_text: None,
            usage: None,
            metadata: None,
            request_body: None,
        }
    }

    /// The same error with the request that caused it attached.
    ///
    /// Only the debug dump fills this in, so a run that does not ask for one
    /// records exactly what it recorded before. A provider rejection (HTTP 400
    /// on a malformed schema, for instance) is only actionable next to the
    /// request that was sent.
    pub fn with_body(mut self, body: &Value) -> Self {
        self.request_body = Some(Box::new(body.clone()));
        self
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
    fn name(&self) -> &'static str;
    fn model(&self) -> &str;

    /// Endpoint and extra-header names of this provider, when it talks HTTP.
    /// A test double or any other in-process provider returns `None`, so a run
    /// record only ever claims an endpoint that was really used.
    fn endpoint_record(&self) -> Option<&ProviderEndpoint> {
        None
    }

    /// A Thegan provider built from this one's vendor, key and endpoint.
    ///
    /// The review runs on Thegan's agent loop, and that loop owns its provider.
    /// `None` for an in-process double: it has no transport to hand over, and a
    /// review run therefore needs a real provider.
    fn thegan_provider(&self) -> Option<thegan::agent::Provider> {
        None
    }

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

    /// One agentic round under an explicit system prompt and tool set. The
    /// refutation pass uses this to offer the read-only tools plus
    /// `submit_refutation`, without gaining the finding submission tool.
    ///
    /// The default fails loudly; a provider that cannot run an arbitrary tool
    /// set must say so instead of silently reusing the review tools.
    async fn agentic_round(
        &self,
        system_prompt: &str,
        tools: &Value,
        messages: &[Value],
    ) -> Result<Completion, ProviderError> {
        let _ = (system_prompt, tools, messages);
        Err(ProviderError::request(format!(
            "provider {} does not support the agentic_round contract",
            self.name()
        )))
    }
}

pub fn tool_parameters_for(schema_text: &str) -> Result<Value> {
    schema_parameters(schema_text)
}

/// Strip the documentation-only keys from an embedded JSON schema so it can be
/// used as the `parameters` object of a tool definition.
pub(crate) fn schema_parameters(schema_text: &str) -> Result<Value> {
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
    findings_contract_for(&ReviewScope::default().profile())
}

pub fn findings_contract_for(profile: &ReviewProfile) -> Result<ToolContract> {
    let description = match profile.scope {
        ReviewScope::ErrorHandling => {
            "Submit evidence-backed error-handling findings. Never assign severity."
        }
        ReviewScope::Reliability => {
            "Submit evidence-backed reliability findings. Never assign severity."
        }
        ReviewScope::All => {
            "Submit evidence-backed error-handling and reliability findings. Never assign severity."
        }
    };
    Ok(ToolContract {
        system_prompt: profile.prompt,
        tool_name: TOOL_NAME,
        description,
        parameters: tool_parameters_for(profile.schema)?,
    })
}

/// The contract of a curation call: one tool, and the rule set as its payload.
pub fn curation_contract() -> Result<ToolContract> {
    Ok(ToolContract {
        system_prompt: crate::curate::SYSTEM_PROMPT,
        tool_name: crate::curate::TOOL_NAME,
        description: "Submit the curated rule set. Cite the observations each rule was learned \
                      from. Never invent an observation, never assign severity.",
        parameters: schema_parameters(CURATION_SCHEMA)?,
    })
}

/// The reduce step of a batched curation: merge the candidate rules of every
/// batch into the rule set. It cites candidates, so it can only merge what a
/// batch learned, never invent a citation. It writes the final rule set, so it
/// may ask the user.
pub fn curation_reduce_contract() -> Result<ToolContract> {
    Ok(ToolContract {
        system_prompt: crate::curate::SYSTEM_PROMPT,
        tool_name: crate::curate::parallel::REDUCE_TOOL_NAME,
        description: "Submit the merged rule set and your questions for the user. Cite the \
                      candidate rules each rule merges. Never invent a candidate, never assign \
                      severity.",
        parameters: with_questions(schema_parameters(CURATION_REDUCE_SCHEMA)?)?,
    })
}

/// A single curation call that writes the final rule set, and may ask the user.
/// The batch calls of a batched curation use [`curation_contract`], which has
/// no questions: a batch sees too little to know what to ask.
pub fn curation_final_contract() -> Result<ToolContract> {
    Ok(ToolContract {
        description: "Submit the curated rule set and your questions for the user. Cite the \
                      observations each rule was learned from. Never invent an observation, \
                      never assign severity.",
        parameters: with_questions(schema_parameters(CURATION_SCHEMA)?)?,
        ..curation_contract()?
    })
}

/// Add the required `questions` property to a curation schema.
fn with_questions(mut schema: Value) -> Result<Value> {
    let questions: Value = serde_json::from_str(CURATION_QUESTIONS_SCHEMA)?;
    let Some(object) = schema.as_object_mut() else {
        bail!("a curation schema is not an object");
    };
    object
        .entry("properties")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("curation schema properties are not an object"))?
        .insert("questions".into(), questions);
    object
        .entry("required")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .ok_or_else(|| anyhow::anyhow!("curation schema `required` is not an array"))?
        .push(json!("questions"));
    Ok(schema)
}

pub fn dedup_contract() -> Result<ToolContract> {
    Ok(ToolContract {
        system_prompt: DEDUP_SYSTEM_PROMPT,
        tool_name: DEDUP_TOOL_NAME,
        description: "Report one identity verdict per finding pair. Never assign severity.",
        parameters: schema_parameters(DEDUP_SCHEMA)?,
    })
}

/// The contract of a unit-planning call: the model groups the files and names
/// what to drop; the packer turns the groups into units.
pub fn units_contract() -> Result<ToolContract> {
    Ok(ToolContract {
        system_prompt: crate::planner::SYSTEM_PROMPT,
        tool_name: crate::planner::TOOL_NAME,
        description: "Submit the repository's files grouped into units, plus the files to leave \
                      out. Every path exactly once, no invented path, a reason per drop. Never \
                      assign severity.",
        parameters: schema_parameters(UNITS_SCHEMA)?,
    })
}

pub fn refutation_contract() -> Result<ToolContract> {
    Ok(ToolContract {
        system_prompt: REFUTE_SYSTEM_PROMPT,
        tool_name: REFUTE_TOOL_NAME,
        description: "Report one refutation verdict for the finding. Never assign severity.",
        parameters: schema_parameters(REFUTE_SCHEMA)?,
    })
}

/// The contract of the damage pass: one damage category and one trigger
/// class per finding.
pub fn damage_contract() -> Result<ToolContract> {
    Ok(ToolContract {
        system_prompt: DAMAGE_SYSTEM_PROMPT,
        tool_name: DAMAGE_TOOL_NAME,
        description: "Report the one damage category of the finding, with its trigger, the \
                      trigger's class and the consequence. Never assign severity, priority or \
                      probability.",
        parameters: schema_parameters(DAMAGE_SCHEMA)?,
    })
}

/// The contract of `--verify-with-tests`: one verdict per finding, backed by a
/// test the model wrote and ran.
pub fn verification_contract() -> Result<ToolContract> {
    Ok(ToolContract {
        system_prompt: VERIFY_SYSTEM_PROMPT,
        tool_name: VERIFY_TOOL_NAME,
        description: "Report one verification verdict for the finding, with the test that \
                      decides it. errwise runs the command again before it accepts the verdict.",
        parameters: schema_parameters(VERIFY_SCHEMA)?,
    })
}

/// The contract of `--integrate-tests`: the same verdict, but the test is
/// added to the project's own suite in a copy of the project.
pub fn integration_contract() -> Result<ToolContract> {
    Ok(ToolContract {
        system_prompt: INTEGRATE_SYSTEM_PROMPT,
        tool_name: VERIFY_TOOL_NAME,
        description: "Report one verification verdict for the finding, with the test you added \
                      to the suite. errwise runs the command again and checks that only the test \
                      files changed before it accepts the verdict.",
        parameters: schema_parameters(VERIFY_SCHEMA)?,
    })
}

pub fn read_file_contract_for(profile: &ReviewProfile) -> Result<ToolContract> {
    Ok(ToolContract {
        system_prompt: profile.prompt,
        tool_name: READ_FILE_TOOL_NAME,
        description: "Read a line range of one file: a file of the current review, or a \
                      file of the review read as caller context.",
        parameters: schema_parameters(READ_FILE_SCHEMA)?,
    })
}

pub fn list_files_contract_for(profile: &ReviewProfile) -> Result<ToolContract> {
    Ok(ToolContract {
        system_prompt: profile.prompt,
        tool_name: LIST_FILES_TOOL_NAME,
        description: "List the files of the current review that match a glob.",
        parameters: schema_parameters(LIST_FILES_SCHEMA)?,
    })
}

pub fn search_contract_for(profile: &ReviewProfile) -> Result<ToolContract> {
    Ok(ToolContract {
        system_prompt: profile.prompt,
        tool_name: SEARCH_TOOL_NAME,
        description: "Search for one literal substring (not a regex: `|`, `.*`, `\\d` and `()` \
                      match as ordinary characters, so search for one name per call) and get the \
                      matching lines with their numbers. The default scope is the reviewed tree; scope \"repo\" searches every file \
                      of the review, which is how you \
                      find the callers of a function.",
        parameters: schema_parameters(SEARCH_SCHEMA)?,
    })
}

/// The read-only tools a review round offers at once: reading, listing and
/// searching the reviewed tree, plus the submission tool. The model chooses; nothing else
/// is reachable from this request.
pub fn review_tools() -> Result<Value> {
    review_tools_for(&ReviewScope::default().profile())
}

pub fn review_tools_for(profile: &ReviewProfile) -> Result<Value> {
    let submission = findings_contract_for(profile)?;
    Ok(json!([
        tool_definition(&read_file_contract_for(profile)?),
        tool_definition(&list_files_contract_for(profile)?),
        tool_definition(&search_contract_for(profile)?),
        tool_definition(&submission),
    ]))
}

fn tools_for(contract: &ToolContract) -> Value {
    json!([tool_definition(contract)])
}

fn tool_definition(contract: &ToolContract) -> Value {
    json!({
        "type": "function",
        "function": {
            "name": contract.tool_name,
            "description": contract.description,
            "strict": true,
            "parameters": contract.parameters.clone()
        }
    })
}

fn forced_tool_choice_for(contract: &ToolContract) -> Value {
    json!({"type": "function", "function": {"name": contract.tool_name}})
}

/// A tool call exactly as the model produced it: which tool, and its raw
/// argument string. Kept raw so a malformed argument object can be recorded as
/// evidence instead of being silently repaired.
#[derive(Debug, Clone)]
pub struct ToolCall {
    pub name: String,
    pub arguments: String,
}

/// The first tool call of a response, whatever it is.
///
/// This is only used by a review round, which offers more than one tool and
/// therefore must dispatch on the name. A response with no tool
/// call at all is the same typed error as a missing submission: free-form prose
/// is never parsed.
pub fn extract_any_tool_call(response: &Value) -> Result<ToolCall, ProviderError> {
    let message = response.pointer("/choices/0/message").ok_or_else(|| {
        ProviderError::invalid_response(response, "provider response has no choices[0].message")
    })?;
    let tool_calls = message
        .get("tool_calls")
        .and_then(Value::as_array)
        .ok_or_else(|| ProviderError::missing_tool_call(response))?;
    for call in tool_calls {
        let Some(name) = call.pointer("/function/name").and_then(Value::as_str) else {
            continue;
        };
        // The raw string is passed on as the model sent it, malformed or not;
        // a call that carries no string at all is a malformed response, as it
        // is for `extract_tool_payload`.
        let arguments = call
            .pointer("/function/arguments")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                ProviderError::invalid_tool_arguments(response, "tool call has no string arguments")
            })?;
        return Ok(ToolCall {
            name: name.to_string(),
            arguments: arguments.to_string(),
        });
    }
    Err(ProviderError::missing_tool_call(response))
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

/// Build a request for an explicit tool contract, so a second kind of call
/// (dedup adjudication) can reuse the provider without inheriting the finding
/// submission tool.
pub fn build_request_for(
    kind: ProviderKind,
    model: &str,
    contract: &ToolContract,
    user_prompt: &str,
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
            if let Some(sampling) = sampling {
                apply_sampling(&mut request, sampling, false);
            }
        }
        ProviderKind::Openrouter => {
            // `require_parameters` deliberates between a 404 and a silently
            // dropped parameter. It is set here as the pool-wide default and
            // relaxed in two cases: when the caller pins a single upstream
            // (routing is already decided, so the filter could only reject the
            // one endpoint that was asked for), and by the client when the pool
            // refuses the filter outright — see `post_with_fallback`.
            request["provider"] = json!({"require_parameters": true});
            if let Some(sampling) = sampling {
                apply_sampling(&mut request, sampling, true);
            }
        }
        // This builder writes the Chat Completions shape; Anthropic and Google
        // calls are built by Thegan in their own format, with no sampling
        // options to apply.
        ProviderKind::Anthropic | ProviderKind::Google => {}
    }
    Ok(request)
}

/// Whether this request asks OpenRouter to refuse any endpoint that does not
/// advertise every parameter in it.
pub fn requests_parameter_filter(body: &Value) -> bool {
    body.pointer("/provider/require_parameters")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// Switch the parameter filter off, leaving the rest of the `provider` block
/// alone: a pinned upstream keeps its `only` and `allow_fallbacks`, so falling
/// back does not turn a pinned run into an unpinned one.
pub fn relax_parameter_filter(body: &mut Value) {
    if let Some(provider) = body.get_mut("provider").and_then(Value::as_object_mut) {
        provider.insert("require_parameters".into(), json!(false));
    }
}

/// Whether a response body is OpenRouter's refusal to route because of the
/// parameter filter, rather than a genuine "no such model".
///
/// The two arrive as the same 404 and only this distinction says whether
/// retrying without the filter can help. The message is matched as well as
/// `failed_routing_step`, because the step name is the part OpenRouter is more
/// likely to keep stable and the prose the part a reader recognises.
pub fn parameter_filter_rejected(body: &str) -> bool {
    const MARKERS: [&str; 2] = [
        "No endpoints found that can handle the requested parameters",
        "Filter by Parameters",
    ];
    MARKERS.iter().any(|marker| body.contains(marker))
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
    /// The reasoning effort for this run, in one provider-neutral field, so
    /// `run.json` records one value whichever provider produced it. Pinned once
    /// at startup instead of read per round, so a run cannot change its effort
    /// halfway through and the record stays true.
    ///
    /// The spelling is the provider's: OpenAI takes it flat as
    /// `reasoning_effort`, OpenRouter as `reasoning.effort`. A model that
    /// combines reasoning with function tools needs it — on OpenAI's Chat
    /// Completions a tool call is refused while reasoning is on at all, so the
    /// effort is what makes the run possible there. Unset leaves the provider
    /// default.
    pub reasoning_effort: Option<String>,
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
    // Reasoning, in the spelling each provider accepts. On OpenAI the effort is
    // what makes a tool call possible at all: the newer models reason at the
    // provider default and Chat Completions refuses a function tool while
    // reasoning is on. On OpenRouter the effort is optional and the provider
    // default applies when it is unset.
    //
    // OpenAI has no `reasoning` object — it would be rejected as unknown — and
    // OpenRouter reads `reasoning.effort`, not a flat `reasoning_effort`. The
    // two fields go into one object on the OpenRouter path so a request never
    // carries `effort` and `enabled` as separate top-level keys.
    if openrouter {
        let mut reasoning = serde_json::Map::new();
        if let Some(effort) = &sampling.reasoning_effort {
            reasoning.insert("effort".into(), json!(effort));
        }
        if let Some(enabled) = sampling.reasoning_enabled {
            // `--no-reasoning`. Written here rather than as `effort: none` so
            // the flag keeps its own meaning on this provider.
            reasoning.insert("enabled".into(), json!(enabled));
        }
        if !reasoning.is_empty() {
            request["reasoning"] = Value::Object(reasoning);
        }
    } else if let Some(effort) = &sampling.reasoning_effort {
        request["reasoning_effort"] = json!(effort);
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

/// The reasoning effort ladder, lowest first. Model pages name their own subset
/// (`gpt-6-sol` accepts all of these, `gpt-6.1-sol` rejects `none` and
/// `minimal`), which errwise cannot know without a model catalogue. The list
/// catches the mistakes that are the caller's rather than the model's: a typo,
/// a capitalised word, a value invented out of thin air. Both providers take
/// these spellings; OpenRouter normalises them into `reasoning.effort`.
const REASONING_EFFORTS: [&str; 7] = ["none", "minimal", "low", "medium", "high", "xhigh", "max"];

/// Reasoning effort for a run on the OpenAI provider, in OpenAI's spelling.
pub const REASONING_EFFORT_ENV: &str = "ERRWISE_REASONING_EFFORT";

/// The same for the OpenRouter provider, written as `reasoning.effort` there.
///
/// Two variables rather than one because the providers spell the value
/// differently and a run is pinned to one provider: a single variable would
/// have to be reinterpreted per provider, and a value copied from an OpenAI
/// command line would then silently mean something else.
pub const REASONING_EFFORT_OPENROUTER_ENV: &str = "ERRWISE_REASONING_EFFORT_OPENROUTER";

/// The effort variable that belongs to this provider.
pub fn reasoning_effort_env(kind: ProviderKind) -> &'static str {
    match kind {
        ProviderKind::Openrouter => REASONING_EFFORT_OPENROUTER_ENV,
        // Anthropic and Google take no effort from errwise (see
        // `sampling_from_env`); the name is only used in messages.
        ProviderKind::Openai | ProviderKind::Anthropic | ProviderKind::Google => {
            REASONING_EFFORT_ENV
        }
    }
}

/// The one that belongs to the other provider, so setting it can be reported
/// as the mistake it is instead of being ignored.
fn foreign_reasoning_effort_env(kind: ProviderKind) -> &'static str {
    match kind {
        ProviderKind::Openai => REASONING_EFFORT_OPENROUTER_ENV,
        ProviderKind::Openrouter => REASONING_EFFORT_ENV,
        ProviderKind::Anthropic | ProviderKind::Google => REASONING_EFFORT_OPENROUTER_ENV,
    }
}

/// Whether errwise can pass a reasoning setting to this provider. Thegan's
/// Anthropic and Google backends send none, so a setting would be dropped and
/// the run would look pinned while it ran at the model's default.
fn takes_reasoning_settings(kind: ProviderKind) -> bool {
    matches!(kind, ProviderKind::Openai | ProviderKind::Openrouter)
}

/// Resolve the sampling options once, at startup.
///
/// Reading the effort here rather than inside `apply_sampling` is deliberate.
/// `apply_sampling` runs once per round, so a variable read there could change
/// the effort between round 3 and round 4 of the same review, and would leave
/// `run.json` recording a value the later rounds never used.
pub fn sampling_from_env(
    kind: ProviderKind,
    temperature: Option<f64>,
    provider_slug: Option<String>,
    no_reasoning: bool,
) -> Result<SamplingOptions> {
    if !takes_reasoning_settings(kind) {
        let set: Vec<&str> = [REASONING_EFFORT_ENV, REASONING_EFFORT_OPENROUTER_ENV]
            .into_iter()
            .filter(|var| {
                env_value(var)
                    .ok()
                    .flatten()
                    .is_some_and(|value| !value.trim().is_empty())
            })
            .collect();
        reasoning_unsupported(kind, &set, no_reasoning)?;
        return build_sampling(kind, temperature, provider_slug, false, None);
    }
    let own = reasoning_effort_env(kind);
    let effort = parse_reasoning_effort(own, env_value(own)?.as_deref())?;
    // The other provider's variable is a configuration error, not a fallback:
    // it would otherwise be dropped in silence and the run would look pinned
    // while it ran at the provider default.
    let foreign = foreign_reasoning_effort_env(kind);
    if let Some(value) = env_value(foreign)? {
        if !value.trim().is_empty() {
            bail!(
                "{foreign} is set but the provider is {}; that variable applies to the \
                 {} provider only. Use {own} for this one, or unset {foreign}.",
                kind.as_str(),
                match kind {
                    ProviderKind::Openrouter => ProviderKind::Openai,
                    _ => ProviderKind::Openrouter,
                }
                .as_str()
            );
        }
    }
    build_sampling(kind, temperature, provider_slug, no_reasoning, effort)
}

/// Refuse a reasoning setting for a provider errwise cannot pass one to.
fn reasoning_unsupported(kind: ProviderKind, set: &[&str], no_reasoning: bool) -> Result<()> {
    if let Some(var) = set.first() {
        bail!(
            "{var} is set, but errwise cannot pass a reasoning effort to the {} provider; \
             the model's own default applies. Unset {var}.",
            kind.as_str()
        );
    }
    if no_reasoning {
        bail!(
            "--no-reasoning is not supported for the {} provider: errwise cannot pass a \
             reasoning setting to it, and the model's own default applies",
            kind.as_str()
        );
    }
    Ok(())
}

/// The decision half of [`sampling_from_env`], without the environment, so the
/// interesting combinations are pinned by unit tests.
fn build_sampling(
    kind: ProviderKind,
    temperature: Option<f64>,
    provider_slug: Option<String>,
    no_reasoning: bool,
    effort: Option<String>,
) -> Result<SamplingOptions> {
    if effort.is_some() && no_reasoning {
        // Two opposite instructions in one invocation. Whichever won, the run
        // would not be the one that was asked for. Both providers take an
        // explicit effort, so this is a contradiction everywhere now.
        bail!(
            "{} and --no-reasoning contradict each other: the flag means `none`, so unset \
             one of them",
            reasoning_effort_env(kind)
        );
    }
    // OpenAI has no `reasoning` object, so its switch is the effort itself: a
    // tool call on Chat Completions needs `reasoning_effort: none`. OpenRouter
    // takes the boolean directly and keeps it separate from the effort.
    let (reasoning_enabled, reasoning_effort) = match kind {
        ProviderKind::Openai => (
            None,
            if no_reasoning {
                Some("none".to_string())
            } else {
                effort
            },
        ),
        ProviderKind::Openrouter => (no_reasoning.then_some(false), effort),
        ProviderKind::Anthropic | ProviderKind::Google => (None, None),
    };
    Ok(SamplingOptions {
        temperature,
        provider_slug,
        reasoning_enabled,
        reasoning_effort,
    })
}

/// Parse one effort value, or fail with the list of accepted ones.
///
/// An empty or whitespace-only value counts as unset: a variable exported but
/// left empty is the normal state of a CI environment, and failing on it would
/// punish the harmless case.
fn parse_reasoning_effort(var: &str, value: Option<&str>) -> Result<Option<String>> {
    let Some(value) = value else {
        return Ok(None);
    };
    let value = value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    let normalized = value.to_ascii_lowercase();
    if !REASONING_EFFORTS.contains(&normalized.as_str()) {
        bail!(
            "{var} is {value:?}, which is not a reasoning effort; use one of {}",
            REASONING_EFFORTS.join(", ")
        );
    }
    Ok(Some(normalized))
}

/// How long one provider call may take before the client gives up.
///
/// A single exploration round of a reasoning model can legitimately think for
/// minutes before it emits its tool call: measured rounds on
/// `deepseek/deepseek-v4.1-flash` ran 80-100 s with a few thousand tokens of
/// context. The old 180 s deadline killed exactly those rounds and was then
/// reported as a broken connection. The deadline stays finite so a hung
/// provider cannot block a review forever.
pub const HTTP_TIMEOUT: Duration = Duration::from_secs(600);

pub fn http_client() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(HTTP_TIMEOUT)
        .user_agent(concat!("errwise/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(Into::into)
}

pub fn make_provider(
    kind: ProviderKind,
    model: String,
    sampling: SamplingOptions,
) -> Result<OpenAiCompatible> {
    match kind {
        ProviderKind::Openrouter => openrouter::make(model, sampling),
        // A settings carrier for Thegan's loop; the name is historical, the
        // vendor's own wire format is Thegan's business.
        ProviderKind::Openai | ProviderKind::Anthropic | ProviderKind::Google => {
            OpenAiCompatible::new(kind, model, sampling)
        }
    }
}

/// Build the request for one exploration round. Same transport and sampling
/// policy as a review call, different system prompt, four tools, and
/// `tool_choice: required`: a round must be a tool call. Under `auto` a
/// reasoning model could answer in prose or keep calling inspection tools
/// forever, because nothing in the request ever required it to finish. The
/// submission is not forced — it stays one tool of four — but the model can no
/// longer talk its way out of the loop.
/// Build one review round: the conversation as it stands, the inspection tools
/// plus the submission tool, and `tool_choice: required` so a round must be a
/// tool call. The submission is deliberately *not* forced — the model chooses
/// which of the four tools to call.
pub fn build_review_request(
    kind: ProviderKind,
    model: &str,
    messages: &[Value],
    sampling: Option<&SamplingOptions>,
) -> Result<Value> {
    build_review_request_for_profile(
        kind,
        model,
        messages,
        sampling,
        &ReviewScope::default().profile(),
    )
}

pub fn build_review_request_for_profile(
    kind: ProviderKind,
    model: &str,
    messages: &[Value],
    sampling: Option<&SamplingOptions>,
    profile: &ReviewProfile,
) -> Result<Value> {
    let mut request = json!({
        "model": model,
        "messages": messages,
        "tools": review_tools_for(profile)?,
        "tool_choice": "required",
        "parallel_tool_calls": false,
    });
    apply_sampling_to_request(kind, &mut request, sampling);
    Ok(request)
}

/// Apply the sampling policy of a provider to an already-built request.
fn apply_sampling_to_request(
    kind: ProviderKind,
    request: &mut Value,
    sampling: Option<&SamplingOptions>,
) {
    match kind {
        ProviderKind::Openai => {
            if let Some(sampling) = sampling {
                apply_sampling(request, sampling, false);
            }
        }
        ProviderKind::Openrouter => {
            request["provider"] = json!({"require_parameters": true});
            if let Some(sampling) = sampling {
                apply_sampling(request, sampling, true);
            }
        }
        ProviderKind::Anthropic | ProviderKind::Google => {}
    }
}

pub fn api_key(kind: ProviderKind) -> Result<String> {
    // A key that is set but unreadable is a different fix from a missing one.
    for var in kind.api_key_envs() {
        if let Some(key) = env_value(var)? {
            return Ok(key);
        }
    }
    bail!("{} is not set", kind.api_key_envs().join(" or "))
}

/// Generic endpoint override, used by every provider unless the
/// provider-specific variable is set. Exists so a run can be pointed at a
/// gateway, a proxy or a mock server without a code change.
pub const ENDPOINT_ENV: &str = "ERRWISE_ENDPOINT";

/// Generic extra-header variable. Value is a `;`-separated list of
/// `Name: value` pairs, for example
/// `ERRWISE_HEADERS='X-Api-Version: 2025-11-01; CF-Access-Client-Id: abc'`.
pub const HEADERS_ENV: &str = "ERRWISE_HEADERS";
/// Set to anything but `0`, `false`, `no` or `off` to stop errwise naming
/// itself to OpenRouter.
pub const NO_ATTRIBUTION_ENV: &str = "ERRWISE_NO_ATTRIBUTION";

/// The app attribution OpenRouter documents: the app's URL and name, which it
/// uses to list the app in its rankings. Sent to OpenRouter only, and only
/// these two values — nothing about the user, the repository or the code. A
/// header of the same name in `ERRWISE_HEADERS` or `ERRWISE_HEADERS_OPENROUTER`
/// replaces it, and `ERRWISE_NO_ATTRIBUTION` turns it off.
pub fn attribution(kind: ProviderKind) -> Vec<(&'static str, &'static str)> {
    attribution_for(kind, std::env::var(NO_ATTRIBUTION_ENV).ok().as_deref())
}

fn attribution_for(
    kind: ProviderKind,
    no_attribution: Option<&str>,
) -> Vec<(&'static str, &'static str)> {
    let off = no_attribution.is_some_and(|value| {
        !matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "" | "0" | "false" | "no" | "off"
        )
    });
    if kind != ProviderKind::Openrouter || off {
        return Vec::new();
    }
    vec![
        // Lowercase: header names are case-insensitive, and `HeaderName`
        // takes a static name only in this form.
        ("http-referer", "https://github.com/klauslochmann/errwise"),
        ("x-title", "errwise"),
    ]
}

/// Opt-in switch that stops verifying TLS certificates. A name that says what
/// it costs, because there is no harmless reason to set it.
pub const INSECURE_TLS_ENV: &str = "ERRWISE_INSECURE_TLS";

/// Thegan's own provider, built from an errwise provider's vendor and key.
///
/// The review runs on Thegan's agent loop now, and that loop owns its
/// provider. `None` for an in-process double: it has no transport to hand over.
fn thegan_api(kind: ProviderKind) -> thegan::agent::Api {
    match kind {
        ProviderKind::Openai => thegan::agent::Api::OpenAi,
        ProviderKind::Openrouter => thegan::agent::Api::OpenRouter,
        ProviderKind::Anthropic => thegan::agent::Api::Anthropic,
        ProviderKind::Google => thegan::agent::Api::Google,
    }
}

/// Translate errwise's provider environment into Thegan's.
///
/// `ERRWISE_ENDPOINT`, `ERRWISE_ENDPOINT_<KIND>`, `ERRWISE_HEADERS` and
/// `ERRWISE_INSECURE_TLS` predate the review running on Thegan's loop, and a
/// pipeline that sets them has to keep working. Each is copied to its Thegan
/// name — and only when that name is not already set, so a deployment can move
/// over at its own pace.
///
/// Called once, while the provider is being built, before any turn runs;
/// `set_var` is process-global, and this is the one place that writes it.
fn bridge_provider_env(kind: ProviderKind) {
    let pairs = [
        (kind.endpoint_env(), thegan_api(kind).url_env()),
        (ENDPOINT_ENV, thegan::agent::ENDPOINT_ENV),
        (INSECURE_TLS_ENV, thegan::agent::INSECURE_TLS_ENV),
        (DEBUG_DIR_ENV, thegan::agent::DEBUG_DIR_ENV),
    ];
    for (from, to) in pairs {
        if std::env::var_os(to).is_some() {
            continue;
        }
        if let Some(value) = std::env::var_os(from) {
            std::env::set_var(to, value);
        }
    }
    // Headers are the one place the shapes differ: Thegan has a single
    // variable, errwise a generic one and a per-provider one. Both are merged
    // into Thegan's list, generic first — a per-provider entry then wins,
    // because a later pair with the same name replaces an earlier one.
    if std::env::var_os(thegan::agent::HEADERS_ENV).is_none() {
        // The attribution first, so a header of the same name the user set
        // replaces it.
        let parts: Vec<String> = attribution(kind)
            .into_iter()
            .map(|(name, value)| format!("{name}: {value}"))
            .chain(
                [HEADERS_ENV, kind.headers_env()]
                    .iter()
                    .filter_map(|var| std::env::var(var).ok())
                    .filter(|value| !value.trim().is_empty()),
            )
            .collect();
        if !parts.is_empty() {
            std::env::set_var(thegan::agent::HEADERS_ENV, parts.join(";"));
        }
    }
}

/// Read an environment variable, treating "set but not valid UTF-8" as an
/// error instead of a silent fallback: a mistyped endpoint or header would
/// otherwise send the review somewhere unintended without a word.
fn env_value(name: &str) -> Result<Option<String>> {
    match std::env::var(name) {
        Ok(value) => Ok(Some(value)),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(std::env::VarError::NotUnicode(_)) => {
            bail!("{name} is set but is not valid UTF-8")
        }
    }
}

/// Whether this client skips TLS certificate verification.
///
/// This is deliberately impossible to switch on by accident. The variable must
/// be set to an exact word: an unparsable value fails before the first request
/// rather than quietly either verifying or not verifying, and nothing in the
/// CLI turns it on as a side effect of another option.
pub fn insecure_tls() -> Result<bool> {
    parse_insecure_tls(env_value(INSECURE_TLS_ENV)?.as_deref())
}

/// The parsing half of [`insecure_tls`]: no environment, so the accepted and
/// rejected spellings are pinned by a unit test.
fn parse_insecure_tls(value: Option<&str>) -> Result<bool> {
    let Some(value) = value else {
        return Ok(false);
    };
    match value.trim().to_ascii_lowercase().as_str() {
        "" => Ok(false),
        "0" | "false" | "no" | "off" => Ok(false),
        // The word `yes` is deliberately absent: it is the answer a reader
        // gives without thinking, and with `1`/`true`/`on` available there is
        // no reason to reward it.
        "1" | "true" | "on" => Ok(true),
        other => bail!(
            "{INSECURE_TLS_ENV}={other:?} is not a recognised value; use 1/true/on, or 0/false/off, \
             or leave it unset"
        ),
    }
}

/// Directory every request and its response are dumped into.
///
/// A provider that rejects a request says why in the response body — a strict
/// schema rejection names the offending keyword — and that body only helps if
/// it is on disk next to the request that caused it. The variable is unset by
/// default, and unset means nothing is written.
pub const DEBUG_DIR_ENV: &str = "ERRWISE_DEBUG_DIR";

/// Where to dump requests and responses, or `None` when the variable is unset.
/// An empty value counts as unset.
///
/// Nothing is validated here: any path is accepted, and a path that cannot be
/// created is reported as a warning by the client rather than failing the run.
/// A debugging aid that aborts a review is worse than no debugging aid.
pub fn debug_dir() -> Result<Option<std::path::PathBuf>> {
    Ok(parse_debug_dir(env_value(DEBUG_DIR_ENV)?.as_deref()))
}

/// The parsing half of [`debug_dir`]: no environment, so "unset", "empty" and a
/// real path are pinned by a unit test.
fn parse_debug_dir(value: Option<&str>) -> Option<std::path::PathBuf> {
    let value = value?.trim();
    if value.is_empty() {
        return None;
    }
    Some(std::path::PathBuf::from(value))
}

/// The endpoint a run actually talks to, plus the *names* of the extra headers
/// it sends. Recorded in `run.json`; header values are never recorded because
/// they may be credentials.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderEndpoint {
    pub url: String,
    /// `true` when the URL came from an environment variable rather than the
    /// provider's built-in default.
    #[serde(default)]
    pub overridden: bool,
    /// Lowercased header names, sorted, deduplicated. Never the values.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_header_names: Vec<String>,
    /// `true` when `ERRWISE_INSECURE_TLS` was on for this run: the client
    /// accepted certificates it could not verify. Recorded because a run that
    /// skipped verification is not the same evidence as one that did not.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub insecure_tls: bool,
}

/// Resolve the endpoint for one provider. Precedence: the provider-specific
/// variable, then the generic one, then the built-in default.
pub fn endpoint(kind: ProviderKind) -> Result<ProviderEndpoint> {
    resolve_endpoint(
        kind,
        env_value(kind.endpoint_env())?,
        env_value(ENDPOINT_ENV)?,
    )
}

/// The precedence rule of `endpoint`, without the environment, so it can be
/// tested without racing on process-global variables.
fn resolve_endpoint(
    kind: ProviderKind,
    specific: Option<String>,
    generic: Option<String>,
) -> Result<ProviderEndpoint> {
    let (url, overridden) = match specific {
        Some(url) => (url, true),
        None => match generic {
            Some(url) => (url, true),
            None => (kind.default_endpoint().to_string(), false),
        },
    };
    let url = url.trim().to_string();
    if url.is_empty() {
        bail!(
            "{} or {} is empty; unset it to use the built-in endpoint",
            kind.endpoint_env(),
            ENDPOINT_ENV
        );
    }
    // Reject a typo here rather than at the first request: a URL that does not
    // parse would otherwise be reported as a transport failure, which the loop
    // is allowed to retry.
    let parsed = reqwest::Url::parse(&url)
        .map_err(|error| anyhow::anyhow!("endpoint {url:?} is not a valid URL: {error}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        bail!(
            "endpoint {url:?} uses scheme {:?}; only http and https are supported",
            parsed.scheme()
        );
    }
    Ok(ProviderEndpoint {
        url,
        overridden,
        extra_header_names: Vec::new(),
        insecure_tls: false,
    })
}

/// Parse one header list. The first colon separates name from value, so a value
/// may contain colons (a URL, a timestamp, a bearer token). A trailing `;` is
/// allowed; an empty item is skipped.
fn parse_header_pairs(var: &str, spec: &str) -> Result<Vec<(HeaderName, HeaderValue)>> {
    let mut pairs = Vec::new();
    for (index, item) in spec.split(';').enumerate() {
        let item = item.trim();
        if item.is_empty() {
            continue;
        }
        let position = index + 1;
        let Some((name, value)) = item.split_once(':') else {
            bail!("{var}: entry {position} ({item:?}) has no ':' separating header name and value");
        };
        let name = name.trim();
        if name.is_empty() {
            bail!("{var}: entry {position} has an empty header name");
        }
        let name = HeaderName::from_bytes(name.as_bytes()).map_err(|error| {
            anyhow::anyhow!("{var}: entry {position}: invalid header name: {error}")
        })?;
        let value = value.trim();
        if value.is_empty() {
            bail!(
                "{var}: entry {position} ({}) has an empty value",
                name.as_str()
            );
        }
        let mut value = HeaderValue::from_str(value).map_err(|error| {
            anyhow::anyhow!(
                "{var}: entry {position} ({}): invalid header value: {error}",
                name.as_str()
            )
        })?;
        // Keep the value out of any `Debug` rendering of a request.
        value.set_sensitive(true);
        pairs.push((name, value));
    }
    Ok(pairs)
}

/// Extra headers to send with every provider call. The generic variable is
/// applied first, the provider-specific one second, so for the same name the
/// provider-specific value wins — a header can be set once and still be
/// overridden for a single provider.
pub fn extra_headers(kind: ProviderKind) -> Result<HeaderMap> {
    let mut headers = HeaderMap::new();
    for (name, value) in attribution(kind) {
        headers.insert(
            HeaderName::from_static(name),
            HeaderValue::from_static(value),
        );
    }
    headers.extend(resolve_extra_headers(
        kind,
        env_value(HEADERS_ENV)?,
        env_value(kind.headers_env())?,
    )?);
    Ok(headers)
}

/// The merge rule of `extra_headers`, without the environment: the generic list
/// first, the provider-specific one second, so the later value of a name wins.
fn resolve_extra_headers(
    kind: ProviderKind,
    generic: Option<String>,
    specific: Option<String>,
) -> Result<HeaderMap> {
    let mut headers = HeaderMap::new();
    for (var, spec) in [(HEADERS_ENV, generic), (kind.headers_env(), specific)] {
        let Some(spec) = spec else {
            continue;
        };
        for (name, value) in parse_header_pairs(var, &spec)? {
            headers.insert(name, value);
        }
    }
    Ok(headers)
}

/// The endpoint record for a run: URL, whether it was overridden, and the
/// header names that will be sent. Values are deliberately not part of it.
pub fn endpoint_record(kind: ProviderKind) -> Result<ProviderEndpoint> {
    endpoint_record_from(endpoint(kind)?, extra_headers(kind)?)
}

fn endpoint_record_from(
    mut record: ProviderEndpoint,
    headers: HeaderMap,
) -> Result<ProviderEndpoint> {
    let mut names: Vec<String> = headers
        .keys()
        .map(|name| name.as_str().to_string())
        .collect();
    names.sort();
    names.dedup();
    record.extra_header_names = names;
    Ok(record)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_submission_contract_is_forced_and_strict() {
        let contract = findings_contract().unwrap();
        let request =
            build_request_for(ProviderKind::Openai, "gpt-test", &contract, "u", None).unwrap();
        assert_eq!(request["tool_choice"]["function"]["name"], TOOL_NAME);
        assert_eq!(request["tools"][0]["function"]["strict"], true);
        assert_eq!(
            request["tools"][0]["function"]["parameters"]["additionalProperties"],
            false
        );
        assert!(request["tools"][0]["function"]["parameters"]
            .get("$schema")
            .is_none());
        // No completion cap is sent: the provider default applies.
        assert!(request.get("max_completion_tokens").is_none());
        assert!(request.get("max_tokens").is_none());
        assert!(request.get("temperature").is_none());
        assert_eq!(request["parallel_tool_calls"], false);
        assert!(request.get("provider").is_none());
    }

    #[test]
    fn a_dedup_contract_never_reaches_the_finding_tool() {
        let contract = dedup_contract().unwrap();
        let request = build_request_for(
            ProviderKind::Openrouter,
            "openai/test",
            &contract,
            "u",
            None,
        )
        .unwrap();
        assert_eq!(request["provider"]["require_parameters"], true);
        assert_eq!(request["tool_choice"]["function"]["name"], DEDUP_TOOL_NAME);
        // No completion cap is sent to OpenRouter either.
        assert!(request.get("max_tokens").is_none());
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
        let request = build_request_for(
            ProviderKind::Openrouter,
            "openai/test",
            &findings_contract().unwrap(),
            "u",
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
            reasoning_effort: None,
        };
        let request = build_request_for(
            ProviderKind::Openrouter,
            "deepseek/test",
            &findings_contract().unwrap(),
            "u",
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
    fn relaxing_the_parameter_filter_keeps_a_pinned_upstream() {
        let mut request = json!({
            "provider": {"require_parameters": true, "only": ["openai"], "allow_fallbacks": false}
        });
        assert!(requests_parameter_filter(&request));
        relax_parameter_filter(&mut request);
        assert_eq!(request["provider"]["require_parameters"], false);
        // The pin is what the run asked for; only the filter may be dropped.
        assert_eq!(request["provider"]["only"], serde_json::json!(["openai"]));
        assert_eq!(request["provider"]["allow_fallbacks"], false);
    }

    #[test]
    fn a_body_without_the_filter_is_left_alone() {
        let mut request = json!({"model": "m"});
        assert!(!requests_parameter_filter(&request));
        relax_parameter_filter(&mut request);
        assert!(request.get("provider").is_none());
    }

    #[test]
    fn only_the_routing_refusal_counts_as_a_parameter_filter_rejection() {
        assert!(parameter_filter_rejected(
            r#"{"error":{"message":"No endpoints found that can handle the requested parameters."}}"#
        ));
        assert!(parameter_filter_rejected(
            r#"{"error":{"metadata":{"failed_routing_step":"Filter by Parameters"}}}"#
        ));
        // A wrong model name is also a 404, and retrying it would only repeat
        // the same request.
        assert!(!parameter_filter_rejected(
            r#"{"error":{"message":"openai/nope is not a valid model ID"}}"#
        ));
        assert!(!parameter_filter_rejected(""));
    }

    #[test]
    fn a_review_request_offers_the_inspection_tools_and_never_pins_the_submission() {
        let request = build_review_request(
            ProviderKind::Openai,
            "gpt-test",
            &[
                serde_json::json!({"role": "system", "content": REVIEW_SYSTEM_PROMPT}),
                serde_json::json!({"role": "user", "content": "review"}),
            ],
            None,
        )
        .unwrap();
        let names: Vec<&str> = request["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["function"]["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            vec![
                READ_FILE_TOOL_NAME,
                LIST_FILES_TOOL_NAME,
                SEARCH_TOOL_NAME,
                TOOL_NAME
            ]
        );
        // `required`: a round must be a tool call, but the submission is not
        // forced — the model may still choose which of the four tools to call.
        assert_eq!(request["tool_choice"], "required");
        // No completion cap: the round rides the provider default.
        assert!(request.get("max_completion_tokens").is_none());
        assert!(request.get("max_tokens").is_none());
        assert_eq!(request["parallel_tool_calls"], false);
        // The messages are handed over as-is; the caller owns the conversation.
        assert_eq!(request["messages"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn a_response_without_any_tool_call_is_not_free_form_input() {
        let response = serde_json::json!({
            "choices": [{"message": {"content": "I looked at the file and it is fine."}}]
        });
        let error = extract_any_tool_call(&response).unwrap_err();
        assert_eq!(error.kind, ProviderErrorKind::MissingToolCall);
        assert!(error.message.contains(TOOL_NAME));
    }

    #[test]
    fn the_exploration_dispatch_reads_the_first_tool_call_whatever_it_is() {
        let response = serde_json::json!({
            "choices": [{"message": {"tool_calls": [
                {"function": {"name": READ_FILE_TOOL_NAME,
                              "arguments": "{\"path\":\"a.rs\",\"line_start\":1,\"line_end\":2}"}},
                {"function": {"name": TOOL_NAME, "arguments": "{\"findings\":[]}"}}
            ]}}]
        });
        let call = extract_any_tool_call(&response).unwrap();
        assert_eq!(call.name, READ_FILE_TOOL_NAME);
        assert!(call.arguments.contains("line_start"));
    }

    #[test]
    fn a_malformed_tool_argument_string_is_passed_through_untouched() {
        // The loop records the raw string and tells the model what was
        // wrong; it must not be silently replaced with an empty object.
        let response = serde_json::json!({
            "choices": [{"message": {"tool_calls": [
                {"function": {"name": READ_FILE_TOOL_NAME, "arguments": "not json"}}
            ]}}]
        });
        let call = extract_any_tool_call(&response).unwrap();
        assert_eq!(call.arguments, "not json");
    }

    #[test]
    fn the_review_tools_are_the_only_reachable_ones() {
        // A read-only round must not be able to reach the dedup verdict tool,
        // and a dedup call must not be able to read files.
        let exploration = review_tools().unwrap();
        let names: Vec<&str> = exploration
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["function"]["name"].as_str().unwrap())
            .collect();
        assert!(!names.contains(&DEDUP_TOOL_NAME));
        let dedup = build_request_for(
            ProviderKind::Openrouter,
            "deepseek/test",
            &dedup_contract().unwrap(),
            "u",
            None,
        )
        .unwrap();
        assert_eq!(dedup["tools"].as_array().unwrap().len(), 1);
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
            REVIEW_SYSTEM_PROMPT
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
            reasoning_effort: None,
        };
        let request = build_request_for(
            ProviderKind::Openai,
            "gpt-test",
            &findings_contract().unwrap(),
            "u",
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

#[cfg(test)]
mod reliability_schema_tests {
    use super::*;

    #[test]
    fn finding_schema_no_longer_asks_for_a_pattern() {
        let schema = tool_parameters_for(ReviewScope::All.profile().schema).unwrap();
        assert!(
            schema
                .pointer("/definitions/finding/properties/pattern_id")
                .is_none(),
            "the submission schema still carries pattern_id"
        );
        let required = schema
            .pointer("/definitions/finding/required")
            .and_then(|value| value.as_array())
            .unwrap();
        assert!(!required.iter().any(|value| value == "pattern_id"));
        // The rule id still rides along: a run that applies a rule file names the
        // rule the finding is an instance of.
        assert!(required.iter().any(|value| value == "rule_id"));
    }

    #[test]
    fn review_prompt_lists_what_to_look_for_and_rejects_absence_only_claims() {
        let prompt = ReviewScope::All.profile().prompt;
        for needle in [
            "swallowed error",
            "read-only retry",
            "uncoordinated concurrent access",
        ] {
            assert!(prompt.contains(needle), "prompt is missing {needle}");
        }
        assert!(
            !prompt.contains("EH01"),
            "the prompt still names a pattern id"
        );
        assert!(prompt.contains("do not report the mere absence"));
    }

    // -- strict tool schemas -------------------------------------------------

    /// Every tool this crate offers has to be acceptable to a provider that
    /// compiles tool schemas strictly.
    ///
    /// OpenAI verifies a strict schema *before* it generates anything and
    /// rejects the whole request with HTTP 400 `invalid_json_schema`. Two rules
    /// are easy to break and cost a debugging session each: every object needs
    /// `additionalProperties: false`, and **every key in `properties` must
    /// appear in `required`**. An optional argument is not expressed by leaving
    /// it out of `required`; it is expressed by adding `null` to its `type`.
    ///
    /// This was a real failure: `search` had `required: ["pattern"]` while
    /// offering `path_glob` and `limit`, so every review that offered
    /// the search tool got
    /// "Invalid schema for function 'search': In context=(), 'required' is
    /// required to be supplied and to be an array including every key in
    /// properties. Missing 'limit'." — from a schema the model never saw.
    #[test]
    fn every_offered_tool_schema_is_strict_compilable() {
        let profiles = [
            ReviewScope::ErrorHandling.profile(),
            ReviewScope::Reliability.profile(),
            ReviewScope::All.profile(),
        ];
        let mut checked = 0usize;
        for profile in profiles {
            for tool in review_tools_for(&profile).unwrap().as_array().unwrap() {
                let name = tool.pointer("/function/name").unwrap().as_str().unwrap();
                assert_eq!(
                    tool.pointer("/function/strict"),
                    Some(&json!(true)),
                    "{name} is offered without strict: true"
                );
                let parameters = tool.pointer("/function/parameters").unwrap();
                check_strict_object(name, parameters, "parameters");
                checked += 1;
            }
            for contract in [
                read_file_contract_for(&profile).unwrap(),
                list_files_contract_for(&profile).unwrap(),
                search_contract_for(&profile).unwrap(),
                findings_contract_for(&profile).unwrap(),
                dedup_contract().unwrap(),
                curation_contract().unwrap(),
                curation_reduce_contract().unwrap(),
                curation_final_contract().unwrap(),
            ] {
                check_strict_object(contract.tool_name, &contract.parameters, "parameters");
                checked += 1;
            }
        }
        assert!(checked > 0, "no schema was checked");
    }

    /// Walks a schema the way a strict compiler does: every object needs
    /// `additionalProperties: false`, and `required` must name every property.
    /// Recurses into properties, items and definitions, because the finding
    /// schema nests its evidence objects.
    fn check_strict_object(tool: &str, node: &Value, path: &str) {
        if let Some(object) = node.as_object() {
            // Every object, with or without a `properties` map: an open object
            // with no properties is exactly what a strict provider rejects.
            let is_object = object.get("type").is_some_and(|kind| {
                kind == "object"
                    || kind
                        .as_array()
                        .is_some_and(|kinds| kinds.contains(&json!("object")))
            });
            if is_object || object.contains_key("properties") {
                assert_eq!(
                    object.get("additionalProperties"),
                    Some(&json!(false)),
                    "{tool}{path} must set additionalProperties: false"
                );
            }
            if let Some(properties) = object.get("properties").and_then(Value::as_object) {
                let context = format!("{tool}{path}");
                let required: Vec<&str> = object
                    .get("required")
                    .and_then(Value::as_array)
                    .map(|list| list.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                for key in properties.keys() {
                    assert!(
                        required.contains(&key.as_str()),
                        "{context}: '{key}' is in properties but not in required; a strict \
                         provider rejects the whole request. Make it nullable instead: \
                         \"type\": [\"<type>\", \"null\"]"
                    );
                }
                for (key, child) in properties {
                    check_strict_object(tool, child, &format!("{path}.properties.{key}"));
                }
            }
            if let Some(items) = object.get("items") {
                check_strict_object(tool, items, &format!("{path}.items"));
            }
            for keyword in ["definitions", "$defs"] {
                if let Some(definitions) = object.get(keyword).and_then(Value::as_object) {
                    for (key, child) in definitions {
                        check_strict_object(tool, child, &format!("{path}.{keyword}.{key}"));
                    }
                }
            }
        }
    }

    // -- endpoint and extra headers ------------------------------------------

    fn header_map(spec: &str) -> Vec<(String, String)> {
        let mut pairs: Vec<(String, String)> = parse_header_pairs(HEADERS_ENV, spec)
            .unwrap()
            .into_iter()
            .map(|(name, value)| {
                assert!(value.is_sensitive(), "a configured value stays sensitive");
                (
                    name.as_str().to_string(),
                    value.to_str().unwrap().to_string(),
                )
            })
            .collect();
        pairs.sort();
        pairs
    }

    #[test]
    fn the_provider_specific_endpoint_wins_over_the_generic_one() {
        let record = resolve_endpoint(
            ProviderKind::Openrouter,
            Some("https://gateway.example/v1/chat/completions".into()),
            Some("https://generic.example/v1/chat/completions".into()),
        )
        .unwrap();
        assert_eq!(record.url, "https://gateway.example/v1/chat/completions");
        assert!(record.overridden);

        let record = resolve_endpoint(
            ProviderKind::Openrouter,
            None,
            Some("https://g.example/v1".into()),
        )
        .unwrap();
        assert_eq!(record.url, "https://g.example/v1");
        assert!(record.overridden);
    }

    #[test]
    fn without_an_override_the_built_in_endpoint_is_used() {
        let record = resolve_endpoint(ProviderKind::Openai, None, None).unwrap();
        assert_eq!(record.url, ProviderKind::Openai.default_endpoint());
        assert!(!record.overridden);
    }

    #[test]
    fn a_broken_endpoint_override_fails_instead_of_reaching_the_network() {
        // Empty, unparsable and non-HTTP URLs are configuration errors, not
        // transport failures: they must fail before a request is built.
        for url in ["   ", "not a url", "ftp://example.invalid/v1"] {
            let error = resolve_endpoint(ProviderKind::Openai, Some(url.into()), None).unwrap_err();
            assert!(error.to_string().contains("endpoint"), "{error}");
        }
    }

    #[test]
    fn a_header_list_keeps_colons_inside_a_value_and_tolerates_whitespace() {
        let pairs = header_map("  X-Api-Version : 2025-11-01 ;  X-Trace: a:b:c ;;");
        assert_eq!(
            pairs,
            vec![
                ("x-api-version".into(), "2025-11-01".into()),
                ("x-trace".into(), "a:b:c".into()),
            ]
        );
    }

    #[test]
    fn a_malformed_header_list_is_an_error_not_a_silent_drop() {
        for spec in ["X-Trace", "X-Trace:", "  : value", "bad name: value"] {
            let error = parse_header_pairs(HEADERS_ENV, spec).unwrap_err();
            assert!(
                error.to_string().contains(HEADERS_ENV),
                "spec {spec:?}: {error}"
            );
        }
    }

    #[test]
    fn a_provider_specific_header_replaces_the_generic_one_of_the_same_name() {
        let headers = resolve_extra_headers(
            ProviderKind::Openai,
            Some("X-Api-Version: generic; X-Only-Generic: yes".into()),
            Some("X-Api-Version: openai".into()),
        )
        .unwrap();
        assert_eq!(headers.get("x-api-version").unwrap(), "openai");
        assert_eq!(headers.get("x-only-generic").unwrap(), "yes");
    }

    #[test]
    fn insecure_tls_accepts_only_an_explicit_spelling() {
        // Unset, empty and the negative spellings leave verification on.
        for value in [
            None,
            Some(""),
            Some("0"),
            Some("false"),
            Some("no"),
            Some("off"),
        ] {
            assert!(!parse_insecure_tls(value).unwrap(), "{value:?}");
        }
        for value in [Some("1"), Some("true"), Some("on"), Some(" TRUE ")] {
            assert!(parse_insecure_tls(value).unwrap(), "{value:?}");
        }
        // A typo must not silently mean either answer.
        for value in [Some("yes"), Some("j"), Some("insecure"), Some("2")] {
            let error = parse_insecure_tls(value).unwrap_err().to_string();
            assert!(
                error.contains("ERRWISE_INSECURE_TLS") && error.contains("not a recognised value"),
                "{value:?}: {error}"
            );
        }
    }

    #[test]
    fn only_openrouter_gets_the_attribution_and_it_can_be_turned_off() {
        let names = |kind, off| -> Vec<&str> {
            attribution_for(kind, off)
                .into_iter()
                .map(|(name, _)| name)
                .collect()
        };
        assert_eq!(
            names(ProviderKind::Openrouter, None),
            vec!["http-referer", "x-title"]
        );
        assert_eq!(
            names(ProviderKind::Openrouter, Some("0")),
            vec!["http-referer", "x-title"]
        );
        assert!(names(ProviderKind::Openrouter, Some("1")).is_empty());
        assert!(names(ProviderKind::Openai, None).is_empty());
    }

    #[test]
    fn the_run_record_lists_header_names_but_never_values() {
        let record = endpoint_record_from(
            resolve_endpoint(
                ProviderKind::Openai,
                Some("https://gateway.example/v1/chat/completions".into()),
                None,
            )
            .unwrap(),
            resolve_extra_headers(
                ProviderKind::Openai,
                Some("X-Api-Version: 2025-11-01".into()),
                Some("Authorization: Bearer secret; X-Trace: abc".into()),
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(
            record.extra_header_names,
            vec!["authorization", "x-api-version", "x-trace"]
        );
        let json = serde_json::to_string(&record).unwrap();
        assert!(
            !json.contains("secret") && !json.contains("abc"),
            "run.json must not carry a header value: {json}"
        );
    }

    #[test]
    fn an_installer_never_sees_the_endpoint_variables() {
        // The names are part of the public interface; a rename has to be a
        // deliberate change, not an accident.
        assert_eq!(ENDPOINT_ENV, "ERRWISE_ENDPOINT");
        assert_eq!(HEADERS_ENV, "ERRWISE_HEADERS");
        assert_eq!(
            ProviderKind::Openai.endpoint_env(),
            "ERRWISE_ENDPOINT_OPENAI"
        );
        assert_eq!(
            ProviderKind::Openrouter.endpoint_env(),
            "ERRWISE_ENDPOINT_OPENROUTER"
        );
        assert_eq!(ProviderKind::Openai.headers_env(), "ERRWISE_HEADERS_OPENAI");
        assert_eq!(
            ProviderKind::Openrouter.headers_env(),
            "ERRWISE_HEADERS_OPENROUTER"
        );
        assert_eq!(
            ProviderKind::Anthropic.endpoint_env(),
            "ERRWISE_ENDPOINT_ANTHROPIC"
        );
        assert_eq!(
            ProviderKind::Google.endpoint_env(),
            "ERRWISE_ENDPOINT_GOOGLE"
        );
        assert_eq!(
            ProviderKind::Anthropic.headers_env(),
            "ERRWISE_HEADERS_ANTHROPIC"
        );
        assert_eq!(ProviderKind::Google.headers_env(), "ERRWISE_HEADERS_GOOGLE");
    }

    #[test]
    fn anthropic_and_google_run_on_thegans_own_backends() {
        assert!(matches!(
            thegan_api(ProviderKind::Anthropic),
            thegan::agent::Api::Anthropic
        ));
        assert!(matches!(
            thegan_api(ProviderKind::Google),
            thegan::agent::Api::Google
        ));
        assert_eq!(ProviderKind::Anthropic.api_key_env(), "ANTHROPIC_API_KEY");
        // Google's tools use either name; the first is the one errwise reports.
        assert_eq!(
            ProviderKind::Google.api_key_envs(),
            &["GEMINI_API_KEY", "GOOGLE_API_KEY"]
        );
        // Attribution is OpenRouter's convention and goes nowhere else.
        assert!(attribution_for(ProviderKind::Anthropic, None).is_empty());
        assert!(attribution_for(ProviderKind::Google, None).is_empty());
    }

    #[test]
    fn a_reasoning_setting_is_refused_where_errwise_cannot_pass_it() {
        for kind in [ProviderKind::Anthropic, ProviderKind::Google] {
            assert!(!takes_reasoning_settings(kind));
            // Nothing set: the model's default applies and the run says so by
            // recording no reasoning setting at all.
            reasoning_unsupported(kind, &[], false).unwrap();
            let sampling = build_sampling(kind, None, None, false, None).unwrap();
            assert_eq!(sampling.reasoning_effort, None);
            assert_eq!(sampling.reasoning_enabled, None);
            // A setting would be dropped in silence, so it is an error.
            let error = reasoning_unsupported(kind, &[REASONING_EFFORT_ENV], false)
                .unwrap_err()
                .to_string();
            assert!(error.contains(REASONING_EFFORT_ENV), "{error}");
            assert!(error.contains(kind.as_str()), "{error}");
            let error = reasoning_unsupported(kind, &[], true)
                .unwrap_err()
                .to_string();
            assert!(error.contains("--no-reasoning"), "{error}");
        }
        assert!(takes_reasoning_settings(ProviderKind::Openai));
        assert!(takes_reasoning_settings(ProviderKind::Openrouter));
    }

    #[test]
    fn an_error_can_carry_the_request_without_recording_it() {
        // The debug dump attaches the request to the error so both are on disk
        // together. A run artifact must not grow by a whole payload because of
        // it: the field is skipped when the error is serialized, and a normal
        // run never fills it in at all.
        let body = json!({"model": "gpt-test", "tools": [{"function": {"strict": true}}]});
        let error = ProviderError::http(400, "{\"error\": {}}".to_string());
        assert!(error.request_body.is_none());
        let error = error.with_body(&body);
        assert!(error.request_body.is_some());
        let json = serde_json::to_string(&error).unwrap();
        assert!(!json.contains("tool"), "{json}");
        assert!(json.contains("response_text"), "{json}");
    }

    #[test]
    fn the_debug_dump_is_off_unless_a_path_is_given() {
        // Unset and empty both mean "write nothing". An empty value is what a
        // shell leaves behind for `VAR=` in a script, and it must not be read
        // as "dump into the current directory".
        assert_eq!(parse_debug_dir(None), None);
        assert_eq!(parse_debug_dir(Some("")), None);
        assert_eq!(parse_debug_dir(Some("   ")), None);
        assert_eq!(
            parse_debug_dir(Some("/tmp/errwise-dump")),
            Some(std::path::PathBuf::from("/tmp/errwise-dump"))
        );
        // Surrounding whitespace is trimmed, but the path is otherwise taken
        // as given: no validation, no defaulting to a directory of our choice.
        assert_eq!(
            parse_debug_dir(Some(" /tmp/dump ")),
            Some(std::path::PathBuf::from("/tmp/dump"))
        );
    }

    #[test]
    fn an_empty_effort_variable_counts_as_unset() {
        // A variable exported but left empty is the normal state of a CI
        // environment. Failing on it would punish the harmless case.
        assert_eq!(
            parse_reasoning_effort(REASONING_EFFORT_ENV, None).unwrap(),
            None
        );
        assert_eq!(
            parse_reasoning_effort(REASONING_EFFORT_ENV, Some("")).unwrap(),
            None
        );
        assert_eq!(
            parse_reasoning_effort(REASONING_EFFORT_ENV, Some("   ")).unwrap(),
            None
        );
    }

    #[test]
    fn an_effort_is_lowercased_and_kept() {
        assert_eq!(
            parse_reasoning_effort(REASONING_EFFORT_ENV, Some(" high ")).unwrap(),
            Some("high".to_string())
        );
        // `none` is the value that lets a tool call through on Chat
        // Completions, so it has to survive parsing like any other.
        assert_eq!(
            parse_reasoning_effort(REASONING_EFFORT_ENV, Some("none")).unwrap(),
            Some("none".to_string())
        );
    }

    #[test]
    fn an_invented_effort_is_a_configuration_error_that_names_the_ladder() {
        let error = parse_reasoning_effort(REASONING_EFFORT_ENV, Some("turbo"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("turbo"), "{error}");
        assert!(error.contains(REASONING_EFFORT_ENV), "{error}");
        assert!(error.contains("xhigh"), "{error}");
        // The message has to name the variable that was actually set: with two
        // of them, naming the wrong one sends the reader to the wrong line.
        let error = parse_reasoning_effort(REASONING_EFFORT_OPENROUTER_ENV, Some("turbo"))
            .unwrap_err()
            .to_string();
        assert!(error.contains(REASONING_EFFORT_OPENROUTER_ENV), "{error}");
    }

    #[test]
    fn the_effort_is_written_flat_on_the_openai_path_only() {
        let sampling = SamplingOptions {
            reasoning_effort: Some("high".into()),
            ..SamplingOptions::default()
        };
        let request = build_request_for(
            ProviderKind::Openai,
            "gpt-test",
            &findings_contract().unwrap(),
            "u",
            Some(&sampling),
        )
        .unwrap();
        assert_eq!(request["reasoning_effort"], "high");
        // OpenAI has no `reasoning` object; sending one would be an unknown
        // parameter.
        assert!(request.get("reasoning").is_none());
    }

    #[test]
    fn no_reasoning_is_none_on_openai_and_the_reasoning_object_on_openrouter() {
        // The same instruction, spelled the way each provider understands it.
        let openai = build_sampling(ProviderKind::Openai, None, None, true, None).unwrap();
        assert_eq!(openai.reasoning_effort.as_deref(), Some("none"));
        assert_eq!(openai.reasoning_enabled, None);

        let openrouter = build_sampling(ProviderKind::Openrouter, None, None, true, None).unwrap();
        assert_eq!(openrouter.reasoning_effort, None);
        assert_eq!(openrouter.reasoning_enabled, Some(false));
    }

    #[test]
    fn an_effort_together_with_no_reasoning_is_a_contradiction_on_both_providers() {
        for kind in [ProviderKind::Openai, ProviderKind::Openrouter] {
            let error = build_sampling(kind, None, None, true, Some("high".into()))
                .unwrap_err()
                .to_string();
            assert!(error.contains("--no-reasoning"), "{kind:?}: {error}");
            assert!(
                error.contains(reasoning_effort_env(kind)),
                "{kind:?}: {error}"
            );
        }
    }

    #[test]
    fn each_provider_has_its_own_effort_variable() {
        assert_eq!(
            reasoning_effort_env(ProviderKind::Openai),
            REASONING_EFFORT_ENV
        );
        assert_eq!(
            reasoning_effort_env(ProviderKind::Openrouter),
            REASONING_EFFORT_OPENROUTER_ENV
        );
        assert_eq!(
            foreign_reasoning_effort_env(ProviderKind::Openrouter),
            REASONING_EFFORT_ENV
        );
    }

    #[test]
    fn an_effort_on_openrouter_is_written_into_the_reasoning_object() {
        // OpenRouter normalises the effort into `reasoning.effort`; a flat
        // `reasoning_effort` there is an unknown parameter and is ignored by
        // some upstreams and rejected by others.
        let sampling = build_sampling(
            ProviderKind::Openrouter,
            None,
            None,
            false,
            Some("high".into()),
        )
        .unwrap();
        assert_eq!(sampling.reasoning_effort.as_deref(), Some("high"));
        assert_eq!(sampling.reasoning_enabled, None);
        let request = build_request_for(
            ProviderKind::Openrouter,
            "openai/gpt-6-sol",
            &findings_contract().unwrap(),
            "u",
            Some(&sampling),
        )
        .unwrap();
        assert_eq!(request["reasoning"]["effort"], "high");
        assert!(request.get("reasoning_effort").is_none());
    }

    #[test]
    fn openrouter_keeps_the_effort_and_the_disable_flag_in_one_object() {
        // Two top-level keys would be a request that says two things; on this
        // provider both belong in `reasoning`.
        let sampling = SamplingOptions {
            reasoning_enabled: Some(false),
            reasoning_effort: Some("low".into()),
            ..SamplingOptions::default()
        };
        let request = build_request_for(
            ProviderKind::Openrouter,
            "openai/gpt-6-sol",
            &findings_contract().unwrap(),
            "u",
            Some(&sampling),
        )
        .unwrap();
        assert_eq!(request["reasoning"]["effort"], "low");
        assert_eq!(request["reasoning"]["enabled"], false);
    }

    #[test]
    fn an_unset_effort_leaves_the_provider_default_in_place() {
        let sampling = build_sampling(ProviderKind::Openai, Some(0.0), None, false, None).unwrap();
        assert_eq!(sampling.reasoning_effort, None);
        let request = build_request_for(
            ProviderKind::Openai,
            "gpt-test",
            &findings_contract().unwrap(),
            "u",
            Some(&sampling),
        )
        .unwrap();
        assert!(request.get("reasoning_effort").is_none());
        assert_eq!(request["temperature"], 0.0);
    }

    /// Errwise review finding (amazon/ergo-1.0, 2026-12-11), src/providers/mod.rs:682.
    ///
    /// A tool call without `function.arguments` becomes an empty argument
    /// string instead of an error; the sibling `extract_tool_payload` rejects it.
    #[test]
    fn a_tool_call_without_arguments_is_an_error() {
        let response = serde_json::json!({
            "choices": [{"message": {"tool_calls": [
                {"function": {"name": READ_FILE_TOOL_NAME}}
            ]}}]
        });
        let result = extract_any_tool_call(&response);
        assert!(
            result.is_err(),
            "accepted as {:?}",
            result.map(|call| call.arguments)
        );
    }

    /// Errwise review finding (amazon/ergo-1.0, 2026-12-11), src/providers/mod.rs:1914.
    ///
    /// The strict-schema walker checks `additionalProperties` only when an
    /// object has a `properties` map, so an open object without one passes.
    #[test]
    #[should_panic(expected = "additionalProperties")]
    fn the_strict_check_rejects_an_open_object_without_properties() {
        check_strict_object(
            "probe",
            &serde_json::json!({"type": "object"}),
            "parameters",
        );
    }

    /// Errwise review finding (amazon/ergo-1.0, 2026-12-11), src/providers/mod.rs:1893.
    ///
    /// The "every offered tool is strict" test leaves out the planner and the
    /// counter-check contracts. The counter-check is rightly absent: it is sent
    /// without `strict: true` and its `evidence` is optional by design. The
    /// planner is checked here, and passes: the finding is a coverage gap only.
    #[test]
    fn the_planner_schema_is_strict_too() {
        let contract = units_contract().unwrap();
        check_strict_object(contract.tool_name, &contract.parameters, "parameters");
    }
}
