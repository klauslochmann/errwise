//! One review unit, run on Thegan's agent loop.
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

use super::{validate_payload_for, AgenticStep, Unit, UnitAttempt, UnitFailure, UnitSuccess};

/// The submission tool. The name is the contract the review prompt names, and
/// the loop ends when a call to it validates.
const TOOL_NAME: &str = "submit_findings";

/// The tools the review agent may call: Thegan's two read-only inspectors, and
/// the submission. Everything else in Thegan's registry — `bash`, `write`,
/// `edit`, `web_*`, `spawn`, `memory` — is left out by the filter.
const ALLOWED_TOOLS: &[&str] = &["read", "grep", TOOL_NAME];

/// What the handler collected while the turn ran.
#[derive(Default)]
struct Capture {
    /// The last submission that validated. `None` means the model never landed
    /// one, which is a failed unit.
    accepted: Option<Value>,
    /// How many submissions were refused. More than zero means the run
    /// repaired, which the run record reports.
    rejections: usize,
    /// The errors of the last refusal, for the failure report.
    last_errors: Vec<String>,
}

/// One unit, one turn, on Thegan's loop.
pub(super) async fn submit_unit(
    provider: &dyn ReviewProvider,
    unit: &Unit,
    repo_root: &Path,
    diff_scope: Option<&DiffScope>,
    max_steps: usize,
    trace: Option<&Path>,
    prompt: &ReviewPrompt,
) -> std::result::Result<UnitSuccess, Box<UnitFailure>> {
    let Some(thegan_provider) = provider.thegan_provider() else {
        // A test double has no transport. Saying so is better than a run that
        // silently produces nothing.
        return Err(Box::new(UnitFailure {
            message: format!(
                "provider {} cannot run the agent loop: it has no transport to hand over",
                provider.name()
            ),
            attempts: Vec::new(),
            usage: Vec::new(),
            models: Vec::new(),
            provider_error: None,
            validation_errors: Vec::new(),
        }));
    };

    let capture = Arc::new(Mutex::new(Capture::default()));
    let steps: Mutex<Vec<AgenticStep>> = Mutex::new(Vec::new());

    // The submission is validated against the tree the tools read, so what the
    // model cites and what the validator sees cannot disagree.
    let source = WorktreeSource::new(repo_root.to_path_buf());
    let schema = prompt.profile.schema;
    let scope = diff_scope.cloned();
    let parameters = match tool_parameters_for(schema) {
        Ok(parameters) => parameters,
        Err(error) => {
            return Err(Box::new(UnitFailure {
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
            "description": "Submit evidence-backed findings for the review unit. Never assign \
                            severity. A submission that cites a line the source does not have, \
                            or that breaks the schema, is refused with the reason.",
            "parameters": parameters,
        }
    });

    let handler_capture = capture.clone();
    let handler_source = source.clone();
    let registry = ToolRegistry::new(std::env::temp_dir())
        .with_tool(TOOL_NAME, spec, move |args: &Value| {
            let errors = validate_payload_for(args, &handler_source, scope.as_ref(), schema);
            let mut capture = handler_capture.lock().unwrap_or_else(|e| e.into_inner());
            if errors.is_empty() {
                capture.accepted = Some(args.clone());
                format!(
                    "accepted: {TOOL_NAME} is recorded. Do not call it again — reply with one \
                     short line and stop."
                )
            } else {
                capture.rejections += 1;
                capture.last_errors = errors.clone();
                // The real source lines, not just the model's own quote: a
                // repair prompt that repeats the rejected evidence gives the
                // model nothing to compare against.
                let hints = super::evidence_hints(args, &handler_source);
                format!(
                    "rejected. Fix exactly these problems and call {TOOL_NAME} again:\n{}\n\n\
                     Real source lines for the rejected evidence:\n{hints}",
                    errors.join("\n")
                )
            }
        })
        .with_filter(
            ALLOWED_TOOLS.iter().map(|s| s.to_string()).collect(),
            Vec::new(),
        );

    let cfg = Config {
        system_prompt: prompt.text.clone(),
        max_turns: max_steps.max(1) as u32,
        ..Config::default()
    };
    let mut agent = Agent::with_provider(cfg, registry, thegan_provider, prompt.text.clone());
    let cancel = AtomicBool::new(false);
    let answer = agent
        .run_turn_stream(
            &unit.inventory,
            |_| {},
            |label| {
                let mut steps = steps.lock().unwrap_or_else(|e| e.into_inner());
                let step = steps.len() + 1;
                let (tool, arguments) = label.split_once(' ').unwrap_or((label, ""));
                steps.push(AgenticStep {
                    step,
                    tool: tool.to_string(),
                    arguments: json!({ "label": arguments }),
                    result: String::new(),
                    model: None,
                    usage: None,
                    metadata: None,
                    rejected: None,
                    context: false,
                });
            },
            &cancel,
        )
        .await;

    let stats = agent.last_stats().cloned();
    let usage = stats
        .as_ref()
        .map(|stats| {
            json!({
                "prompt_tokens": stats.prompt_tokens,
                "completion_tokens": stats.completion_tokens,
                "total_tokens": stats.total_tokens,
                "calls": stats.calls,
            })
        })
        .into_iter()
        .collect::<Vec<Value>>();
    let model = stats
        .as_ref()
        .map(|stats| stats.model.clone())
        .unwrap_or_default();
    let models = if model.is_empty() {
        Vec::new()
    } else {
        vec![model.clone()]
    };

    let capture = capture.lock().unwrap_or_else(|e| e.into_inner());
    let steps = std::mem::take(&mut *steps.lock().unwrap_or_else(|e| e.into_inner()));
    if let Some(path) = trace {
        if let Err(error) = write_trace(path, &steps) {
            eprintln!(
                "errwise: warning: cannot write {}: {error:#}",
                path.display()
            );
        }
    }

    let accepted = capture.accepted.clone();
    let attempt = UnitAttempt {
        attempt: 1,
        purpose: "review".into(),
        outcome: if accepted.is_some() { "ok" } else { "failed" }.into(),
        model: (!model.is_empty()).then(|| model.clone()),
        usage: usage.first().cloned(),
        metadata: None,
        response_file: None,
        payload_file: None,
        provider_error: None,
        validation_errors: capture.last_errors.clone(),
        raw_response: None,
        payload: accepted.clone(),
        agentic_steps: steps,
    };

    match accepted {
        Some(payload) => Ok(UnitSuccess {
            payload,
            // A refusal that was later fixed is a repair, and the run record
            // says how many units needed one.
            repaired: capture.rejections > 0,
            // Thegan retries the transport itself, so there is no separate
            // protocol-retry count to report.
            protocol_retries: 0,
            attempts: vec![attempt],
            usage,
            models,
            // Reading is Thegan's now, and it does not charge it separately.
            context_rounds: 0,
            context_bytes: 0,
        }),
        None => {
            let message = match (&answer, capture.last_errors.first()) {
                (_, Some(error)) => format!(
                    "the model never submitted findings that validate; last refusal: {error}"
                ),
                (Err(error), None) => format!("the agent loop failed: {error}"),
                (Ok(_), None) => "the model never called submit_findings".to_string(),
            };
            Err(Box::new(UnitFailure {
                message,
                attempts: vec![attempt],
                usage,
                models,
                provider_error: None,
                validation_errors: capture.last_errors.clone(),
            }))
        }
    }
}

/// One JSON line per tool call, so a unit's artifacts still show what the model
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
