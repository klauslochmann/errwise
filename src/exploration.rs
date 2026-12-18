//! The files the removed `errwise exploration` wrote.
//!
//! `errwise exploration` was deprecated in 0.9.1 and removed in 0.11.0: a review
//! without `--rules` writes the same material into `findings.json`. Older
//! `exploration.json` files are still curation material, so `curate` keeps
//! reading them; this module only describes their shape.

use serde::{Deserialize, Serialize};

use crate::usage::UsageTotals;

/// The `kind` an exploration artefact carries, and how curation tells one apart
/// from a findings file.
pub const KIND: &str = "errwise-exploration";

/// One `exploration.json`: what the runs saw, and how uncertain they were.
///
/// Deliberately absent from every observation below: `priority`, `blocking`,
/// `advisory`, a quorum flag — anything whose value could be read as "this
/// should stop a build". The agreement is recorded as `support`, which says how
/// many runs reported something without saying whether that is enough.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExplorationDocument {
    /// Always `errwise-exploration`. A `String` rather than a `&'static str`,
    /// because curation reads these files back and a borrowed literal cannot be
    /// deserialized.
    pub kind: String,
    pub schema_version: u32,
    pub started_at: String,
    pub finished_at: String,
    pub scope: String,
    pub prompt_id: String,
    pub prompt_sha256: String,
    pub model: String,
    pub mode: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<RepoRef>,
    pub runs: Vec<RunRef>,
    pub observations: Vec<Observation>,
    /// What the exploration's model calls consumed.
    #[serde(default)]
    pub usage_total: UsageTotals,
}

/// Which commit and tree the runs read, when the repository is a git work tree.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoRef {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tree: Option<String>,
}

/// One completed run, without its verdicts.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunRef {
    pub index: usize,
    pub status: String,
    pub duration_ms: u128,
    pub observations: usize,
}

/// One observation: what the model reported, and the labels curation reads.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Observation {
    pub id: String,
    pub fingerprint: String,
    pub reported: Reported,
    pub support: Support,
    /// The model's own classification, as today's submission still asks for it.
    ///
    /// It is not a rule id: the submission still uses the free `EH`/`RE`
    /// taxonomy, which was demonstrably unstable across runs. Recorded so
    /// curation can see what the model thought, not so that anything depends on
    /// it. It disappears when the submission shrinks to the rule id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_pattern: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refutation: Option<RefutationView>,
}

/// What the model reported: a location it can be held to, a quote that is
/// checked against the line, and prose nothing machine-reads.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Reported {
    pub path: String,
    pub line_start: usize,
    pub line_end: usize,
    pub quote: String,
    pub note: String,
}

/// How many runs reported this observation.
///
/// `seen` and `of` are the agreement record and are authoritative. `runs` names
/// the runs, derived by matching each run's own findings against this one; it is
/// empty when the dedup clustered findings of different shapes together and the
/// membership can no longer be read off. Nothing here says whether the count is
/// enough — that is a gate decision and does not belong in this artefact.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Support {
    pub runs: Vec<usize>,
    pub seen: usize,
    pub of: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RefutationView {
    pub attempted: bool,
    pub verdict: String,
    pub reason: String,
}
