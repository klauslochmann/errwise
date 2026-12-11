//! The model half of a curation: from material to proposed rules and questions.
//!
//! Material that fits one call is curated in one call, which rewrites the rule
//! set whole. Material that does not is curated in batches and merged (see
//! [`super::parallel`]), and an existing rule the merge does not name is kept.
//! Either way the call that writes the final rule set is the one that may ask
//! the user, and the one that is told what the user decided.

use std::path::PathBuf;

use anyhow::{Context, Result};
use serde_json::Value;

use super::parallel::{self, Plan};
use super::{Material, Submission, Unmentioned};
use crate::providers::ReviewProvider;
use crate::rules::RuleFile;

/// What one curation needs to call the model.
pub struct Request<'a> {
    pub existing: &'a RuleFile,
    pub plan: &'a Plan,
    pub sources: &'a [PathBuf],
    /// The model that writes the final rule set.
    pub provider: &'a dyn ReviewProvider,
    /// The model of the batch calls.
    pub map_provider: &'a dyn ReviewProvider,
    pub options: &'a parallel::Options,
    /// Told to the final call: about asking, and what the user decided.
    pub final_note: &'a str,
}

/// What the model proposed.
pub struct Proposal {
    pub submission: Submission,
    pub unmentioned: Unmentioned,
    pub usage: Vec<Value>,
    /// Set when the material was curated in batches.
    pub batched: Option<Batched>,
}

pub struct Batched {
    pub candidates: usize,
    pub cache_hits: usize,
}

pub async fn propose(request: Request<'_>) -> Result<Proposal> {
    if request.plan.batches.len() > 1 {
        let outcome = parallel::curate(
            request.existing,
            request.plan,
            request.map_provider,
            request.provider,
            request.options,
            request.final_note,
        )
        .await?;
        return Ok(Proposal {
            submission: outcome.submission,
            unmentioned: Unmentioned::Keep,
            usage: outcome.usage,
            batched: Some(Batched {
                candidates: outcome.candidates,
                cache_hits: outcome.cache_hits,
            }),
        });
    }

    // Everything fits one call: the whole rule set is rewritten at once.
    let material = Material {
        observations: request.plan.batches.first().cloned().unwrap_or_default(),
        omitted: request.plan.omitted,
    };
    let contract = crate::providers::curation_final_contract()?;
    let prompt = super::prompt_with(
        request.existing,
        &material,
        request.sources,
        request.final_note,
    )?;
    let (payload, usage) = crate::review::one_shot(
        request.provider,
        contract.system_prompt,
        &prompt,
        contract.tool_name,
        contract.description,
        contract.parameters,
        // One round, and one more for a refused submission.
        2,
    )
    .await?;
    let submission: Submission = serde_json::from_value(payload.clone()).with_context(|| {
        format!(
            "curation submission is not a rule set: {}",
            serde_json::to_string(&payload)
                .unwrap_or_default()
                .chars()
                .take(400)
                .collect::<String>()
        )
    })?;
    Ok(Proposal {
        submission,
        unmentioned: Unmentioned::Retire,
        usage,
        batched: None,
    })
}
