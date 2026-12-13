//! One review, run on Thegan's agent loop.
//!
//! Errwise used to carry this loop itself: a multi-turn conversation whose
//! tools were `read_file`, `list_files`, `search` and `submit_findings`, with a
//! round budget, a read budget, a stall detector and a repair path. Thegan has
//! that loop, so errwise keeps only what is its own — which tools the model may
//! call, the submission contract, and the validation that decides whether a
//! submission is accepted.
//!
//! The loop is Thegan's. The tools are Thegan's `read` and `grep`, both
//! read-only, plus errwise's `submit_findings`; every other tool in Thegan's
//! registry is switched off by the filter, `bash` included, so the model can
//! neither write nor run a command.
//!
//! What replaced what:
//!
//! - **The repair round is the tool result.** `submit_findings` validates the
//!   payload and returns the errors as its own result, so the model fixes them
//!   in the next turn of the same loop instead of a second conversation being
//!   opened for it. A submission that validates is accepted, and the model is
//!   told to stop.
//! - **The stall detector and the read budgets are gone**, deliberately.
//! - **The round budget is Thegan's `max_turns`.**
//!
//! The tools read the filesystem, not a revision. In CI the checkout is the
//! pull request's head, so the tree the model reads is the tree under review; a
//! local run reviews what is checked out.

use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use anyhow::Result;
use serde_json::{json, Value};

use thegan::agent::Agent;
use thegan::config::Config;
use thegan::tools::ToolRegistry;

use crate::providers::{tool_parameters_for, ReviewProvider};
use crate::scope::ReviewPrompt;
use crate::source::WorktreeSource;
use crate::validate::DiffScope;

use super::{
    validate_payload_for, AgenticStep, Inventory, ModelAttempt, ReviewFailure, ReviewSuccess,
};

/// The submission tool. The name is the contract the review prompt names, and
/// the loop ends when a call to it validates.
const TOOL_NAME: &str = "submit_findings";

/// How much of a tool result one trace line keeps.
const TRACE_RESULT_BYTES: usize = 2000;

/// The tools the review agent may call: Thegan's three read-only inspectors
/// (`read`, `grep` and `list`), and the submission. Everything else in Thegan's
/// registry — `bash`, `write`, `edit`, `web_*`, `spawn`, `memory` — is left out
/// by the filter.
const ALLOWED_TOOLS: &[&str] = &["read", "grep", "list", TOOL_NAME];

/// How many times a turn that ended without a submission is nudged before it is
/// reported as failed.
///
/// A model that stops after reading, without ever calling the submission tool,
/// is a protocol slip rather than a missing answer: the files it read are still
/// in its history, so a short nudge usually lands the submission. Three is the
/// point where the model has been given every chance and the failure is real.
const MAX_SUBMIT_NUDGES: usize = 3;

/// The message a nudged turn carries: the tool was never called.
fn nudge_prompt(tool_name: &str, require_inspection: bool) -> String {
    let mut text = format!(
        "You have not called {tool_name} yet, and this turn is not finished until you do. \
         Call it now with what you have found."
    );
    if require_inspection {
        text.push_str(
            " If you have not read the code yet, read the files you are judging first, then \
             call it.",
        );
    }
    text.push_str(
        " If you found nothing to report, call it with an empty result. Do not answer with \
         prose.",
    );
    text
}

/// Context budget for a review, in tokens. A review reads source files, which
/// are far larger than a chat message, so it runs with a wider window than the
/// chat default; the compaction trigger sits one reserve below it, leaving room
/// for the summary request itself. `THEGAN_CONTEXT_WINDOW` overrides it.
const REVIEW_CONTEXT_WINDOW: u64 = 250_000;

/// Tokens kept free below the window for the compaction summary request.
const REVIEW_CONTEXT_RESERVE: u64 = 16_384;

/// The submission tool a caller adds to the agent's registry.
///
/// `Ok` is the line the model is shown when the submission is accepted; `Err`
/// is the refusal, returned as the tool's own result so the model repairs it in
/// the next turn of the same loop.
pub(super) type Submit = Arc<dyn Fn(&Value) -> std::result::Result<String, String> + Send + Sync>;

/// A tool a caller adds beside the read-only inspectors and the submission.
///
/// Only the verification pass uses this: it hands the model a shell and a
/// file writer, both rooted in a scratch directory. Every other turn passes
/// none, so its registry stays read-only.
pub(super) struct ExtraTool {
    pub name: &'static str,
    pub spec: Value,
    pub handler: Arc<dyn Fn(&Value) -> String + Send + Sync>,
}

/// What one agent turn produced.
pub(super) struct Turn {
    /// The submission that validated. `None` means the model never landed one.
    pub accepted: Option<Value>,
    /// How many submissions were refused; more than zero means the run repaired.
    pub rejections: usize,
    /// The errors of the last refusal, for a failure report.
    pub last_errors: Vec<String>,
    /// The tool calls the model made, in order.
    pub steps: Vec<AgenticStep>,
    /// One entry per turn, in Thegan's shape.
    pub usage: Vec<Value>,
    /// The model the provider reported, when it reported one.
    pub models: Vec<String>,
    /// The loop's own error, when the turn failed.
    pub error: Option<String>,
    /// How many times the model was nudged to submit, when it ended its turn
    /// without calling the submission tool.
    pub nudges: usize,
}

/// One turn to run.
pub(super) struct TurnRequest<'a> {
    pub provider: &'a dyn ReviewProvider,
    pub system_prompt: &'a str,
    pub user_prompt: &'a str,
    /// The tree the read-only tools work on. `None` offers no inspection tool
    /// at all: a one-shot call — an adjudication, a curation — has nothing to
    /// look at, and the prompt carries everything it needs.
    pub root: Option<&'a Path>,
    /// The exact files the read-only tools may look at, relative to `root`. A
    /// non-empty list turns the run strict: a `read` of anything else is
    /// refused, `grep` searches only these files, and `list` shows only them.
    /// `None` (or an empty list) leaves the whole root reachable.
    pub files: Option<&'a [String]>,
    pub tool_name: &'static str,
    pub spec: Value,
    pub submit: Submit,
    pub max_steps: usize,
    /// Refuse a submission that arrives before anything was read. Meaningless
    /// without a root, and off there.
    pub require_inspection: bool,
    pub trace: Option<&'a Path>,
    /// Tools offered besides the inspectors and the submission. Empty for
    /// every read-only turn.
    pub extra_tools: Vec<ExtraTool>,
}

/// Run one agent turn: Thegan's loop, Thegan's read-only `read`, `grep` and
/// `list` when a root is given, and one submission tool the caller owns. A
/// `files` list confines those three to exactly the named files.
///
/// Everything else in Thegan's registry is switched off by the filter, `bash`
/// included, so the model can neither write nor run a command. The submission
/// is validated by `submit`, on the tool thread; what it refuses comes back to
/// the model as the tool's result.
#[allow(clippy::too_many_arguments)]
pub(super) async fn run_turn(request: TurnRequest<'_>) -> std::result::Result<Turn, String> {
    let TurnRequest {
        provider,
        system_prompt,
        user_prompt,
        root,
        files,
        tool_name,
        spec,
        submit,
        max_steps,
        require_inspection,
        trace,
        extra_tools,
    } = request;

    let Some(thegan_provider) = provider.thegan_provider() else {
        return Err(format!(
            "provider {} cannot run the agent loop: it has no transport to hand over",
            provider.name()
        ));
    };

    let accepted = Arc::new(Mutex::new(None::<Value>));
    let rejections = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let last_errors = Arc::new(Mutex::new(Vec::<String>::new()));
    let inspected = Arc::new(AtomicBool::new(false));
    let steps: Mutex<Vec<AgenticStep>> = Mutex::new(Vec::new());
    // What each tool answered, in call order. A trace that records the calls but
    // not the answers cannot say what the model was shown.
    let results: Mutex<Vec<String>> = Mutex::new(Vec::new());
    // Set when the submission was accepted. The turn ends on the next round:
    // once the answer is in, another round can only repeat it, and a model that
    // keeps calling the tool would otherwise spend the whole round budget
    // re-submitting what was already recorded.
    let done = Arc::new(AtomicBool::new(false));
    let cancel = Arc::new(AtomicBool::new(false));

    let handler_accepted = accepted.clone();
    let handler_done = done.clone();
    let handler_cancel = cancel.clone();
    let handler_inspected = inspected.clone();
    let handler_rejections = rejections.clone();
    let handler_errors = last_errors.clone();
    // With a root the model gets Thegan's read-only registry: `read`, `grep`
    // and `list`, all confined to that root — an absolute path, a `..` climb or
    // a symlink that leaves it is refused — and, when a file list is given, to
    // exactly those files. Without a root there is nothing to inspect, so the
    // model is offered the submission tool and nothing else.
    let registry = match root {
        Some(root) => ToolRegistry::read_only(root.to_path_buf()),
        None => ToolRegistry::new(std::env::temp_dir()),
    };
    // A file list narrows the read-only tools to exactly those files. An empty
    // list is no list: it would leave nothing to read.
    let registry = match files {
        Some(files) if !files.is_empty() => registry.with_files(files.iter()),
        _ => registry,
    };
    let mut allowed: Vec<String> = match root {
        Some(_) => ALLOWED_TOOLS
            .iter()
            .filter(|name| **name != TOOL_NAME)
            .map(|name| (*name).to_string())
            .chain(std::iter::once(tool_name.to_string()))
            .collect(),
        None => vec![tool_name.to_string()],
    };
    let mut registry = registry;
    for tool in extra_tools {
        allowed.push(tool.name.to_string());
        let handler = tool.handler;
        registry = registry.with_tool(tool.name, tool.spec, move |args: &Value| handler(args));
    }
    let registry = registry
        .with_tool(tool_name, spec, move |args: &Value| {
            if require_inspection && !handler_inspected.load(std::sync::atomic::Ordering::Relaxed) {
                let message = format!(
                    "rejected: nothing has been read yet. Read the code you are judging with \
                     `read` or `grep`, then call {tool_name} again."
                );
                // A refusal like any other: counted, and the reason kept, so a
                // run that ends here says the model was refused, not that it
                // never called the tool.
                handler_rejections.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                *handler_errors.lock().unwrap_or_else(|e| e.into_inner()) = vec![message.clone()];
                return message;
            }
            match submit(args) {
                Ok(message) => {
                    *handler_accepted.lock().unwrap_or_else(|e| e.into_inner()) =
                        Some(args.clone());
                    handler_done.store(true, std::sync::atomic::Ordering::Relaxed);
                    handler_cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                    message
                }
                Err(message) => {
                    handler_rejections.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    *handler_errors.lock().unwrap_or_else(|e| e.into_inner()) =
                        vec![message.clone()];
                    message
                }
            }
        })
        .with_filter(allowed, Vec::new());

    // A review reads whole files, so give it a context budget sized for that
    // workload instead of the small chat default: at 100k the run compacted
    // three times and re-read the same files after each checkpoint.
    let window = std::env::var("THEGAN_CONTEXT_WINDOW")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|&value| value > 0)
        .unwrap_or(REVIEW_CONTEXT_WINDOW);
    let cfg = Config {
        system_prompt: system_prompt.to_string(),
        max_turns: max_steps.max(1) as u32,
        context_window: Some(window),
        compact_threshold: window.saturating_sub(REVIEW_CONTEXT_RESERVE).max(1),
        ..Config::default()
    };
    let mut agent = Agent::with_provider(cfg, registry, thegan_provider, system_prompt.to_string());
    let inspected_by_tool = inspected.clone();
    // The tool names of the current batch, in call order. Thegan reports each
    // call (`on_tool`) before it runs the batch and each result (`on_result`)
    // afterwards, in the same order; the gate opens only on a `read` or `grep`
    // whose result is not an error, so a read of a missing file is no reading.
    let pending_tools: Arc<std::sync::Mutex<std::collections::VecDeque<String>>> =
        Arc::new(std::sync::Mutex::new(std::collections::VecDeque::new()));
    // A turn the model ends without submitting is nudged, up to
    // [`MAX_SUBMIT_NUDGES`] times. The files it read are still in its history,
    // so a short "you have not called the tool yet" usually lands the
    // submission. A hard failure is not nudged: another turn cannot fix a
    // transport error, and nudging past an exhausted round budget would make
    // the budget meaningless.
    let mut nudges = 0usize;
    let error = loop {
        let message = if nudges == 0 {
            user_prompt.to_string()
        } else {
            nudge_prompt(tool_name, require_inspection)
        };
        let error = agent
            .run_turn_stream_observed(
                thegan::agent::Message::user(&message),
                |_| {},
                |label| {
                    let mut steps = steps.lock().unwrap_or_else(|e| e.into_inner());
                    let step = steps.len() + 1;
                    let (tool, arguments) = label.split_once(' ').unwrap_or((label, ""));
                    pending_tools
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .push_back(tool.to_string());
                    steps.push(AgenticStep {
                        step,
                        tool: tool.to_string(),
                        arguments: json!({ "label": arguments }),
                        result: String::new(),
                        model: None,
                        metadata: None,
                        rejected: None,
                        context: false,
                    });
                },
                |result| {
                    let tool = pending_tools
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .pop_front();
                    // Thegan's tools report a failure as text starting with
                    // `error:`; anything else is what the tool read.
                    if matches!(tool.as_deref(), Some("read" | "grep"))
                        && !result.trim_start().starts_with("error:")
                    {
                        inspected_by_tool.store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                    let mut results = results.lock().unwrap_or_else(|e| e.into_inner());
                    results.push(result.to_string());
                },
                &cancel,
            )
            .await
            .err();
        // A turn that ended because the submission was accepted did not fail;
        // the loop's "stopped" message would be the wrong thing to report.
        if done.load(std::sync::atomic::Ordering::Relaxed) {
            break None;
        }
        if error.is_some() {
            break error;
        }
        if nudges >= MAX_SUBMIT_NUDGES {
            break None;
        }
        nudges += 1;
        eprintln!(
            "errwise: the model stopped without calling {tool_name}; nudging it \
             ({nudges}/{MAX_SUBMIT_NUDGES})"
        );
    };

    let stats = agent.last_stats().cloned();
    let usage = stats
        .as_ref()
        .map(|stats| {
            let mut usage = json!({
                "prompt_tokens": stats.prompt_tokens,
                "completion_tokens": stats.completion_tokens,
                "total_tokens": stats.total_tokens,
                "calls": stats.calls,
            });
            // Only when the provider named a price: an unpriced turn must not
            // be reported as a free one.
            if stats.cost_known {
                usage["cost"] = json!(stats.cost);
            }
            // Only when the provider reported them: a model that does not
            // report reasoning must not read as one that did not reason.
            if stats.reasoning_known {
                usage["reasoning_tokens"] = json!(stats.reasoning_tokens);
            }
            usage
        })
        .into_iter()
        .collect::<Vec<Value>>();
    let models = stats
        .as_ref()
        .map(|stats| vec![stats.model.clone()])
        .filter(|models| !models[0].is_empty())
        .unwrap_or_default();
    let mut steps = std::mem::take(&mut *steps.lock().unwrap_or_else(|e| e.into_inner()));
    let results = std::mem::take(&mut *results.lock().unwrap_or_else(|e| e.into_inner()));
    for (step, result) in steps.iter_mut().zip(results) {
        // Capped: a trace is for diagnosis, not a copy of the transcript.
        let mut text = result;
        if text.len() > TRACE_RESULT_BYTES {
            let mut cut = TRACE_RESULT_BYTES;
            while !text.is_char_boundary(cut) {
                cut -= 1;
            }
            text.truncate(cut);
            text.push('…');
        }
        step.result = text;
    }
    if let Some(path) = trace {
        if let Err(error) = write_trace(path, &steps) {
            eprintln!(
                "errwise: warning: cannot write {}: {error:#}",
                path.display()
            );
        }
    }

    let accepted = accepted.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let rejection_count = rejections.load(std::sync::atomic::Ordering::Relaxed);
    let last_errors = last_errors
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    drop(agent);
    Ok(Turn {
        accepted,
        rejections: rejection_count,
        last_errors,
        steps,
        usage,
        models,
        error,
        nudges,
    })
}

/// One review, one turn, on Thegan's loop.
#[allow(clippy::too_many_arguments)]
pub(super) async fn submit_inventory(
    provider: &dyn ReviewProvider,
    inventory: &Inventory,
    repo_root: &Path,
    diff_scope: Option<&DiffScope>,
    files: Option<&[String]>,
    max_steps: usize,
    trace: Option<&Path>,
    prompt: &ReviewPrompt,
) -> std::result::Result<ReviewSuccess, Box<ReviewFailure>> {
    let source = WorktreeSource::new(repo_root.to_path_buf());
    let schema = prompt.profile.schema;
    let scope = diff_scope.cloned();
    let parameters = match tool_parameters_for(schema) {
        Ok(parameters) => parameters,
        Err(error) => {
            return Err(Box::new(ReviewFailure {
                message: format!("submission schema is unusable: {error:#}"),
                attempts: Vec::new(),
                usage: Vec::new(),
                models: Vec::new(),
                provider_error: None,
                validation_errors: Vec::new(),
            }))
        }
    };
    let spec = json!({
        "type": "function",
        "function": {
            "name": TOOL_NAME,
            // The submission schema is strict-friendly (`additionalProperties:
            // false` everywhere), so a provider that enforces schemas is asked
            // to: a malformed submission should be refused by the provider
            // rather than discovered after it was paid for.
            "strict": true,
            "description": "Submit evidence-backed findings for the review. Never assign \
                            severity. A submission that cites a line the source does not have, \
                            or that breaks the schema, is refused with the reason.",
            "parameters": parameters,
        }
    });

    let submit: Submit = {
        let source = source.clone();
        Arc::new(move |args: &Value| {
            let errors = validate_payload_for(args, &source, scope.as_ref(), schema);
            if errors.is_empty() {
                return Ok(format!(
                    "accepted: {TOOL_NAME} is recorded. Do not call it again — reply with one \
                     short line and stop."
                ));
            }
            // The real source lines, not just the model's own quote: a repair
            // prompt that repeats the rejected evidence gives the model nothing
            // to compare against.
            let hints = super::evidence_hints(args, &source);
            Err(format!(
                "rejected. Fix exactly these problems and call {TOOL_NAME} again:\n{}\n\n\
                 Real source lines for the rejected evidence:\n{hints}",
                errors.join("\n")
            ))
        })
    };

    let turn = match run_turn(TurnRequest {
        provider,
        system_prompt: &prompt.text,
        user_prompt: &inventory.inventory,
        root: Some(repo_root),
        files,
        tool_name: TOOL_NAME,
        spec,
        submit,
        max_steps,
        require_inspection: true,
        trace,
        extra_tools: Vec::new(),
    })
    .await
    {
        Ok(turn) => turn,
        Err(error) => {
            return Err(Box::new(ReviewFailure {
                message: error,
                attempts: Vec::new(),
                usage: Vec::new(),
                models: Vec::new(),
                provider_error: None,
                validation_errors: Vec::new(),
            }))
        }
    };

    let model = turn.models.first().cloned().unwrap_or_default();
    let attempt = ModelAttempt {
        attempt: 1,
        purpose: "review".into(),
        outcome: if turn.accepted.is_some() {
            "ok"
        } else {
            "failed"
        }
        .into(),
        model: (!model.is_empty()).then(|| model.clone()),
        usage: turn.usage.first().cloned(),
        metadata: None,
        response_file: None,
        payload_file: None,
        provider_error: None,
        validation_errors: turn.last_errors.clone(),
        raw_response: None,
        payload: turn.accepted.clone(),
        agentic_steps: turn.steps,
    };

    match turn.accepted {
        Some(payload) => Ok(ReviewSuccess {
            payload,
            // A refusal that was later fixed is a repair, and the run record
            // says how many reviews needed one.
            repaired: turn.rejections > 0,
            // Thegan retries the transport itself, so there is no separate
            // protocol-retry count to report.
            protocol_retries: 0,
            nudges: turn.nudges,
            attempts: vec![attempt],
            usage: turn.usage,
            models: turn.models,
            // Reading is Thegan's now, and it does not charge it separately.
            context_rounds: 0,
            context_bytes: 0,
        }),
        None => {
            // A loop error is what ended the turn, so it leads; an earlier
            // refusal is context, not the cause.
            let message = match (&turn.error, turn.last_errors.first()) {
                (Some(error), Some(refusal)) => format!(
                    "the agent loop failed: {error} (after a refused submission: {refusal})"
                ),
                (Some(error), None) => format!("the agent loop failed: {error}"),
                (None, Some(refusal)) => format!(
                    "the model never submitted findings that validate; last refusal: {refusal}"
                ),
                (None, None) => match turn.nudges {
                    0 => "the model never called submit_findings".to_string(),
                    nudges => format!(
                        "the model never called submit_findings, even after {nudges} nudge(s)"
                    ),
                },
            };
            Err(Box::new(ReviewFailure {
                message,
                attempts: vec![attempt],
                usage: turn.usage,
                models: turn.models,
                // Thegan reports an HTTP failure as text; the status and body
                // are recovered from it, so `error.json` can name them.
                provider_error: turn
                    .error
                    .as_deref()
                    .and_then(crate::providers::ProviderError::from_thegan_error),
                validation_errors: turn.last_errors,
            }))
        }
    }
}

/// One JSON line per tool call, so the review's artifacts still show what the model
/// looked at. The loop's own transcript lives in Thegan; this is the part a
/// reader of the run needs.
fn write_trace(path: &Path, steps: &[AgenticStep]) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut out = String::new();
    for step in steps {
        out.push_str(&serde_json::to_string(step)?);
        out.push('\n');
    }
    std::fs::write(path, out)?;
    Ok(())
}
