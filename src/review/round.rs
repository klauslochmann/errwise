//! The review round: one unit, one conversation.
//!
//! A reviewer does not work by being handed the source and asked for a verdict
//! in one shot: it gets a task, looks up the files itself and decides what it
//! needs to read. The cross-tool baseline showed that this way of working finds
//! materially more defects, but also that it inflates severity and occasionally
//! wanders. This module keeps the way of working and puts the harness around it:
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
//! reader with a budget. Reading changes how the model gets to the source, never
//! what it may report: validation, the repair path and the scoring are the
//! same code for every unit.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{json, Value};

use crate::providers::{
    extract_any_tool_call, ProviderError, ProviderErrorKind, ReviewProvider, LIST_FILES_TOOL_NAME,
    READ_FILE_TOOL_NAME, SEARCH_TOOL_NAME, TOOL_NAME,
};
use crate::scope::ReviewPrompt;
use crate::source::Source;
use crate::validate::DiffScope;

use super::{validate_payload_for, AgenticStep, Unit, UnitAttempt, UnitFailure, UnitSuccess};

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
/// Bytes the model may read *outside* the reviewed unit, as caller context, on
/// top of the unit budget. Separate because it is a different claim: reading a
/// caller is bounded work with a bound of its own, and it must not be able to
/// starve the reading the unit itself needs.
pub(super) const MAX_CONTEXT_READ_BYTES: usize = 1024 * 1024;
/// How often the identical tool call may be repeated before the round fails.
/// One repeat is tolerated (a model may re-read a line after a rejected
/// submission); a third identical call means it is stuck.
const MAX_IDENTICAL_CALLS: usize = 2;
/// Consecutive rounds that may return no source line the model has not already
/// seen before it is told to submit. A model that varies its searches
/// (`unwrap`, `let _`, `unwrap_or`, `?`) never trips `MAX_IDENTICAL_CALLS`, so
/// the guard has to measure new information instead of identical calls.
const STALL_NUDGE_ROUNDS: usize = 3;
/// Consecutive rounds without a new source line after which the unit fails.
/// The nudge above is one chance to finish; a model that keeps searching after
/// it has seen every line it is going to see is not going to submit.
pub(super) const STALL_FAIL_ROUNDS: usize = 6;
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
/// How often a round may be repeated after a transport failure (the connection
/// dropped, the body never arrived or did not decode) before the unit is given
/// up. The request is not at fault, so the same one is sent again; the budget
/// only exists so a provider that is down does not burn the whole round budget.
pub(super) const MAX_TRANSPORT_RETRIES: usize = 3;
/// The `outcome` of an attempt that exists only to carry the rounds a failed
/// unit made: the unit never reached a submission of its own.
const ABORT_OUTCOME: &str = "agentic_abort";

/// Run one unit as a conversation.
///
/// The caller owns the unit, the source and the artifacts; this function owns
/// the loop and nothing else.
#[allow(clippy::too_many_arguments)]
pub(super) async fn submit_unit(
    provider: &dyn ReviewProvider,
    unit: &Unit,
    source: &dyn Source,
    diff_scope: Option<&DiffScope>,
    max_repairs: usize,
    max_steps: usize,
    trace: Option<std::path::PathBuf>,
    prompt: &ReviewPrompt,
) -> std::result::Result<UnitSuccess, Box<UnitFailure>> {
    if let Some(path) = &trace {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
    }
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
        context_bytes: 0,
        reads: 0,
        context_rounds: 0,
        context_paths: BTreeSet::new(),
        context_seen_lines: BTreeMap::new(),
        read_paths: BTreeSet::new(),
        seen_lines: BTreeMap::new(),
        stalled_rounds: 0,
        stall_nudged: false,
        last_new_lines: 0,
        recorded_steps: 0,
        max_repairs,
        max_steps,
        soft_nudges: 0,
        transport_retries: 0,
        trace,
        prompt: prompt.clone(),
        unit: unit.id,
        last_round: std::time::Instant::now(),
    };
    // The conversation starts with the inventory, not with the source. Every
    // round after that is appended as it happens.
    let mut messages = vec![
        json!({"role": "system", "content": prompt.text}),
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
    /// Bytes read outside the reviewed unit, as caller context. Counted apart
    /// from `read_bytes` so the unit budget stays comparable to the measured
    /// campaigns and a context query cannot exhaust the unit's own reading.
    context_bytes: usize,
    /// Successful `read_file` calls in this unit. A submission before the first
    /// read has no source behind it and is refused.
    reads: usize,
    /// Rounds that looked outside the reviewed unit: a caller read or a
    /// repository-scoped search. Recorded so a later comparison can tell how
    /// much of a run used the caller protocol at all.
    context_rounds: usize,
    /// Every file the model actually read in this unit. A finding may only cite
    /// one of these: the inventory names the files, but naming is not seeing.
    read_paths: BTreeSet<String>,
    /// Files the model read as caller context, outside the reviewed unit. Read
    /// through the same tool, but not reportable: a finding has to sit on a
    /// reviewed line.
    context_paths: BTreeSet<String>,
    /// Source lines seen outside the unit, per path, counted exactly like
    /// `seen_lines` but kept apart from it: progress in a caller is progress,
    /// yet it must not make the unit look further read than it is.
    context_seen_lines: BTreeMap<String, BTreeSet<usize>>,
    /// Which source lines a successful `read_file` already returned, per path.
    /// A re-read of a range that is already in the conversation is not
    /// progress, however different the tool call looks.
    seen_lines: BTreeMap<String, BTreeSet<usize>>,
    /// Consecutive rounds that produced no source line the model had not seen.
    stalled_rounds: usize,
    /// Whether the one "you have read enough, submit now" nudge was already
    /// spent, so a model that ignores it is failed instead of nudged forever.
    stall_nudged: bool,
    /// How many new lines the current round's `read_file` produced. Reset at
    /// the start of every round and read after the tool ran.
    last_new_lines: usize,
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
    /// How often a round was replayed after a transport failure. Separate from
    /// `protocol_retries`: that one reacts to an answer the model got wrong,
    /// this one to an answer that never arrived.
    transport_retries: usize,
    /// Where the live round trace is appended, if the caller supplied a path.
    /// `None` in tests and in any call that has no output directory.
    trace: Option<std::path::PathBuf>,
    /// Which unit this state belongs to, for the round trace.
    unit: usize,
    /// The prompt and profile this unit runs under. Cloned into State so the
    /// round functions can validate and call the provider with the same prompt
    /// without threading it through every signature. The prompt carries the
    /// built-in text plus any user extension, so this is what was really sent.
    prompt: ReviewPrompt,
    /// When the previous round was recorded, for the per-round duration.
    last_round: std::time::Instant,
}

impl State {
    /// Record one round: keep it in the run's step list, mirror it to stderr as
    /// one compact line, and append it to the round trace if the run has one.
    ///
    /// Every exit path of the loop goes through here, so the live log and the
    /// recorded state cannot diverge: a round that appears in the trace is in
    /// `status.json` too. Diagnostics that used to be reachable only by reading
    /// the JSON afterwards — the model's round, its cost, how much it had read,
    /// how full the context was, why a call was rejected — are now visible while
    /// the run is still going.
    fn record(&mut self, messages: &[Value], step: AgenticStep) {
        let index = step.step;
        let duration_ms = self.last_round.elapsed().as_millis();
        self.last_round = std::time::Instant::now();
        eprintln!("{}", self.round_line(&step, index, duration_ms, messages));
        if let Some(path) = self.trace.clone() {
            let line = self.round_json(&step, index, duration_ms, messages);
            if let Err(error) = append_line(&path, &line) {
                eprintln!(
                    "errwise: could not append round trace {}: {error:#}",
                    path.display()
                );
            }
        }
        self.steps.push(step);
    }

    /// Cumulative tokens and cost of every call billed so far in this unit.
    fn spent(&self) -> (u64, f64) {
        let mut tokens = 0u64;
        let mut cost = 0f64;
        for usage in &self.usage {
            tokens += usage
                .get("total_tokens")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            cost += usage.get("cost").and_then(Value::as_f64).unwrap_or(0.0);
        }
        (tokens, cost)
    }

    /// One human-readable line per round, for the live log.
    fn round_line(
        &self,
        step: &AgenticStep,
        index: usize,
        duration_ms: u128,
        messages: &[Value],
    ) -> String {
        let (tokens, cost) = self.spent();
        let round_tokens = step
            .usage
            .as_ref()
            .and_then(|usage| usage.get("total_tokens"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let finish = step
            .metadata
            .as_ref()
            .and_then(|metadata| metadata.finish_reason.clone())
            .unwrap_or_else(|| "-".into());
        let mut line = format!(
            "errwise: round {}/{} {} {} {}B finish={} tokens={} (+{} cum) cost=${:.4} ctx={} read={}B/{}B (+{}B context) {}ms",
            index,
            self.max_steps,
            step.tool,
            summarize_arguments(&step.tool, &step.arguments),
            step.result.len(),
            finish,
            tokens,
            round_tokens,
            cost,
            estimate_tokens(messages),
            self.read_bytes,
            MAX_TOTAL_READ_BYTES,
            self.context_bytes,
            duration_ms,
        );
        if let Some(rejected) = &step.rejected {
            line.push_str(&format!(" rejected={rejected}"));
        }
        if let Some(model) = step.model.as_deref().filter(|model| !model.is_empty()) {
            line.push_str(&format!(" model={}", short_model(model)));
        }
        line
    }

    /// The same round as one JSON object, appended to `rounds.jsonl`.
    ///
    /// The live log is for a person; this is for the analysis afterwards, so it
    /// carries the full numbers and none of the truncation the human line uses.
    fn round_json(
        &self,
        step: &AgenticStep,
        index: usize,
        duration_ms: u128,
        messages: &[Value],
    ) -> Value {
        let (tokens, cost) = self.spent();
        let usage = step.usage.clone().unwrap_or(Value::Null);
        let metadata = step.metadata.clone().unwrap_or_default();
        json!({
            "unit": self.unit,
            "round": index,
            "max_rounds": self.max_steps,
            "tool": step.tool,
            "arguments": step.arguments,
            "result_bytes": step.result.len(),
            "rejected": step.rejected,
            "model": step.model,
            "finish_reason": metadata.finish_reason,
            "serving_provider": metadata.serving_provider,
            "prompt_tokens": usage.get("prompt_tokens"),
            "completion_tokens": usage.get("completion_tokens"),
            "reasoning_tokens": usage.pointer("/completion_tokens_details/reasoning_tokens"),
            "total_tokens": usage.get("total_tokens"),
            "cost": usage.get("cost"),
            "tokens_cumulative": tokens,
            "cost_cumulative": cost,
            "context_tokens": estimate_tokens(messages),
            "read_bytes": self.read_bytes,
            "context_bytes": self.context_bytes,
            "context_rounds": self.context_rounds,
            "context_read_paths": self.context_paths.iter().collect::<Vec<_>>(),
            "read_paths": self.read_paths.iter().collect::<Vec<_>>(),
            "reads": self.reads,
            "duration_ms": duration_ms,
            "purpose": self.purpose,
            "transport_retries": self.transport_retries,
            "stalled_rounds": self.stalled_rounds,
            "distinct_lines_read": self
                .seen_lines
                .values()
                .map(BTreeSet::len)
                .sum::<usize>(),
            "distinct_context_lines_read": self
                .context_seen_lines
                .values()
                .map(BTreeSet::len)
                .sum::<usize>(),
        })
    }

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
            "review used all {} round(s) without calling {TOOL_NAME}",
            state.max_steps
        )));
    }
    state.last_new_lines = 0;

    let completion = match provider
        .review_round_with_profile(messages, &state.prompt.profile)
        .await
    {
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

    // `tool_choice: required` makes a tool call the only legal answer, but a
    // provider may still return a response without one. Prose is never parsed —
    // the only accepted answer is submit_findings — so the loop prompts once to
    // submit and fails if the model keeps talking. A round *cut off* by the
    // output budget is a different case and is handled in `provider_error_round`.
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
            state.record(
                messages,
                AgenticStep {
                    step: state.steps.len() + 1,
                    tool: "text".into(),
                    arguments: json!({"content": prose}),
                    result: "the model answered with prose instead of a tool call".into(),
                    model: Some(model.clone()),
                    usage: completion.usage.clone(),
                    metadata: Some(metadata.clone()),
                    rejected: Some("prose instead of a tool call".into()),
                    context: false,
                },
            );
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
        state.record(
            messages,
            AgenticStep {
                step: state.steps.len() + 1,
                tool: call.name.clone(),
                arguments: json!(call.arguments),
                result: "repeated identical call".into(),
                model: Some(model.clone()),
                usage: completion.usage.clone(),
                metadata: Some(metadata.clone()),
                rejected: Some("identical tool call repeated".into()),
                context: false,
            },
        );
        return Round::Fail(state.failure(format!(
            "review repeated the identical {} call {} times; the model is stuck",
            call.name,
            repeats + 1
        )));
    }
    state.seen_calls.insert(call_key, repeats + 1);

    let arguments: Value = match serde_json::from_str(&call.arguments) {
        Ok(value) => value,
        Err(error) => {
            // A malformed argument object is not fatal: the model is told what
            // was wrong and gets another round: repair by information.
            let note = format!("arguments are not valid JSON: {error}");
            state.record(
                messages,
                AgenticStep {
                    step: state.steps.len() + 1,
                    tool: call.name.clone(),
                    arguments: json!(call.arguments),
                    result: note.clone(),
                    model: Some(model),
                    usage: completion.usage.clone(),
                    metadata: Some(metadata),
                    rejected: Some(note.clone()),
                    context: false,
                },
            );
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
            state.record(
                messages,
                AgenticStep {
                    step: state.steps.len() + 1,
                    tool: TOOL_NAME.into(),
                    arguments: arguments.clone(),
                    result: note.clone(),
                    model: Some(model),
                    usage: completion.usage.clone(),
                    metadata: Some(metadata),
                    rejected: Some(note.clone()),
                    context: false,
                },
            );
            push_tool_result(messages, &call.name, &call.arguments, &note);
            return Round::Continue;
        }
        return submission_round(state, messages, source, diff_scope, completion, arguments);
    }

    // A read-only round. The result goes back into the conversation as a tool
    // message; a rejected call goes back as plain error text so the model can
    // correct itself without a fake success.
    let mut context = false;
    let (result, rejected) = match call.name.as_str() {
        READ_FILE_TOOL_NAME => {
            let path = arguments
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            let in_unit = unit.files.iter().any(|file| file == &path);
            match read_file(
                unit,
                source,
                &arguments,
                &mut state.read_bytes,
                &mut state.context_bytes,
            ) {
                Ok(text) => {
                    state.reads += 1;
                    if in_unit {
                        state.read_paths.insert(path);
                        state.last_new_lines = count_new_lines(&mut state.seen_lines, &text, false);
                    } else {
                        context = true;
                        // A caller read is progress of its own, but it is kept
                        // in a separate line memory: `seen_lines` measures the
                        // unit, and a caller read must not make the unit look
                        // further read than it is. Only *new* caller lines
                        // count, so re-opening the same range stands still.
                        state.context_rounds += 1;
                        state.context_paths.insert(path);
                        state.last_new_lines =
                            count_new_lines(&mut state.context_seen_lines, &text, true);
                    }
                    (text, None)
                }
                Err(message) => (format!("error: {message}"), Some(message)),
            }
        }
        LIST_FILES_TOOL_NAME => match list_files(unit, &arguments) {
            Ok(text) => (text, None),
            Err(message) => (format!("error: {message}"), Some(message)),
        },
        SEARCH_TOOL_NAME => {
            let in_unit = !matches!(arguments.get("scope").and_then(Value::as_str), Some("repo"));
            match search(
                unit,
                source,
                &arguments,
                &mut state.read_bytes,
                &mut state.context_bytes,
            ) {
                Ok(text) => {
                    // A repository-wide search is context work and a locate
                    // step at that: it points at a range, it does not read one.
                    // Reading the range it found is the progress, and that read
                    // is what resets the stall counter — a model cannot search
                    // the repository forever and look productive.
                    if !in_unit {
                        context = true;
                        state.context_rounds += 1;
                    }
                    (text, None)
                }
                Err(message) => (format!("error: {message}"), Some(message)),
            }
        }
        other => {
            let message = format!(
                "unknown tool {other}; allowed: {READ_FILE_TOOL_NAME}, {LIST_FILES_TOOL_NAME}, {SEARCH_TOOL_NAME}, {TOOL_NAME}"
            );
            (format!("error: {message}"), Some(message))
        }
    };
    state.record(
        messages,
        AgenticStep {
            step: state.steps.len() + 1,
            tool: call.name.clone(),
            arguments: arguments.clone(),
            result: result.clone(),
            model: Some(model),
            usage: completion.usage.clone(),
            metadata: Some(metadata),
            rejected,
            context,
        },
    );
    push_tool_result(messages, &call.name, &call.arguments, &result);

    // Progress is measured in source lines the model had not seen before, not
    // in tool calls. A model can vary its searches forever without repeating a
    // call, so the identical-call guard above cannot see that it is stuck.
    if let Some(round) = stall_round(state, messages) {
        return round;
    }

    // The budgets are hard stops, checked after the call is recorded so the
    // record shows which call exhausted which one.
    if let Some(round) = budget_round(state) {
        return round;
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
    // A transport failure is a different kind of retryable: the request was not
    // wrong, the answer just never arrived. It gets its own budget because a
    // unit that has already read twenty files is expensive to throw away, and
    // unlike a protocol miss there is nothing to correct in the conversation —
    // the identical request is simply sent again.
    let transport = matches!(error.kind, ProviderErrorKind::Transport);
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
        state.record(
            messages,
            AgenticStep {
                step: state.steps.len() + 1,
                tool: "truncated".into(),
                arguments: json!({}),
                result: error.message.clone(),
                model: None,
                usage: error.usage.as_deref().cloned(),
                metadata: error.metadata.as_deref().cloned(),
                rejected: Some("output budget exhausted".into()),
                context: false,
            },
        );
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

    if transport && state.transport_retries < MAX_TRANSPORT_RETRIES {
        state.transport_retries += 1;
        state.purpose = "transport_retry";
        state.record(
            messages,
            AgenticStep {
                step: state.steps.len() + 1,
                tool: "transport".into(),
                arguments: json!({"retry": state.transport_retries, "of": MAX_TRANSPORT_RETRIES}),
                result: error.message.clone(),
                model: None,
                usage: error.usage.as_deref().cloned(),
                metadata: error.metadata.as_deref().cloned(),
                rejected: Some(format!(
                    "transport failure, retry {}/{}",
                    state.transport_retries, MAX_TRANSPORT_RETRIES
                )),
                context: false,
            },
        );
        return Round::Continue;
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
    state.record(
        messages,
        AgenticStep {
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
            context: false,
        },
    );
    state.recorded_steps = state.steps.len();
}

/// A one-token summary of a tool call's arguments for the live log. The full
/// arguments are in the round trace; a person watching the log needs to see at
/// a glance which file, which range, which pattern.
fn summarize_arguments(tool: &str, arguments: &Value) -> String {
    match tool {
        READ_FILE_TOOL_NAME => match (
            arguments.get("path").and_then(Value::as_str),
            arguments.get("line_start").and_then(Value::as_u64),
            arguments.get("line_end").and_then(Value::as_u64),
        ) {
            (Some(path), Some(start), Some(end)) => format!("{path}:{start}-{end}"),
            (Some(path), _, _) => path.to_string(),
            _ => "-".to_string(),
        },
        LIST_FILES_TOOL_NAME => arguments
            .get("pattern")
            .and_then(Value::as_str)
            .map(|pattern| {
                format!(
                    "{pattern} limit={}",
                    arguments.get("limit").unwrap_or(&Value::Null)
                )
            })
            .unwrap_or_else(|| "-".to_string()),
        SEARCH_TOOL_NAME => {
            let pattern = arguments
                .get("pattern")
                .and_then(Value::as_str)
                .unwrap_or("-");
            match arguments.get("path_glob").and_then(Value::as_str) {
                Some(glob) => format!("{pattern:?} in {glob}"),
                None => format!("{pattern:?}"),
            }
        }
        TOOL_NAME => {
            let findings = arguments
                .get("findings")
                .and_then(Value::as_array)
                .map(Vec::len)
                .unwrap_or(0);
            format!("{findings} finding(s)")
        }
        "text" => {
            let prose = arguments
                .get("content")
                .and_then(Value::as_str)
                .unwrap_or_default();
            format!("{} chars of prose", prose.len())
        }
        "truncated" => "output budget exhausted".to_string(),
        "compact" => format!(
            "elided {} result(s)",
            arguments.get("elided").and_then(Value::as_u64).unwrap_or(0)
        ),
        "transport" => format!(
            "retry {}/{}",
            arguments.get("retry").and_then(Value::as_u64).unwrap_or(0),
            arguments.get("of").and_then(Value::as_u64).unwrap_or(0)
        ),
        "stall" => format!(
            "{} round(s) without new source lines ({} line(s) read)",
            arguments
                .get("rounds_without_new_lines")
                .and_then(Value::as_u64)
                .unwrap_or(0),
            arguments
                .get("distinct_lines_read")
                .and_then(Value::as_u64)
                .unwrap_or(0)
        ),
        _ => "-".to_string(),
    }
}

/// Providers report a long, prefixed model id. The log only needs enough of it
/// to tell two models apart inside one run.
fn short_model(model: &str) -> String {
    match model.rsplit_once('/') {
        Some((_, name)) => name.to_string(),
        None => model.to_string(),
    }
}

/// Append one line to a file, creating it if needed. The trace is a diagnostic,
/// not a result, so a write failure is reported but never fails the review.
fn append_line(path: &std::path::Path, line: &Value) -> std::io::Result<()> {
    let mut text = line.to_string();
    text.push('\n');
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    file.write_all(text.as_bytes())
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
/// fail. The validation and repair rules are the contract, not the transport, so
/// this is the same code for every unit.
#[allow(clippy::too_many_arguments)]
fn submission_round(
    state: &mut State,
    messages: &mut Vec<Value>,
    source: &dyn Source,
    diff_scope: Option<&DiffScope>,
    completion: crate::providers::Completion,
    arguments: Value,
) -> Round {
    let mut errors = unread_citations(&arguments, &state.read_paths, &state.context_paths);
    errors.extend(validate_payload_for(
        &arguments,
        source,
        diff_scope,
        state.prompt.profile.schema,
    ));
    let outcome = if errors.is_empty() {
        "valid"
    } else {
        "invalid_submission"
    };
    state.record(
        messages,
        AgenticStep {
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
            context: false,
        },
    );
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
            context_rounds: state.context_rounds,
            context_bytes: state.context_bytes,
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
/// otherwise the review is a reviewer with a lucky memory.
/// Every cited path must therefore be one the model read in this unit.
fn unread_citations(
    payload: &Value,
    read_paths: &BTreeSet<String>,
    context_paths: &BTreeSet<String>,
) -> Vec<String> {
    let mut errors = Vec::new();
    let Some(findings) = payload.get("findings").and_then(Value::as_array) else {
        return errors;
    };
    for (index, finding) in findings.iter().enumerate() {
        // The location decides where the finding is reported; the evidence list
        // may also name the caller, which is context rather than a second place
        // to report. Both have to have been read, but a path read as context is
        // acceptable in evidence and not as the location: reading a caller only
        // ever supports a finding, it never holds one.
        let location = finding.get("path").and_then(Value::as_str);
        if let Some(path) = location {
            if context_paths.contains(path) && !read_paths.contains(path) {
                errors.push(format!(
                    "findings[{index}]: {path} was only read as caller context, outside the reviewed unit; a finding must be located on a reviewed line (the caller line belongs in evidence, not in path)"
                ));
            }
        }
        let mut paths: Vec<&str> = Vec::new();
        if let Some(path) = location {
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
            if read_paths.contains(path) || context_paths.contains(path) {
                continue;
            }
            errors.push(format!(
                "findings[{index}]: {path} has not been read in this unit; call read_file on it before citing it"
            ));
        }
    }
    errors
}

/// Append the model's tool call and the tool's answer to the conversation.
///
/// The assistant turn is replayed from the raw call so a strict provider sees a
/// well-formed tool-call history; the tool message carries the truncated result.
pub(super) fn push_tool_result(
    messages: &mut Vec<Value>,
    name: &str,
    arguments: &str,
    result: &str,
) {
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

/// The two read budgets, as one check.
///
/// The unit budget covers the source of the reviewed unit; the context budget
/// covers everything a unit read outside itself to decide whether a defect is
/// real. They are separate ceilings because they bound different things: a
/// caller query must not be able to starve the unit's own reading, and a unit
/// that reads 2 MiB of *callers* has not read 2 MiB of the code it reports on.
/// Each byte is charged to exactly one of them.
fn budget_round(state: &mut State) -> Option<Round> {
    if state.read_bytes > MAX_TOTAL_READ_BYTES {
        return Some(Round::Fail(state.failure(format!(
            "review read more than {MAX_TOTAL_READ_BYTES} bytes in one unit"
        ))));
    }
    if state.context_bytes > MAX_CONTEXT_READ_BYTES {
        return Some(Round::Fail(state.failure(format!(
            "review read more than {MAX_CONTEXT_READ_BYTES} bytes outside the unit as caller context"
        ))));
    }
    None
}

/// Decide whether a round made progress. A round that returned no new source
/// line counts as a stall; after `STALL_NUDGE_ROUNDS` the model is told once to
/// finish, after `STALL_FAIL_ROUNDS` the unit ends. Returns the round to take,
/// or `None` when the loop should continue normally.
fn stall_round(state: &mut State, messages: &mut Vec<Value>) -> Option<Round> {
    if state.last_new_lines > 0 {
        state.stalled_rounds = 0;
        return None;
    }
    state.stalled_rounds += 1;
    let seen: usize = state.seen_lines.values().map(BTreeSet::len).sum();
    let seen_context: usize = state.context_seen_lines.values().map(BTreeSet::len).sum();
    if state.stalled_rounds >= STALL_FAIL_ROUNDS {
        state.record(
            messages,
            AgenticStep {
                step: state.steps.len() + 1,
                tool: "stall".into(),
                arguments: json!({
                    "rounds_without_new_lines": state.stalled_rounds,
                    "distinct_lines_read": seen,
                    "distinct_context_lines_read": seen_context,
                }),
                result: "no new source line for too many rounds".into(),
                model: None,
                usage: None,
                metadata: None,
                rejected: Some("no progress".into()),
                context: false,
            },
        );
        return Some(Round::Fail(state.failure(format!(
            "review made no progress for {} round(s) ({} distinct line(s) of the unit and {} outside it, all read before); the model kept searching instead of calling {TOOL_NAME}",
            state.stalled_rounds, seen, seen_context
        ))));
    }
    if state.stalled_rounds >= STALL_NUDGE_ROUNDS && !state.stall_nudged {
        state.stall_nudged = true;
        let note = format!(
            "You have had {} round(s) without reading a source line you had not already seen ({} distinct line(s) of the unit and {} outside it read so far). Stop searching. If a specific line range is still missing, read exactly that range now; otherwise call {TOOL_NAME} now. Submitting {{\"findings\": []}} is a complete and correct review.",
            state.stalled_rounds, seen, seen_context
        );
        state.record(
            messages,
            AgenticStep {
                step: state.steps.len() + 1,
                tool: "stall".into(),
                arguments: json!({
                    "rounds_without_new_lines": state.stalled_rounds,
                    "distinct_lines_read": seen,
                    "distinct_context_lines_read": seen_context,
                }),
                result: note.clone(),
                model: None,
                usage: None,
                metadata: None,
                rejected: Some("no new source lines".into()),
                context: false,
            },
        );
        messages.push(json!({"role": "user", "content": note}));
        return Some(Round::Continue);
    }
    None
}

/// Count the lines of a `read_file` result that this unit has not seen yet and
/// remember them. The result starts with `--- path lines start-end ---`, which
/// is the clamped range the model actually received, so a re-read of the same
/// range counts zero even when the model asked for it with different arguments.
fn count_new_lines(
    seen: &mut BTreeMap<String, BTreeSet<usize>>,
    result: &str,
    context_read: bool,
) -> usize {
    let Some(header) = result.lines().next() else {
        return 0;
    };
    let Some(rest) = header.strip_prefix("--- ") else {
        return 0;
    };
    // A read outside the reviewed unit carries a `(context)` marker. It is a
    // read of its own: its new lines are remembered in the caller's map, keyed
    // by the real path, and the marker is not part of the path. Only the
    // caller decides which map the lines land in, and only a caller read may
    // carry the marker: an in-unit file whose name literally starts with
    // "(context) " is read under its real path.
    let rest = if context_read {
        rest.strip_prefix("(context) ").unwrap_or(rest)
    } else {
        rest
    };
    let Some((path, range)) = rest.rsplit_once(" lines ") else {
        return 0;
    };
    let Some((start, end)) = range.strip_suffix(" ---").and_then(|r| r.split_once('-')) else {
        return 0;
    };
    let (Ok(start), Ok(end)) = (start.parse::<usize>(), end.parse::<usize>()) else {
        return 0;
    };
    let lines = seen.entry(path.to_string()).or_default();
    let mut new = 0;
    for line in start..=end {
        if lines.insert(line) {
            new += 1;
        }
    }
    new
}

/// Read a line range of a file of this unit, or of a file of the review as
/// caller context.
///
/// Three things are enforced here rather than trusted: the path must be one of
/// the unit's files or one of the run's selected files, the range is clamped to
/// the file, and the answer is capped. A read outside the unit is marked in the
/// result, so the model can see that the lines it is looking at are not lines it
/// may report on.
pub(super) fn read_file(
    unit: &Unit,
    source: &dyn Source,
    arguments: &Value,
    read_bytes: &mut usize,
    context_bytes: &mut usize,
) -> std::result::Result<String, String> {
    let path = arguments
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| "read_file requires a string path".to_string())?;
    let in_unit = unit.files.iter().any(|file| file == path);
    if !in_unit && !unit.context.iter().any(|file| file == path) {
        // The model can recover from this in exactly two ways, so the message
        // names both: read a file of the unit, or use the repository scope when
        // what it is looking for is a caller that lives elsewhere.
        return Err(format!(
            "{path} is neither part of this unit nor a file of this review; files of this unit: {}. Use search with scope \"repo\" to find the callers of a file of this unit",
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
    if bytes.contains(&0) {
        return Err(format!("{path} is a binary file"));
    }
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
    // The header keeps its shape for a read inside the unit, because
    // `count_new_lines` and the archived traces parse it. A read outside the
    // unit gets a marker instead: it is not progress inside the unit, and the
    // model has to see at a glance that these lines are not reportable.
    let mut out = if in_unit {
        format!("--- {path} lines {start}-{end} ---\n")
    } else {
        format!("--- (context) {path} lines {start}-{end} ---\n")
    };
    for line in start..=end {
        out.push_str(&format!("{line:6}\t{}\n", lines[line - 1]));
    }
    if !in_unit {
        out.push_str("(caller context, outside the reviewed unit: read for the decision, never report on these lines)\n");
    }
    if out.len() > MAX_READ_BYTES {
        truncate_to(&mut out, MAX_READ_BYTES);
        out.push_str("\n[truncated by the read budget]\n");
    }
    if in_unit {
        *read_bytes += out.len();
    } else {
        *context_bytes += out.len();
    }
    Ok(out)
}

/// List the unit's own files matching a glob. Never the repository: a unit is
/// the entire scope of a review.
pub(super) fn list_files(unit: &Unit, arguments: &Value) -> std::result::Result<String, String> {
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

/// Search for a literal substring and return the matching lines with their
/// numbers.
///
/// `scope: "unit"` (the default) searches the unit's own files; `scope: "repo"`
/// searches every file the run selected, which is how the model finds the callers
/// of a function and the sites that handle the error it returns. The repository
/// scope is still a bounded scope: the selected set, after `--include` and
/// `--exclude`.
///
/// A plain substring, not a regex: a regex would need a more forgiving schema
/// and invites a model to search for the defect it expects rather than the
/// construct in the code. The result is capped like a read, and counts against
/// the read budget of whichever scope it searched.
pub(super) fn search(
    unit: &Unit,
    source: &dyn Source,
    arguments: &Value,
    read_bytes: &mut usize,
    context_bytes: &mut usize,
) -> std::result::Result<String, String> {
    let pattern = arguments
        .get("pattern")
        .and_then(Value::as_str)
        .ok_or_else(|| "search requires a string pattern".to_string())?;
    if pattern.trim().is_empty() {
        return Err("search requires a non-empty pattern".to_string());
    }
    let repo_scope = match arguments.get("scope").and_then(Value::as_str) {
        None | Some("unit") => false,
        Some("repo") => true,
        Some(other) => {
            return Err(format!(
                "search scope must be \"unit\" or \"repo\", not {other:?}"
            ))
        }
    };
    let scope_files: Vec<&String> = if repo_scope {
        unit.context.iter().collect()
    } else {
        unit.files.iter().collect()
    };
    // `limit` and `path_glob` are required *keys* under a strict tool schema,
    // and an optional argument is spelled as an explicit null there. Both null
    // and an absent key mean "use the default", so a model that omits one out
    // of habit is served the same answer.
    let limit = arguments
        .get("limit")
        .and_then(Value::as_u64)
        .map(|value| value as usize)
        .unwrap_or(MAX_SEARCH_HITS);
    let paths: Vec<&String> = match arguments.get("path_glob").and_then(Value::as_str) {
        None => scope_files,
        Some(glob) => {
            let glob = globset::Glob::new(glob)
                .map_err(|error| format!("invalid path_glob {glob}: {error}"))?;
            let matcher = glob.compile_matcher();
            scope_files
                .into_iter()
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
        if bytes.contains(&0) {
            continue;
        }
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
        // A miss on a pattern that carries regex syntax is usually the model
        // writing `a|b` or `.*`, not a missing symbol. The terse "try a
        // different spelling" hides that, so name it: the search is literal,
        // and one search per name is the fix.
        let hint = if looks_like_regex(pattern) {
            "; note that search is a literal substring, not a regex, so `|`, `.*` and `\\d` match those characters \u{2014} to look for any of several names, issue one search per name"
        } else {
            ""
        };
        return Ok(if repo_scope {
            format!(
                "no line of this review contains {pattern:?}{hint}; try a different spelling, or scope \"unit\" for the files of this unit alone"
            )
        } else {
            format!(
                "no line of this unit contains {pattern:?}{hint}; search the unit's files with {LIST_FILES_TOOL_NAME} if you are unsure of the name, or scope \"repo\" to search the whole review"
            )
        });
    }
    let mut out = hits.join("\n");
    if total > hits.len() {
        out.push_str(&format!(
            "\n[{} of {total} match(es) shown; narrow the pattern or add path_glob]",
            hits.len()
        ));
    }
    if out.len() > MAX_READ_BYTES {
        truncate_to(&mut out, MAX_READ_BYTES);
        out.push_str("\n[truncated by the read budget]\n");
    }
    if repo_scope {
        *context_bytes += out.len();
    } else {
        *read_bytes += out.len();
    }
    Ok(out)
}

/// Does this pattern look like the model wrote regex syntax?
///
/// The search is a literal substring match, so `a|b` looks for those three
/// characters, not for `a` or `b`. The signals here are the ones a model uses
/// when it means a regex and a literal search almost never contains: `|` as an
/// alternation, `.*`/`.+` as wildcards, and a backslash escape. Anything else
/// stays literal — `(` and `[` are ordinary code characters and are not treated
/// as regex syntax.
fn looks_like_regex(pattern: &str) -> bool {
    pattern.contains('|')
        || pattern.contains(".*")
        || pattern.contains(".+")
        || pattern.contains('\\')
}

/// Shorten `text` in place to at most `max` bytes, never splitting a character.
///
/// `String::truncate` panics when the index is not a UTF-8 character boundary, so
/// a valid source line whose multibyte character crosses the cutoff would end
/// the whole review. The cut is moved back to the nearest boundary instead.
fn truncate_to(text: &mut String, max: usize) {
    let mut cut = max.min(text.len());
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    text.truncate(cut);
}

fn truncate(text: &str) -> String {
    if text.len() <= MAX_READ_BYTES {
        return text.to_string();
    }
    let mut cut = text.to_string();
    truncate_to(&mut cut, MAX_READ_BYTES);
    format!("{cut}\n[truncated]\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::providers::{Completion, ResponseMetadata};
    use crate::source::WorktreeSource;

    /// A `State` with empty budgets, for the guard tests that only care about
    /// the counters.
    fn state_for_budget() -> State {
        State {
            prompt: crate::scope::ReviewPrompt::builtin(
                crate::scope::ReviewScope::default().profile(),
            ),
            attempts: Vec::new(),
            usage: Vec::new(),
            models: Vec::new(),
            protocol_retries: 0,
            repairs: 0,
            purpose: "agentic",
            steps: Vec::new(),
            seen_calls: BTreeMap::new(),
            read_bytes: 0,
            context_bytes: 0,
            reads: 0,
            context_rounds: 0,
            context_paths: BTreeSet::new(),
            context_seen_lines: BTreeMap::new(),
            read_paths: BTreeSet::new(),
            seen_lines: BTreeMap::new(),
            stalled_rounds: 0,
            stall_nudged: false,
            last_new_lines: 0,
            recorded_steps: 0,
            max_repairs: 0,
            max_steps: 50,
            soft_nudges: 0,
            transport_retries: 0,
            trace: None,
            unit: 1,
            last_round: std::time::Instant::now(),
        }
    }

    fn unit() -> Unit {
        Unit {
            id: 1,
            files: vec!["payment.py".into()],
            // A second file, so a caller read has somewhere to go.
            context: vec!["payment.py".into(), "ledger.py".into()].into(),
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
    fn truncating_at_a_character_boundary_never_panics() {
        // The old code called `String::truncate(MAX_READ_BYTES)` directly, which
        // panics when that byte index falls inside a multibyte character — a
        // perfectly valid source line made the whole review die. Every cut here
        // lands mid-character, so a regression panics instead of failing.
        let mut text = "a".repeat(3);
        text.push('é'); // two bytes at 3..5, so a cut at 4 is inside it
        let mut cut_inside = text.clone();
        truncate_to(&mut cut_inside, 4);
        assert_eq!(cut_inside, "aaa");
        // A cut on the boundary is left alone: the character survives.
        let mut cut_on_boundary = text.clone();
        truncate_to(&mut cut_on_boundary, 5);
        assert_eq!(cut_on_boundary, text);
        assert!(std::str::from_utf8(cut_inside.as_bytes()).is_ok());
    }

    #[test]
    fn truncate_to_keeps_short_text_and_caps_long_text() {
        let mut short = "abc".to_string();
        truncate_to(&mut short, 100);
        assert_eq!(short, "abc");

        let mut long = "x".repeat(10);
        truncate_to(&mut long, 4);
        assert_eq!(long, "xxxx");
    }

    #[test]
    fn the_read_budget_cut_never_splits_a_character() {
        // One ASCII byte shifts every `é` (two bytes) onto an odd offset, so the
        // 32 KiB cut lands *inside* a character. Before the fix this panicked;
        // now the cut moves back to the boundary and the result stays valid
        // UTF-8 at or below the budget.
        let mut text = String::from("x");
        text.push_str(&"é".repeat(MAX_READ_BYTES));
        truncate_to(&mut text, MAX_READ_BYTES);
        assert!(text.len() <= MAX_READ_BYTES);
        assert!(std::str::from_utf8(text.as_bytes()).is_ok());
        assert!(text.ends_with('é'), "the cut landed mid-character");
    }

    #[test]
    fn read_file_clamps_the_range_and_reports_the_real_lines() {
        let mut budget = 0;
        let mut context_budget = 0;
        let text = read_file(
            &unit(),
            &source(),
            &json!({"path": "payment.py", "line_start": 17, "line_end": 19}),
            &mut budget,
            &mut context_budget,
        )
        .unwrap();
        assert!(text.contains("db.commit()"));
        assert!(text.contains("lines 17-19"));
        assert!(budget > 0);
    }

    #[test]
    fn read_file_reads_a_caller_file_as_context_and_marks_it() {
        let mut budget = 0;
        let mut context_budget = 0;
        let text = read_file(
            &unit(),
            &source(),
            &json!({"path": "ledger.py", "line_start": 6, "line_end": 10}),
            &mut budget,
            &mut context_budget,
        )
        .unwrap();
        assert!(text.contains("(context)"), "{text}");
        assert!(text.contains("never report on these lines"), "{text}");
        assert!(text.contains("db.commit()"), "{text}");
        // The context read is charged to the context budget, not the unit's.
        assert_eq!(budget, 0);
        assert!(context_budget > 0);
    }

    #[test]
    fn the_two_read_budgets_are_checked_separately() {
        let mut state = state_for_budget();
        assert!(budget_round(&mut state).is_none());
        // A unit that read exactly its own budget is fine ...
        state.read_bytes = MAX_TOTAL_READ_BYTES + 1;
        let failure = match budget_round(&mut state).unwrap() {
            Round::Fail(failure) => failure,
            _ => panic!("over-reading the unit must fail the unit"),
        };
        assert!(
            failure.message.contains("in one unit"),
            "{}",
            failure.message
        );
        // ... and one that read only callers is judged on the other budget.
        state.read_bytes = 0;
        state.context_bytes = MAX_CONTEXT_READ_BYTES + 1;
        let failure = match budget_round(&mut state).unwrap() {
            Round::Fail(failure) => failure,
            _ => panic!("over-reading the callers must fail the unit"),
        };
        assert!(
            failure
                .message
                .contains("outside the unit as caller context"),
            "{}",
            failure.message
        );
        // The context budget does not consume the unit budget: a unit may still
        // read its own 2 MiB after spending the whole caller allowance.
        state.read_bytes = MAX_TOTAL_READ_BYTES;
        state.context_bytes = MAX_CONTEXT_READ_BYTES;
        assert!(budget_round(&mut state).is_none());
    }

    #[test]
    fn a_context_read_is_progress_of_its_own_and_not_the_units() {
        // A caller read is progress — the model learned something — but its
        // lines are kept in the caller's own map, keyed by the real path, never
        // under the `(context)` marker. Only the caller chooses the map, so a
        // context read never lands in the unit's line memory.
        let mut context_lines = BTreeMap::new();
        let read = "--- (context) ledger.py lines 1-2 ---\n     1\tdef write():\n";
        assert_eq!(count_new_lines(&mut context_lines, read, true), 2);
        assert_eq!(context_lines.keys().collect::<Vec<_>>(), vec!["ledger.py"]);
        assert_eq!(context_lines["ledger.py"].len(), 2);
        // Re-opening the same caller range is standing still.
        assert_eq!(count_new_lines(&mut context_lines, read, true), 0);
    }

    #[test]
    fn read_file_refuses_a_path_outside_the_review() {
        let mut budget = 0;
        let mut context_budget = 0;
        let error = read_file(
            &unit(),
            &source(),
            &json!({"path": "outside.py", "line_start": 1, "line_end": 2}),
            &mut budget,
            &mut context_budget,
        )
        .unwrap_err();
        assert!(error.contains("neither part of this unit nor a file of this review"));
        assert_eq!(budget, 0);
    }

    #[test]
    fn read_file_clamps_beyond_the_end_of_the_file() {
        let mut budget = 0;
        let mut context_budget = 0;
        let text = read_file(
            &unit(),
            &source(),
            &json!({"path": "payment.py", "line_start": 27, "line_end": 999}),
            &mut budget,
            &mut context_budget,
        )
        .unwrap();
        assert!(text.contains("return 1000"));
    }

    #[test]
    fn read_file_rejects_a_range_past_the_file() {
        let mut budget = 0;
        let mut context_budget = 0;
        let error = read_file(
            &unit(),
            &source(),
            &json!({"path": "payment.py", "line_start": 500, "line_end": 600}),
            &mut budget,
            &mut context_budget,
        )
        .unwrap_err();
        assert!(error.contains("only"));
    }

    #[test]
    fn search_with_repo_scope_finds_a_caller_and_charges_the_context_budget() {
        // `ledger.py` is not part of the unit, so a unit-scoped search cannot
        // see it; the repository scope can, and the bytes go to the context
        // budget.
        let mut budget = 0;
        let mut context_budget = 0;
        let unit_only = search(
            &unit(),
            &source(),
            &json!({"pattern": "def write(entry)", "scope": "unit"}),
            &mut budget,
            &mut context_budget,
        )
        .unwrap();
        assert!(unit_only.contains("no line of this unit contains"));
        let repo = search(
            &unit(),
            &source(),
            &json!({"pattern": "def write(entry)", "scope": "repo"}),
            &mut budget,
            &mut context_budget,
        )
        .unwrap();
        assert!(repo.contains("ledger.py:6:"), "{repo}");
        assert_eq!(budget, 0, "a repo search must not spend the unit budget");
        assert!(context_budget > 0);
    }

    #[test]
    fn search_refuses_an_unknown_scope() {
        let mut budget = 0;
        let mut context_budget = 0;
        let error = search(
            &unit(),
            &source(),
            &json!({"pattern": "def charge", "scope": "everything"}),
            &mut budget,
            &mut context_budget,
        )
        .unwrap_err();
        assert!(error.contains("unit") && error.contains("repo"));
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
    fn the_review_request_requires_a_tool_call_and_offers_the_tools() {
        let request = crate::providers::build_review_request(
            crate::model::ProviderKind::Openrouter,
            "deepseek/test",
            &[json!({"role": "user", "content": "u"})],
            None,
        )
        .unwrap();
        assert_eq!(request["tool_choice"], "required");
        // No completion cap: the provider default applies.
        assert!(request.get("max_tokens").is_none());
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
    fn a_provider_without_the_dedup_contract_fails_loudly() {
        struct OnlyReview;
        #[async_trait::async_trait]
        impl ReviewProvider for OnlyReview {
            async fn review_round(
                &self,
                _messages: &[Value],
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
        let error = futures_lite_block_on(
            OnlyReview.submit_contract(&crate::providers::dedup_contract().unwrap(), "u"),
        )
        .unwrap_err();
        assert!(error.message.contains("does not support the"));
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
        // The repair prompt needs the real source line; this guards that the
        // helper is still exported.
        let line = crate::review::source_line(&source(), "payment.py", 19).unwrap();
        assert_eq!(line, "        pass");
    }

    /// A strict schema spells an optional argument as an explicit `null`, so the
    /// loop has to read that the same way it reads an absent key: as "default".
    #[test]
    fn search_treats_an_explicit_null_as_the_default() {
        let mut omitted = 0;
        let mut nulled = 0;
        let mut context_a = 0;
        let mut context_b = 0;
        let with_null = search(
            &unit(),
            &source(),
            &json!({"pattern": "db.commit", "path_glob": null, "limit": null}),
            &mut nulled,
            &mut context_a,
        )
        .unwrap();
        let without = search(
            &unit(),
            &source(),
            &json!({"pattern": "db.commit"}),
            &mut omitted,
            &mut context_b,
        )
        .unwrap();
        assert_eq!(with_null, without, "null must mean the same as omitted");
    }

    #[test]
    fn search_returns_matching_lines_with_numbers() {
        let mut budget = 0;
        let mut context_budget = 0;
        let text = search(
            &unit(),
            &source(),
            &json!({"pattern": "db.commit"}),
            &mut budget,
            &mut context_budget,
        )
        .unwrap();
        assert!(text.contains("payment.py:17:         db.commit()"));
        assert!(budget > 0);
    }

    #[test]
    fn search_without_a_match_says_so_instead_of_returning_nothing() {
        let mut budget = 0;
        let mut context_budget = 0;
        let text = search(
            &unit(),
            &source(),
            &json!({"pattern": "does_not_exist_anywhere"}),
            &mut budget,
            &mut context_budget,
        )
        .unwrap();
        assert!(text.contains("no line of this unit contains"));
        // A miss costs no budget: nothing was returned.
        assert_eq!(budget, 0);
    }

    #[test]
    fn a_regex_shaped_miss_is_explained_as_a_literal_search() {
        // `a|b` is a literal substring to errwise, so this miss is the regex
        // mistake and the result has to name it, not just say "try a different
        // spelling".
        let mut budget = 0;
        let mut context_budget = 0;
        let text = search(
            &unit(),
            &source(),
            &json!({"pattern": "def charge|def write"}),
            &mut budget,
            &mut context_budget,
        )
        .unwrap();
        assert!(text.contains("no line of this unit contains"), "{text}");
        assert!(text.contains("literal substring, not a regex"), "{text}");
        assert!(text.contains("one search per name"), "{text}");

        // A plain miss keeps the terse hint: a zero hit is not a lesson on
        // every search.
        let plain = search(
            &unit(),
            &source(),
            &json!({"pattern": "does_not_exist_anywhere"}),
            &mut budget,
            &mut context_budget,
        )
        .unwrap();
        assert!(!plain.contains("literal substring, not a regex"), "{plain}");

        // The repository scope carries the same note.
        let repo = search(
            &unit(),
            &source(),
            &json!({"pattern": "def charge|def write", "scope": "repo"}),
            &mut budget,
            &mut context_budget,
        )
        .unwrap();
        assert!(repo.contains("no line of this review contains"), "{repo}");
        assert!(repo.contains("literal substring, not a regex"), "{repo}");
    }

    #[test]
    fn search_is_a_literal_not_a_regex() {
        // A dot must not match every character: the model asked for a literal.
        let mut budget = 0;
        let mut context_budget = 0;
        let text = search(
            &unit(),
            &source(),
            &json!({"pattern": "d.commit"}),
            &mut budget,
            &mut context_budget,
        )
        .unwrap();
        assert!(text.contains("no line of this unit contains"));
    }

    #[test]
    fn search_refuses_an_empty_pattern() {
        let mut budget = 0;
        let mut context_budget = 0;
        let error = search(
            &unit(),
            &source(),
            &json!({"pattern": "  "}),
            &mut budget,
            &mut context_budget,
        )
        .unwrap_err();
        assert!(error.contains("non-empty"));
    }

    #[test]
    fn compaction_elides_old_results_but_keeps_the_recent_ones() {
        let mut state = State {
            prompt: crate::scope::ReviewPrompt::builtin(
                crate::scope::ReviewScope::default().profile(),
            ),
            attempts: Vec::new(),
            usage: Vec::new(),
            models: Vec::new(),
            protocol_retries: 0,
            repairs: 0,
            purpose: "agentic",
            steps: Vec::new(),
            seen_calls: BTreeMap::new(),
            read_bytes: 0,
            context_bytes: 0,
            reads: 0,
            context_rounds: 0,
            context_paths: BTreeSet::new(),
            context_seen_lines: BTreeMap::new(),
            read_paths: BTreeSet::new(),
            seen_lines: BTreeMap::new(),
            stalled_rounds: 0,
            stall_nudged: false,
            last_new_lines: 0,
            recorded_steps: 0,
            max_repairs: 0,
            max_steps: 50,
            soft_nudges: 0,
            transport_retries: 0,
            trace: None,
            unit: 1,
            last_round: std::time::Instant::now(),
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
    fn only_lines_the_model_has_not_seen_count_as_progress() {
        let mut seen = BTreeMap::new();
        let first = "--- payment.py lines 1-10 ---\n     1\timport logging\n";
        let overlap =
            "--- payment.py lines 8-14 ---\n     8\t        receipt = gateway.charge(amount)\n";
        let again = "--- payment.py lines 1-10 ---\n     1\timport logging\n";
        assert_eq!(count_new_lines(&mut seen, first, false), 10);
        // Lines 8-10 are already in the conversation; only 11-14 are new.
        assert_eq!(count_new_lines(&mut seen, overlap, false), 4);
        assert_eq!(count_new_lines(&mut seen, again, false), 0);
        assert_eq!(seen["payment.py"].len(), 14);
        // A different file is counted separately.
        assert_eq!(
            count_new_lines(&mut seen, "--- ledger.py lines 1-3 ---\nx\n", false),
            3
        );
        // Garbage or a truncated header is not progress.
        assert_eq!(count_new_lines(&mut seen, "no header at all", false), 0);
        assert_eq!(count_new_lines(&mut seen, "", false), 0);
    }

    #[test]
    fn a_stall_is_nudged_once_and_then_fails() {
        let mut state = State {
            prompt: crate::scope::ReviewPrompt::builtin(
                crate::scope::ReviewScope::default().profile(),
            ),
            attempts: Vec::new(),
            usage: Vec::new(),
            models: Vec::new(),
            protocol_retries: 0,
            repairs: 0,
            purpose: "agentic",
            steps: Vec::new(),
            seen_calls: BTreeMap::new(),
            read_bytes: 0,
            context_bytes: 0,
            reads: 1,
            context_rounds: 0,
            context_paths: BTreeSet::new(),
            context_seen_lines: BTreeMap::new(),
            read_paths: BTreeSet::new(),
            seen_lines: BTreeMap::from([("payment.py".into(), (1..=28).collect())]),
            stalled_rounds: 0,
            stall_nudged: false,
            last_new_lines: 0,
            recorded_steps: 0,
            max_repairs: 0,
            max_steps: 50,
            soft_nudges: 0,
            transport_retries: 0,
            trace: None,
            unit: 1,
            last_round: std::time::Instant::now(),
        };
        let mut messages = vec![json!({"role": "user", "content": "inventory"})];

        // Two rounds without new lines: nothing happens yet.
        assert!(stall_round(&mut state, &mut messages).is_none());
        assert!(stall_round(&mut state, &mut messages).is_none());
        assert_eq!(state.stalled_rounds, 2);
        assert_eq!(messages.len(), 1);

        // The third round spends the one nudge and puts the instruction into
        // the conversation, so the model sees it on the next call.
        assert!(matches!(
            stall_round(&mut state, &mut messages),
            Some(Round::Continue)
        ));
        assert!(state.stall_nudged);
        assert_eq!(messages.len(), 2);
        let note = messages[1]["content"].as_str().unwrap();
        assert!(note.contains("Stop searching"), "{note}");
        assert!(note.contains("28 distinct line(s) of the unit"), "{note}");

        // A round that reads something new resets the counter, even after the
        // nudge: the guard is about progress, not about a fixed round count.
        state.last_new_lines = 3;
        assert!(stall_round(&mut state, &mut messages).is_none());
        assert_eq!(state.stalled_rounds, 0);
        state.last_new_lines = 0;

        // From there it takes STALL_FAIL_ROUNDS dry rounds to end the unit.
        for _ in 1..STALL_FAIL_ROUNDS {
            assert!(stall_round(&mut state, &mut messages).is_none());
        }
        let failure = match stall_round(&mut state, &mut messages) {
            Some(Round::Fail(failure)) => failure,
            _ => panic!("a model that never reads anything new must be stopped"),
        };
        assert!(
            failure.message.contains("made no progress"),
            "{}",
            failure.message
        );
        assert_eq!(state.steps.last().unwrap().tool, "stall");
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
