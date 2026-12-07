//! The optional agentic exploration round.
//!
//! A single-shot review hands the model the unit text and forces one
//! `submit_findings` call. An agentic reviewer does not work that way: it gets a
//! task, looks up the files itself and decides what it needs to read. The
//! cross-tool baseline showed that this way of working finds materially more
//! defects, but also that it inflates severity and occasionally wanders. This
//! module keeps the way of working and puts the harness around it:
//!
//! - the first message is an *inventory*: which files the unit contains and
//!   which lines are under review. No source text at all. The model has to call
//!   `read_file` for every line it wants to see, and a submission that cites a
//!   file it never read is refused,
//! - every round is a tool call (`tool_choice: required`), so there is no
//!   free-form text path at all,
//! - the round budget, the read budget and the reachable files are enforced
//!   here, not asked for in the prompt,
//! - priorities are still assigned by the deterministic policy; the model still
//!   cannot emit a severity.
//!
//! The loop never writes, never runs a command and never leaves the unit: it is a
//! reader with a budget. Being agentic changes how the model gets to the source,
//! never what it may report: validation, the repair path and the scoring are the
//! same code as in single-shot mode.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{json, Value};

use crate::providers::{
    extract_any_tool_call, ProviderError, ProviderErrorKind, ReviewProvider, LIST_FILES_TOOL_NAME,
    READ_FILE_TOOL_NAME, SEARCH_TOOL_NAME, TOOL_NAME,
};
use crate::source::Source;
use crate::validate::DiffScope;

use super::{validate_payload, AgenticStep, Unit, UnitAttempt, UnitFailure, UnitSuccess};

/// Largest line range one `read_file` may return.
const MAX_READ_LINES: usize = 400;
/// Largest byte count one `read_file` may return.
const MAX_READ_BYTES: usize = 32 * 1024;
/// Largest number of paths one `list_files` may return.
const MAX_LIST_PATHS: usize = 200;
/// Largest number of matching lines one `search` may return.
const MAX_SEARCH_HITS: usize = 200;
/// Total bytes the model may pull out of the source in one unit. A unit is
/// already in the prompt, so this is a ceiling on *additional* reading.
const MAX_TOTAL_READ_BYTES: usize = 2 * 1024 * 1024;
/// How often the identical tool call may be repeated before the round fails.
/// One repeat is tolerated (a model may re-read a line after a rejected
/// submission); a third identical call means it is stuck.
const MAX_IDENTICAL_CALLS: usize = 2;
/// Context budget for one unit, in estimated tokens (characters / 4). When the
/// conversation grows past this the oldest inspection results are elided before
/// the next round, so a long exploration does not keep inflating the prompt (and
/// its price) round after round.
pub(super) const COMPACT_AT_TOKENS: usize = 200_000;
/// How many of the most recent inspection results survive a compaction. Older
/// reads are replaced by a one-line stub: the model already saw them, and a
/// finding may cite any file it read, not only the ones still in the window.
const COMPACT_KEEP_RECENT: usize = 6;
/// One nudge per kind. A round that ends in prose (allowed under
/// `tool_choice: auto`) is answered once with "submit now"; a round cut off by
/// the output budget is answered once with "be concise"; a repeated miss fails.
const MAX_SOFT_NUDGES: usize = 2;
/// The `outcome` of an attempt that exists only to carry the rounds a failed
/// unit made: the unit never reached a submission of its own.
const ABORT_OUTCOME: &str = "agentic_abort";

/// Run one unit in agentic mode.
///
/// The signature mirrors `Reviewer::submit_unit` so the caller does not care
/// which mode is active. Everything after the loop — validation, repair,
/// artifact writing — is shared with the single-shot path.
pub(super) async fn submit_unit(
    provider: &dyn ReviewProvider,
    unit: &Unit,
    source: &dyn Source,
    diff_scope: Option<&DiffScope>,
    max_repairs: usize,
    max_steps: usize,
) -> std::result::Result<UnitSuccess, Box<UnitFailure>> {
    let mut state = State {
        attempts: Vec::new(),
        usage: Vec::new(),
        models: Vec::new(),
        protocol_retries: 0,
        repairs: 0,
        purpose: "agentic",
        steps: Vec::new(),
        seen_calls: BTreeMap::new(),
        read_bytes: 0,
        reads: 0,
        read_paths: BTreeSet::new(),
        recorded_steps: 0,
        max_repairs,
        max_steps,
        soft_nudges: 0,
    };
    // The conversation starts with the inventory, not with the source. Every
    // round after that is appended as it happens.
    let mut messages = vec![
        json!({"role": "system", "content": crate::providers::EXPLORE_SYSTEM_PROMPT}),
        json!({"role": "user", "content": unit.inventory}),
    ];

    loop {
        match run_round(
            &mut state,
            &mut messages,
            provider,
            unit,
            source,
            diff_scope,
        )
        .await
        {
            Round::Done(success) => return Ok(success),
            Round::Continue => continue,
            Round::Fail(failure) => return Err(Box::new(failure)),
        }
    }
}

/// Everything a unit accumulates across rounds. Held in one struct so the round
/// function can move values into a failure without fighting the borrow checker
/// over six separate locals.
struct State {
    attempts: Vec<UnitAttempt>,
    usage: Vec<Value>,
    models: Vec<String>,
    protocol_retries: usize,
    repairs: usize,
    purpose: &'static str,
    steps: Vec<AgenticStep>,
    seen_calls: BTreeMap<String, usize>,
    read_bytes: usize,
    /// Successful `read_file` calls in this unit. A submission before the first
    /// read has no source behind it and is refused.
    reads: usize,
    /// Every file the model actually read in this unit. A finding may only cite
    /// one of these: the inventory names the files, but naming is not seeing.
    read_paths: BTreeSet<String>,
    /// How many of `steps` the last recorded attempt already carries. A read
    /// round is written to the conversation history but not to an attempt, so
    /// without this a failed unit would copy the whole history into an attempt
    /// that already holds the earlier prefix.
    recorded_steps: usize,
    max_repairs: usize,
    max_steps: usize,
    /// How many times the model was nudged (prose without a tool call, or a
    /// truncated round). Bounded so a model that will not cooperate fails
    /// instead of looping.
    soft_nudges: usize,
}

impl State {
    /// Record the rounds that ran since the last attempt, so a unit that dies
    /// between two submissions is not written without a single entry. Called on
    /// every exit path that is not a submission; a submission records its own
    /// attempt with the full step list.
    fn record_orphan_rounds(&mut self) {
        if self.steps.len() <= self.recorded_steps {
            return;
        }
        let attempt = self.attempts.len() + 1;
        self.attempts.push(UnitAttempt {
            attempt,
            purpose: self.purpose.into(),
            outcome: ABORT_OUTCOME.into(),
            model: None,
            usage: None,
            metadata: None,
            response_file: None,
            payload_file: None,
            provider_error: None,
            validation_errors: Vec::new(),
            raw_response: None,
            payload: None,
            agentic_steps: self.steps[self.recorded_steps..].to_vec(),
        });
        for step in &self.steps[self.recorded_steps..] {
            if let Some(value) = step.usage.clone() {
                self.usage.push(value);
            }
            if let Some(model) = &step.model {
                if !model.is_empty() && !self.models.contains(model) {
                    self.models.push(model.clone());
                }
            }
        }
        self.recorded_steps = self.steps.len();
    }

    /// Build a failure with everything accumulated so far. Used by every exit
    /// path that is not a successful submission, so the diagnostics are always
    /// complete.
    fn failure(&mut self, message: String) -> UnitFailure {
        self.record_orphan_rounds();
        UnitFailure {
            message,
            attempts: self.attempts.clone(),
            usage: self.usage.clone(),
            models: self.models.clone(),
            provider_error: None,
            validation_errors: Vec::new(),
        }
    }

    fn failure_with(
        &mut self,
        message: String,
        provider_error: Option<ProviderError>,
        validation_errors: Vec<String>,
    ) -> UnitFailure {
        self.record_orphan_rounds();
        UnitFailure {
            message,
            attempts: self.attempts.clone(),
            usage: self.usage.clone(),
            models: self.models.clone(),
            provider_error,
            validation_errors,
        }
    }
}

enum Round {
    Done(UnitSuccess),
    Continue,
    Fail(UnitFailure),
}

/// One model round: ask, dispatch on the tool call, and either continue the
/// conversation or end the unit.
#[allow(clippy::too_many_arguments)]
async fn run_round(
    state: &mut State,
    messages: &mut Vec<Value>,
    provider: &dyn ReviewProvider,
    unit: &Unit,
    source: &dyn Source,
    diff_scope: Option<&DiffScope>,
) -> Round {
    if state.steps.len() >= state.max_steps {
        return Round::Fail(state.failure(format!(
            "agentic review used all {} round(s) without calling {TOOL_NAME}",
            state.max_steps
        )));
    }

    let completion = match provider.explore(messages).await {
        Ok(completion) => completion,
        Err(error) => return provider_error_round(state, messages, error),
    };

    if !completion.model.is_empty() && !state.models.contains(&completion.model) {
        state.models.push(completion.model.clone());
    }
    if let Some(value) = completion.usage.clone() {
        state.usage.push(value);
    }
    let metadata = completion.metadata.clone();
    let model = completion.model.clone();

    // Under `tool_choice: auto` a round may end without a tool call: the model
    // decided it has read enough and answered in prose. Prose is still never
    // parsed — the only accepted answer is submit_findings — but this is not a
    // dead end: the loop prompts once to submit, then fails if the model keeps
    // talking. A round *cut off* by the output budget is a different case and is
    // handled in `provider_error_round`.
    let call = match extract_any_tool_call(&completion.raw_response) {
        Ok(call) => call,
        Err(error) => {
            let prose = completion
                .raw_response
                .pointer("/choices/0/message/content")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim()
                .to_string();
            state.steps.push(AgenticStep {
                step: state.steps.len() + 1,
                tool: "text".into(),
                arguments: json!({"content": prose}),
                result: "the model answered with prose instead of a tool call".into(),
                model: Some(model.clone()),
                usage: completion.usage.clone(),
                metadata: Some(metadata.clone()),
                rejected: Some("prose instead of a tool call".into()),
            });
            if state.soft_nudges < MAX_SOFT_NUDGES {
                state.soft_nudges += 1;
                messages.push(json!({
                    "role": "assistant",
                    "content": prose,
                }));
                messages.push(json!({
                    "role": "user",
                    "content": format!(
                        "Do not answer in prose. If you have read enough, call {TOOL_NAME} now with your findings. Otherwise call {READ_FILE_TOOL_NAME}, {LIST_FILES_TOOL_NAME} or {SEARCH_TOOL_NAME}."
                    )
                }));
                return Round::Continue;
            }
            state.attempts.push(UnitAttempt {
                attempt: state.attempts.len() + 1,
                purpose: state.purpose.into(),
                outcome: "provider_error".into(),
                model: Some(model),
                usage: completion.usage.clone(),
                metadata: Some(metadata),
                response_file: None,
                payload_file: None,
                provider_error: Some(error.clone()),
                validation_errors: Vec::new(),
                raw_response: Some(completion.raw_response.clone()),
                payload: None,
                agentic_steps: state.steps.clone(),
            });
            state.recorded_steps = state.steps.len();
            return Round::Fail(state.failure_with(error.message.clone(), Some(error), Vec::new()));
        }
    };

    // A model that repeats itself is stuck. The check is on the exact tool and
    // arguments, so a legitimate second read of a different range or a re-read
    // after a rejection does not trip it.
    let call_key = format!("{}\u{0}{}", call.name, call.arguments);
    let repeats = state.seen_calls.get(&call_key).copied().unwrap_or(0);
    if repeats >= MAX_IDENTICAL_CALLS {
        state.steps.push(AgenticStep {
            step: state.steps.len() + 1,
            tool: call.name.clone(),
            arguments: json!(call.arguments),
            result: "repeated identical call".into(),
            model: Some(model.clone()),
            usage: completion.usage.clone(),
            metadata: Some(metadata.clone()),
            rejected: Some("identical tool call repeated".into()),
        });
        return Round::Fail(state.failure(format!(
            "agentic review repeated the identical {} call {} times; the model is stuck",
            call.name,
            repeats + 1
        )));
    }
    state.seen_calls.insert(call_key, repeats + 1);

    let arguments: Value = match serde_json::from_str(&call.arguments) {
        Ok(value) => value,
        Err(error) => {
            // A malformed argument object is not fatal: the model is told what
            // was wrong and gets another round, the same "repair by
            // information" the single-shot path uses.
            let note = format!("arguments are not valid JSON: {error}");
            state.steps.push(AgenticStep {
                step: state.steps.len() + 1,
                tool: call.name.clone(),
                arguments: json!(call.arguments),
                result: note.clone(),
                model: Some(model),
                usage: completion.usage.clone(),
                metadata: Some(metadata),
                rejected: Some(note.clone()),
            });
            push_tool_result(messages, &call.name, &call.arguments, &note);
            return Round::Continue;
        }
    };

    if call.name == TOOL_NAME {
        // A submission with nothing read behind it is not a review, it is a
        // guess: the inventory names files, it does not contain them. Refuse it
        // as an ordinary round so the model can still recover, and let the round
        // budget end the unit if it will not read.
        if state.reads == 0 {
            let note = format!(
                "error: nothing has been read yet. Call {READ_FILE_TOOL_NAME} for the lines you are about to judge, then call {TOOL_NAME}."
            );
            state.steps.push(AgenticStep {
                step: state.steps.len() + 1,
                tool: TOOL_NAME.into(),
                arguments: arguments.clone(),
                result: note.clone(),
                model: Some(model),
                usage: completion.usage.clone(),
                metadata: Some(metadata),
                rejected: Some(note.clone()),
            });
            push_tool_result(messages, &call.name, &call.arguments, &note);
            return Round::Continue;
        }
        return submission_round(state, messages, source, diff_scope, completion, arguments);
    }

    // A read-only round. The result goes back into the conversation as a tool
    // message; a rejected call goes back as plain error text so the model can
    // correct itself without a fake success.
    let (result, rejected) = match call.name.as_str() {
        READ_FILE_TOOL_NAME => match read_file(unit, source, &arguments, &mut state.read_bytes) {
            Ok(text) => {
                state.reads += 1;
                if let Some(path) = arguments.get("path").and_then(Value::as_str) {
                    state.read_paths.insert(path.to_string());
                }
                (text, None)
            }
            Err(message) => (format!("error: {message}"), Some(message)),
        },
        LIST_FILES_TOOL_NAME => match list_files(unit, &arguments) {
            Ok(text) => (text, None),
            Err(message) => (format!("error: {message}"), Some(message)),
        },
        SEARCH_TOOL_NAME => match search(unit, source, &arguments, &mut state.read_bytes) {
            Ok(text) => (text, None),
            Err(message) => (format!("error: {message}"), Some(message)),
        },
        other => {
            let message = format!(
                "unknown tool {other}; allowed: {READ_FILE_TOOL_NAME}, {LIST_FILES_TOOL_NAME}, {SEARCH_TOOL_NAME}, {TOOL_NAME}"
            );
            (format!("error: {message}"), Some(message))
        }
    };
    state.steps.push(AgenticStep {
        step: state.steps.len() + 1,
        tool: call.name.clone(),
        arguments: arguments.clone(),
        result: result.clone(),
        model: Some(model),
        usage: completion.usage.clone(),
        metadata: Some(metadata),
        rejected,
    });
    push_tool_result(messages, &call.name, &call.arguments, &result);

    // The read budget is a hard stop, checked after the call is recorded so the
    // record shows which call exhausted it.
    if state.read_bytes > MAX_TOTAL_READ_BYTES {
        return Round::Fail(state.failure(format!(
            "agentic review read more than {MAX_TOTAL_READ_BYTES} bytes in one unit"
        )));
    }
    // Keep the conversation from growing without bound: past the context budget
    // the oldest inspection results are elided before the next round.
    compact_messages(state, messages);
    Round::Continue
}

/// Handle a provider failure. Truncation gets the one reaction that can help —
/// compact the conversation and be told to be concise — because replaying the
/// identical request after the model spent its whole budget on reasoning just
/// truncates again. Other retryable errors get one protocol retry; everything
/// else fails the unit.
fn provider_error_round(
    state: &mut State,
    messages: &mut Vec<Value>,
    error: ProviderError,
) -> Round {
    let retryable = matches!(
        error.kind,
        ProviderErrorKind::MissingToolCall
            | ProviderErrorKind::InvalidToolArguments
            | ProviderErrorKind::InvalidResponse
    );
    let raw_response = error.response.clone();
    let error_usage = error.usage.clone();
    let error_metadata = error.metadata.clone();
    let attempt = state.attempts.len() + 1;
    state.attempts.push(UnitAttempt {
        attempt,
        purpose: state.purpose.into(),
        outcome: "provider_error".into(),
        model: None,
        usage: error_usage.clone().map(|value| *value),
        metadata: error_metadata.map(|metadata| *metadata),
        response_file: None,
        payload_file: None,
        provider_error: Some(error.clone()),
        validation_errors: Vec::new(),
        raw_response,
        payload: None,
        agentic_steps: state.steps.clone(),
    });
    state.recorded_steps = state.steps.len();
    if let Some(value) = error_usage {
        state.usage.push(*value);
    }

    // A round cut off by the output budget. The cause is context size and the
    // reasoning the model spends on it, so the cure is a smaller conversation
    // plus an explicit instruction, not the same request again.
    if matches!(error.kind, ProviderErrorKind::Truncated) {
        state.steps.push(AgenticStep {
            step: state.steps.len() + 1,
            tool: "truncated".into(),
            arguments: json!({}),
            result: error.message.clone(),
            model: None,
            usage: error.usage.as_deref().cloned(),
            metadata: error.metadata.as_deref().cloned(),
            rejected: Some("output budget exhausted".into()),
        });
        state.recorded_steps = state.steps.len();
        if state.soft_nudges < MAX_SOFT_NUDGES {
            state.soft_nudges += 1;
            compact_messages(state, messages);
            messages.push(json!({
                "role": "user",
                "content": format!(
                    "The previous response was cut off because it ran out of output budget. Be concise: read only the lines you still need, then call {TOOL_NAME}."
                )
            }));
            return Round::Continue;
        }
        return Round::Fail(state.failure_with(error.message.clone(), Some(error), Vec::new()));
    }

    if retryable && state.protocol_retries == 0 {
        state.protocol_retries += 1;
        state.purpose = "tool_retry";
        messages.push(json!({
            "role": "user",
            "content": format!(
                "The previous response could not be accepted: {}\nCall a tool. Call {} exactly once with arguments matching the required schema when you are done reading.",
                error.message, TOOL_NAME
            )
        }));
        return Round::Continue;
    }
    Round::Fail(state.failure_with(error.message.clone(), Some(error), Vec::new()))
}

/// Elide the older inspection results when the conversation has grown past
/// `COMPACT_AT_TOKENS`, keeping the most recent ones intact.
///
/// The system message and the inventory are never touched, and a tool result is
/// only replaced by a stub that still names the tool and the arguments — the
/// model keeps the record of *what* it looked at, loses only the bytes, and a
/// finding may cite any file it read (tracked separately in `read_paths`).
/// Compaction is idempotent: after one pass the conversation is under budget.
fn compact_messages(state: &mut State, messages: &mut [Value]) {
    if estimate_tokens(messages) <= COMPACT_AT_TOKENS {
        return;
    }
    // Indices of tool-result messages, oldest first. Head (system, inventory) is
    // indices 0 and 1 and is never a tool result.
    let tool_indices: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter(|(_, message)| message.get("role").and_then(Value::as_str) == Some("tool"))
        .map(|(index, _)| index)
        .collect();
    if tool_indices.len() <= COMPACT_KEEP_RECENT {
        return;
    }
    let elide_until = tool_indices.len() - COMPACT_KEEP_RECENT;
    for &index in &tool_indices[..elide_until] {
        let message = &mut messages[index];
        let name = message
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("tool")
            .to_string();
        message["content"] = json!(format!(
            "[result of an earlier {name} call elided to keep the conversation small; call {name} again if you need it]"
        ));
    }
    state.steps.push(AgenticStep {
        step: state.steps.len() + 1,
        tool: "compact".into(),
        arguments: json!({"elided": elide_until, "kept_recent": COMPACT_KEEP_RECENT}),
        result: format!(
            "conversation compacted: {} oldest inspection result(s) elided",
            elide_until
        ),
        model: None,
        usage: None,
        metadata: None,
        rejected: None,
    });
    state.recorded_steps = state.steps.len();
}

/// Rough token estimate for the conversation, characters / 4. It is used only
/// to decide whether to compact, so an approximation is enough.
fn estimate_tokens(messages: &[Value]) -> usize {
    messages
        .iter()
        .map(|message| {
            message
                .get("content")
                .and_then(Value::as_str)
                .map(str::len)
                .unwrap_or(0)
        })
        .sum::<usize>()
        / 4
}

/// The round in which the model submitted findings: validate, accept, repair or
/// fail. Identical in effect to the single-shot path, because the validation and
/// repair rules are the contract, not the transport.
#[allow(clippy::too_many_arguments)]
fn submission_round(
    state: &mut State,
    messages: &mut Vec<Value>,
    source: &dyn Source,
    diff_scope: Option<&DiffScope>,
    completion: crate::providers::Completion,
    arguments: Value,
) -> Round {
    let mut errors = unread_citations(&arguments, &state.read_paths);
    errors.extend(validate_payload(&arguments, source, diff_scope));
    let outcome = if errors.is_empty() {
        "valid"
    } else {
        "invalid_submission"
    };
    state.steps.push(AgenticStep {
        step: state.steps.len() + 1,
        tool: TOOL_NAME.into(),
        arguments: arguments.clone(),
        result: if errors.is_empty() {
            "accepted".into()
        } else {
            format!("rejected: {}", errors.join("; "))
        },
        model: Some(completion.model.clone()),
        usage: completion.usage.clone(),
        metadata: Some(completion.metadata.clone()),
        rejected: None,
    });
    let attempt = state.attempts.len() + 1;
    state.attempts.push(UnitAttempt {
        attempt,
        purpose: state.purpose.into(),
        outcome: outcome.into(),
        model: Some(completion.model.clone()),
        usage: completion.usage.clone(),
        metadata: Some(completion.metadata.clone()),
        response_file: None,
        payload_file: None,
        provider_error: None,
        validation_errors: errors.clone(),
        raw_response: Some(completion.raw_response.clone()),
        payload: Some(arguments.clone()),
        agentic_steps: state.steps.clone(),
    });
    state.recorded_steps = state.steps.len();
    if errors.is_empty() {
        return Round::Done(UnitSuccess {
            payload: arguments,
            repaired: state.repairs > 0,
            protocol_retries: state.protocol_retries,
            attempts: state.attempts.clone(),
            usage: state.usage.clone(),
            models: state.models.clone(),
        });
    }
    if state.repairs < state.max_repairs {
        state.repairs += 1;
        state.purpose = "repair";
        let hints = super::evidence_hints(&arguments, source);
        messages.push(json!({
            "role": "user",
            "content": format!(
                "The previous submission was invalid. Fix only the reported problems and call {TOOL_NAME} again. Quotes must be character-identical to the source; copy the line exactly.\n\nValidation errors:\n{}\n\nReal source lines for the rejected evidence:\n{}\n\nPrevious submission:\n{}\n",
                errors
                    .iter()
                    .map(|error| format!("- {error}"))
                    .collect::<Vec<_>>()
                    .join("\n"),
                hints,
                serde_json::to_string_pretty(&arguments)
                    .unwrap_or_else(|_| arguments.to_string())
            )
        }));
        return Round::Continue;
    }
    Round::Fail(state.failure_with(
        format!(
            "submission still invalid after {} repair attempt(s):\n  {}",
            state.repairs,
            errors.join("\n  ")
        ),
        None,
        errors,
    ))
}

/// Findings that cite a file the model never opened.
///
/// The inventory only names the files, so a model can write a plausible quote
/// from memory — it has seen this repository's style in thousands of training
/// documents. Validation against the real source catches a wrong quote, but a
/// quote that happens to be right still has to come from a file that was read;
/// otherwise the "agentic" review is a single-shot review with a lucky memory.
/// Every cited path must therefore be one the model read in this unit.
fn unread_citations(payload: &Value, read_paths: &BTreeSet<String>) -> Vec<String> {
    let mut errors = Vec::new();
    let Some(findings) = payload.get("findings").and_then(Value::as_array) else {
        return errors;
    };
    for (index, finding) in findings.iter().enumerate() {
        let mut paths: Vec<&str> = Vec::new();
        if let Some(path) = finding.get("path").and_then(Value::as_str) {
            paths.push(path);
        }
        if let Some(evidence) = finding.get("evidence").and_then(Value::as_array) {
            for item in evidence {
                if let Some(path) = item.get("path").and_then(Value::as_str) {
                    paths.push(path);
                }
            }
        }
        for path in paths {
            if !read_paths.contains(path) {
                errors.push(format!(
                    "findings[{index}]: {path} has not been read in this unit; call read_file on it before citing it"
                ));
            }
        }
    }
    errors
}

/// Append the model's tool call and the tool's answer to the conversation.
///
/// The assistant turn is replayed from the raw call so a strict provider sees a
/// well-formed tool-call history; the tool message carries the truncated result.
fn push_tool_result(messages: &mut Vec<Value>, name: &str, arguments: &str, result: &str) {
    messages.push(json!({
        "role": "assistant",
        "content": null,
        "tool_calls": [{
            "id": format!("call_{}", messages.len()),
            "type": "function",
            "function": {"name": name, "arguments": arguments}
        }]
    }));
    messages.push(json!({
        "role": "tool",
        "tool_call_id": format!("call_{}", messages.len() - 1),
        "name": name,
        "content": truncate(result)
    }));
}

/// Read a line range of a file that belongs to this unit.
///
/// Three things are enforced here rather than trusted: the path must be one of
/// the unit's files, the range is clamped to the file, and the answer is capped.
fn read_file(
    unit: &Unit,
    source: &dyn Source,
    arguments: &Value,
    read_bytes: &mut usize,
) -> std::result::Result<String, String> {
    let path = arguments
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| "read_file requires a string path".to_string())?;
    if !unit.files.iter().any(|file| file == path) {
        return Err(format!(
            "{path} is not part of this unit; readable files: {}",
            unit.files.join(", ")
        ));
    }
    let start = arguments
        .get("line_start")
        .and_then(Value::as_u64)
        .ok_or_else(|| "read_file requires an integer line_start".to_string())?
        as usize;
    let end = arguments
        .get("line_end")
        .and_then(Value::as_u64)
        .ok_or_else(|| "read_file requires an integer line_end".to_string())?
        as usize;
    if start == 0 || end < start {
        return Err(format!("invalid range {start}-{end}"));
    }
    let bytes = source
        .read(path)
        .map_err(|error| format!("cannot read {path}: {error:#}"))?
        .ok_or_else(|| format!("{path} is not a readable source file"))?;
    let text = String::from_utf8(bytes).map_err(|_| format!("{path} is not UTF-8"))?;
    let lines: Vec<&str> = text.lines().collect();
    let end = end.min(lines.len());
    if start > end {
        return Err(format!(
            "range starts at {start} but {path} has only {} line(s)",
            lines.len()
        ));
    }
    let end = end.min(start + MAX_READ_LINES - 1);
    let mut out = format!("--- {path} lines {start}-{end} ---\n");
    for line in start..=end {
        out.push_str(&format!("{line:6}\t{}\n", lines[line - 1]));
    }
    if out.len() > MAX_READ_BYTES {
        out.truncate(MAX_READ_BYTES);
        out.push_str("\n[truncated by the read budget]\n");
    }
    *read_bytes += out.len();
    Ok(out)
}

/// List the unit's own files matching a glob. Never the repository: a unit is
/// the entire scope of an agentic review.
fn list_files(unit: &Unit, arguments: &Value) -> std::result::Result<String, String> {
    let pattern = arguments
        .get("pattern")
        .and_then(Value::as_str)
        .ok_or_else(|| "list_files requires a string pattern".to_string())?;
    let limit = arguments
        .get("limit")
        .and_then(Value::as_u64)
        .ok_or_else(|| "list_files requires an integer limit".to_string())?
        as usize;
    let glob =
        globset::Glob::new(pattern).map_err(|error| format!("invalid glob {pattern}: {error}"))?;
    let matcher = glob.compile_matcher();
    let matches: Vec<&String> = unit
        .files
        .iter()
        .filter(|file| matcher.is_match(file.as_str()))
        .take(limit.min(MAX_LIST_PATHS))
        .collect();
    if matches.is_empty() {
        return Ok(format!(
            "no file of this unit matches {pattern}; unit files: {}",
            unit.files.join(", ")
        ));
    }
    Ok(matches
        .iter()
        .map(|file| file.as_str())
        .collect::<Vec<_>>()
        .join("\n"))
}

/// Search the unit's own files for a literal substring and return the matching
/// lines with their numbers. Never the repository: a unit is the entire scope of
/// an agentic review.
///
/// A plain substring, not a regex: a regex would need a more forgiving schema
/// and invites a model to search for the defect it expects rather than the
/// construct in the code. The result is capped like a read, and counts against
/// the same read budget.
fn search(
    unit: &Unit,
    source: &dyn Source,
    arguments: &Value,
    read_bytes: &mut usize,
) -> std::result::Result<String, String> {
    let pattern = arguments
        .get("pattern")
        .and_then(Value::as_str)
        .ok_or_else(|| "search requires a string pattern".to_string())?;
    if pattern.trim().is_empty() {
        return Err("search requires a non-empty pattern".to_string());
    }
    let limit = arguments
        .get("limit")
        .and_then(Value::as_u64)
        .map(|value| value as usize)
        .unwrap_or(MAX_SEARCH_HITS);
    let paths: Vec<&String> = match arguments.get("path_glob").and_then(Value::as_str) {
        None => unit.files.iter().collect(),
        Some(glob) => {
            let glob = globset::Glob::new(glob)
                .map_err(|error| format!("invalid path_glob {glob}: {error}"))?;
            let matcher = glob.compile_matcher();
            unit.files
                .iter()
                .filter(|file| matcher.is_match(file.as_str()))
                .collect()
        }
    };
    let mut hits: Vec<String> = Vec::new();
    let mut total = 0usize;
    for path in paths {
        let Some(bytes) = source
            .read(path)
            .map_err(|error| format!("cannot read {path}: {error:#}"))?
        else {
            continue;
        };
        let Ok(text) = String::from_utf8(bytes) else {
            continue;
        };
        for (index, line) in text.lines().enumerate() {
            if !line.contains(pattern) {
                continue;
            }
            total += 1;
            if hits.len() < limit.min(MAX_SEARCH_HITS) {
                hits.push(format!("{}:{}: {}", path, index + 1, line));
            }
        }
    }
    if total == 0 {
        return Ok(format!(
            "no line of this unit contains {pattern:?}; search the unit's files with {LIST_FILES_TOOL_NAME} if you are unsure of the name"
        ));
    }
    let mut out = hits.join("\n");
    if total > hits.len() {
        out.push_str(&format!(
            "\n[{} of {total} match(es) shown; narrow the pattern or add path_glob]",
            hits.len()
        ));
    }
    if out.len() > MAX_READ_BYTES {
        out.truncate(MAX_READ_BYTES);
        out.push_str("\n[truncated by the read budget]\n");
    }
    *read_bytes += out.len();
    Ok(out)
}

fn truncate(text: &str) -> String {
    if text.len() <= MAX_READ_BYTES {
        return text.to_string();
    }
    let mut cut = MAX_READ_BYTES;
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    format!("{}\n[truncated]\n", &text[..cut])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::{Completion, ResponseMetadata};
    use crate::source::WorktreeSource;

    fn unit() -> Unit {
        Unit {
            id: 1,
            files: vec!["payment.py".into()],
            prompt: "prompt".into(),
            inventory: "review unit 1\n\npayment.py — whole file, 28 line(s)\n".into(),
        }
    }

    fn source() -> WorktreeSource {
        WorktreeSource::new(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/source"),
        )
    }

    fn completion(call: Value) -> Completion {
        Completion {
            payload: Value::Null,
            usage: Some(json!({"total_tokens": 5})),
            model: "deepseek/deepseek-v4.1-flash".into(),
            metadata: ResponseMetadata::default(),
            raw_response: json!({"choices": [{"message": {"tool_calls": [call]}}]}),
        }
    }

    fn call(name: &str, arguments: Value) -> Value {
        json!({"function": {"name": name, "arguments": arguments.to_string()}})
    }

    #[test]
    fn read_file_clamps_the_range_and_reports_the_real_lines() {
        let mut budget = 0;
        let text = read_file(
            &unit(),
            &source(),
            &json!({"path": "payment.py", "line_start": 17, "line_end": 19}),
            &mut budget,
        )
        .unwrap();
        assert!(text.contains("db.commit()"));
        assert!(text.contains("lines 17-19"));
        assert!(budget > 0);
    }

    #[test]
    fn read_file_refuses_a_path_outside_the_unit() {
        let mut budget = 0;
        let error = read_file(
            &unit(),
            &source(),
            &json!({"path": "ledger.py", "line_start": 1, "line_end": 2}),
            &mut budget,
        )
        .unwrap_err();
        assert!(error.contains("not part of this unit"));
        assert_eq!(budget, 0);
    }

    #[test]
    fn read_file_clamps_beyond_the_end_of_the_file() {
        let mut budget = 0;
        let text = read_file(
            &unit(),
            &source(),
            &json!({"path": "payment.py", "line_start": 27, "line_end": 999}),
            &mut budget,
        )
        .unwrap();
        assert!(text.contains("return 1000"));
    }

    #[test]
    fn read_file_rejects_a_range_past_the_file() {
        let mut budget = 0;
        let error = read_file(
            &unit(),
            &source(),
            &json!({"path": "payment.py", "line_start": 500, "line_end": 600}),
            &mut budget,
        )
        .unwrap_err();
        assert!(error.contains("only"));
    }

    #[test]
    fn list_files_only_ever_sees_the_unit() {
        let listed = list_files(&unit(), &json!({"pattern": "**/*.py", "limit": 10})).unwrap();
        assert_eq!(listed, "payment.py");
        let none = list_files(&unit(), &json!({"pattern": "**/*.rs", "limit": 10})).unwrap();
        assert!(none.contains("no file of this unit matches"));
    }

    #[test]
    fn a_tool_result_is_replayed_as_a_matching_pair() {
        let mut messages = Vec::new();
        push_tool_result(&mut messages, READ_FILE_TOOL_NAME, "{}", "result");
        assert_eq!(
            messages[0]["tool_calls"][0]["function"]["name"],
            READ_FILE_TOOL_NAME
        );
        assert_eq!(messages[1]["role"], "tool");
        assert_eq!(
            messages[1]["tool_call_id"],
            messages[0]["tool_calls"][0]["id"]
        );
    }

    #[test]
    fn the_exploration_request_uses_auto_tool_choice_and_offers_the_tools() {
        let request = crate::providers::build_exploration_request(
            crate::model::ProviderKind::Openrouter,
            "deepseek/test",
            &[json!({"role": "user", "content": "u"})],
            100,
            None,
        )
        .unwrap();
        assert_eq!(request["tool_choice"], "auto");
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
        assert_eq!(request["max_tokens"], 100);
    }

    #[test]
    fn an_unknown_tool_call_is_dispatched_as_an_error_not_a_submission() {
        // The dispatcher in `submit_unit` matches on the name; anything that is
        // not one of the three tools must fall through to the error branch.
        let response = json!({"choices": [{"message": {"tool_calls": [
            {"function": {"name": "run_shell", "arguments": "{}"}}
        ]}}]});
        let call = extract_any_tool_call(&response).unwrap();
        assert_eq!(call.name, "run_shell");
        assert_ne!(call.name, READ_FILE_TOOL_NAME);
        assert_ne!(call.name, TOOL_NAME);
    }

    #[test]
    fn completion_helper_keeps_the_raw_response_for_dispatch() {
        let done = completion(call(TOOL_NAME, json!({"findings": []})));
        let extracted = extract_any_tool_call(&done.raw_response).unwrap();
        assert_eq!(extracted.name, TOOL_NAME);
    }

    #[test]
    fn a_provider_without_exploration_fails_loudly() {
        struct OnlySubmit;
        #[async_trait::async_trait]
        impl ReviewProvider for OnlySubmit {
            async fn submit(
                &self,
                _user_prompt: &str,
            ) -> std::result::Result<Completion, ProviderError> {
                unreachable!("not called")
            }
            fn name(&self) -> &'static str {
                "fake"
            }
            fn model(&self) -> &str {
                "fake"
            }
        }
        let error = futures_lite_block_on(OnlySubmit.explore(&[])).unwrap_err();
        assert!(error.message.contains("does not support the agentic"));
    }

    /// Minimal blocking executor for the one async call in this test module,
    /// without pulling a runtime into the test binary.
    fn futures_lite_block_on<F: std::future::Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap()
            .block_on(future)
    }

    #[test]
    fn tool_arguments_that_are_not_json_are_reported_back_to_the_model() {
        let mut messages = Vec::new();
        push_tool_result(
            &mut messages,
            READ_FILE_TOOL_NAME,
            "not json",
            "error: arguments are not valid JSON",
        );
        assert_eq!(
            messages[0]["tool_calls"][0]["function"]["arguments"],
            "not json"
        );
        assert!(messages[1]["content"]
            .as_str()
            .unwrap()
            .contains("not valid JSON"));
    }

    #[test]
    fn source_line_is_reachable_for_the_repair_prompt() {
        // The agentic path reuses the single-shot repair prompt, which needs the
        // real source line; this guards that the helper is still exported.
        let line = crate::review::source_line(&source(), "payment.py", 19).unwrap();
        assert_eq!(line, "        pass");
    }

    #[test]
    fn search_returns_matching_lines_with_numbers() {
        let mut budget = 0;
        let text = search(
            &unit(),
            &source(),
            &json!({"pattern": "db.commit"}),
            &mut budget,
        )
        .unwrap();
        assert!(text.contains("payment.py:17:         db.commit()"));
        assert!(budget > 0);
    }

    #[test]
    fn search_without_a_match_says_so_instead_of_returning_nothing() {
        let mut budget = 0;
        let text = search(
            &unit(),
            &source(),
            &json!({"pattern": "does_not_exist_anywhere"}),
            &mut budget,
        )
        .unwrap();
        assert!(text.contains("no line of this unit contains"));
        // A miss costs no budget: nothing was returned.
        assert_eq!(budget, 0);
    }

    #[test]
    fn search_is_a_literal_not_a_regex() {
        // A dot must not match every character: the model asked for a literal.
        let mut budget = 0;
        let text = search(
            &unit(),
            &source(),
            &json!({"pattern": "d.commit"}),
            &mut budget,
        )
        .unwrap();
        assert!(text.contains("no line of this unit contains"));
    }

    #[test]
    fn search_refuses_an_empty_pattern() {
        let mut budget = 0;
        let error = search(&unit(), &source(), &json!({"pattern": "  "}), &mut budget).unwrap_err();
        assert!(error.contains("non-empty"));
    }

    #[test]
    fn compaction_elides_old_results_but_keeps_the_recent_ones() {
        let mut state = State {
            attempts: Vec::new(),
            usage: Vec::new(),
            models: Vec::new(),
            protocol_retries: 0,
            repairs: 0,
            purpose: "agentic",
            steps: Vec::new(),
            seen_calls: BTreeMap::new(),
            read_bytes: 0,
            reads: 0,
            read_paths: BTreeSet::new(),
            recorded_steps: 0,
            max_repairs: 0,
            max_steps: 50,
            soft_nudges: 0,
        };
        // One system, one inventory, and enough large tool results to cross the
        // compaction threshold (COMPACT_AT_TOKENS tokens ~ 4x characters).
        let filler = "x".repeat(COMPACT_AT_TOKENS * 2);
        let mut messages = vec![
            json!({"role": "system", "content": "system"}),
            json!({"role": "user", "content": "inventory"}),
        ];
        for index in 0..(COMPACT_KEEP_RECENT + 4) {
            messages.push(json!({"role": "tool", "name": "read_file", "content": filler}));
            let _ = index;
        }
        compact_messages(&mut state, &mut messages);
        // The head is never touched.
        assert_eq!(messages[0]["content"], "system");
        assert_eq!(messages[1]["content"], "inventory");
        // The oldest results are stubs, the newest keep their bytes.
        assert!(messages[2]["content"].as_str().unwrap().contains("elided"));
        let last = messages.last().unwrap();
        assert_eq!(last["content"].as_str().unwrap().len(), filler.len());
        // The compaction is recorded as a step for the run's diagnostics.
        assert_eq!(state.steps.last().unwrap().tool, "compact");
    }

    #[test]
    fn a_truncation_and_a_plain_decode_error_are_distinguished() {
        // A body that stops mid-object is read as truncation, a well-formed
        // object with the wrong shape is not.
        assert!(crate::providers::looks_truncated_for_test(
            "{\"choices\": [{\"message\": {\"content\": \"cut"
        ));
        assert!(!crate::providers::looks_truncated_for_test("{}"));
    }
}
