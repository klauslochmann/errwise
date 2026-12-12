//! The unit planner: a model groups files, the packer packs them.
//!
//! The coherence question — which files belong together, which are generated or
//! vendored and can be dropped — is the one part of chunking that heuristics are
//! bad at and a model is good at. So a model is asked that question and only
//! that question. The packing is not its job: [`crate::units`] turns the groups
//! into budget-sized units, so the partition, the ceiling and the oversized flag
//! stay in deterministic code.
//!
//! This module renders the model's input (a tree of paths with a size per file),
//! checks the model's submit, and turns a checked submit into units.
//! [`plan_with_model`] ties these to the model call; a review run uses it and
//! falls back to the packer alone when it fails.
//!
//! The state is not kept: a plan is not written to an artefact another run reads
//! back. Two runs of the same commit may group differently, which makes them
//! independent samples — and is why a repo-wide *review*, as opposed to an
//! exploration, would have to revisit this.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::imports::{Hubs, ImportGraph};
use crate::units::{plan as pack_files, FileEntry, Unit, UnitOptions};

/// The system prompt of a planning call.
pub const SYSTEM_PROMPT: &str = include_str!("../prompts/units.md");

/// The tool the planning model submits through.
pub const TOOL_NAME: &str = "plan_units";

/// A file the model wants left out, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DropEntry {
    pub path: String,
    pub reason: String,
}

/// What the planning model submits: groups of paths, and paths to drop.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Submission {
    /// Files that belong together, one array of paths per unit.
    pub groups: Vec<Vec<String>>,
    /// Files to leave out of the review.
    pub drop: Vec<DropEntry>,
}

/// A checked plan: the units to run, and what was dropped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Planned {
    /// The units, already packed to the budget.
    pub units: Vec<Unit>,
    /// The files the model dropped, carried through for the run's record.
    pub dropped: Vec<DropEntry>,
    /// How many groups the model proposed, before packing.
    pub groups: usize,
}

/// Most imports listed after one file; the rest is counted.
const MAX_SHOWN_IMPORTS: usize = 10;

/// The user message: the repository as a tree with a size per file, and after
/// each file the files it imports.
///
/// Deterministic and small — paths, sizes and import edges, never contents —
/// and sorted by name at every level, so the same input always renders the
/// same text. Edges to and from hubs are left out of the lines and named once
/// at the top: a file everything imports says nothing about what belongs
/// together.
pub fn input(files: &[FileEntry], imports: &ImportGraph) -> String {
    let root = build_tree(files);
    let (count, bytes) = totals(&root);
    let mut text = format!("Repository: {count} file(s), {bytes} bytes in total.\n");
    let hubs = imports.hubs();
    if !imports.is_empty() {
        text.push_str(
            "`→` lists the files a file imports, found by a heuristic: a hint, not a complete graph.\n",
        );
        if !hubs.imported_by_many.is_empty() {
            text.push_str(&format!(
                "Imported by many files, so not listed after them: {}\n",
                hubs.imported_by_many
                    .iter()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if !hubs.importing_many.is_empty() {
            text.push_str(&format!(
                "Importing many files, so their imports are not listed: {}\n",
                hubs.importing_many
                    .iter()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    }
    text.push('\n');
    render_into(&root, 0, "", imports, &hubs, &mut text);
    text.trim_end().to_string()
}

/// Why the submit is unusable, or an empty vector when it is usable.
///
/// The checks are the part that does not depend on the model being careful:
/// every path of the review must be grouped or dropped exactly once, no path may
/// be invented, a group may not be empty, and a drop must carry a reason.
pub fn check(files: &[FileEntry], value: &Value) -> Vec<String> {
    let submission: Submission = match serde_json::from_value(value.clone()) {
        Ok(submission) => submission,
        Err(error) => {
            return vec![format!("the plan does not match the schema: {error}")];
        }
    };

    let known: BTreeSet<&str> = files.iter().map(|file| file.path.as_str()).collect();
    let mut errors = Vec::new();
    let mut planned: BTreeMap<&str, &'static str> = BTreeMap::new();

    for (index, group) in submission.groups.iter().enumerate() {
        if group.is_empty() {
            errors.push(format!("group {} is empty", index + 1));
        }
        for path in group {
            if !known.contains(path.as_str()) {
                errors.push(format!(
                    "group {} names a path that is not in the review: {path}",
                    index + 1
                ));
                continue;
            }
            match planned.entry(path.as_str()) {
                Entry::Vacant(slot) => {
                    slot.insert("grouped");
                }
                Entry::Occupied(_) => errors.push(format!("{path} appears twice")),
            }
        }
    }

    for entry in &submission.drop {
        if !known.contains(entry.path.as_str()) {
            errors.push(format!(
                "drop names a path that is not in the review: {}",
                entry.path
            ));
            continue;
        }
        if entry.reason.trim().is_empty() {
            errors.push(format!("the drop of {} carries no reason", entry.path));
        }
        match planned.entry(entry.path.as_str()) {
            Entry::Vacant(slot) => {
                slot.insert("dropped");
            }
            Entry::Occupied(_) => errors.push(format!(
                "{} is both grouped and dropped, or dropped twice",
                entry.path
            )),
        }
    }

    let missing: Vec<&str> = known
        .iter()
        .copied()
        .filter(|path| !planned.contains_key(path))
        .collect();
    if !missing.is_empty() {
        let example = missing
            .iter()
            .take(5)
            .copied()
            .collect::<Vec<_>>()
            .join(", ");
        errors.push(format!(
            "{} file(s) are neither grouped nor dropped, for example: {example}",
            missing.len()
        ));
    }

    errors
}

/// Ask a model to group the files, then pack the groups.
///
/// The call is small — a tree of paths and sizes, never contents — and the
/// check is wired as the tool's refusals, so an unusable grouping comes back to
/// the model and it repairs in the same call. The caller decides what to do when
/// this fails: the packer alone is always available as the floor.
pub async fn plan_with_model(
    provider: &dyn crate::providers::ReviewProvider,
    files: &[FileEntry],
    imports: &ImportGraph,
    options: &UnitOptions,
    usage: &mut Vec<Value>,
) -> Result<Planned> {
    let contract = crate::providers::units_contract()?;
    let input = input(files, imports);
    // The check outlives this frame, so it owns the file list.
    let known = files.to_vec();
    let payload = crate::review::one_shot_billed(
        provider,
        contract.system_prompt,
        &input,
        contract.tool_name,
        contract.description,
        contract.parameters,
        move |value| check(&known, value),
        // One call, plus room to repair a refused grouping.
        4,
        usage,
    )
    .await?;
    plan(files, &payload, options)
}

/// Turn a checked submit into units.
///
/// Each group is packed to the budget independently, so units never span two
/// groups: the model's grouping is the coherence boundary, the packer only
/// enforces the size. A submit that fails [`check`] is refused here rather than
/// half-applied.
pub fn plan(files: &[FileEntry], value: &Value, options: &UnitOptions) -> Result<Planned> {
    let errors = check(files, value);
    if !errors.is_empty() {
        bail!("the unit plan is not usable:\n{}", errors.join("\n"));
    }
    let submission: Submission = serde_json::from_value(value.clone())?;

    let index: BTreeMap<&str, &FileEntry> = files
        .iter()
        .map(|file| (file.path.as_str(), file))
        .collect();

    let mut units = Vec::new();
    for group in &submission.groups {
        let entries: Vec<FileEntry> = group
            .iter()
            .map(|path| index[path.as_str()].clone())
            .collect();
        units.extend(pack_files(&entries, options));
    }

    Ok(Planned {
        units,
        dropped: submission.drop,
        groups: submission.groups.len(),
    })
}

/// A directory or a file in the tree the planner is shown.
#[derive(Default)]
struct Node {
    /// Set on a file; `None` on a directory.
    size: Option<usize>,
    children: BTreeMap<String, Node>,
}

fn build_tree(files: &[FileEntry]) -> Node {
    let mut root = Node::default();
    for file in files {
        let parts: Vec<&str> = file.path.split('/').collect();
        let mut node = &mut root;
        for (index, part) in parts.iter().enumerate() {
            node = node.children.entry((*part).to_string()).or_default();
            if index + 1 == parts.len() {
                node.size = Some(file.bytes);
            }
        }
    }
    root
}

/// File count and byte total below a node.
fn totals(node: &Node) -> (usize, usize) {
    match node.size {
        Some(bytes) => (1, bytes),
        None => node
            .children
            .values()
            .map(totals)
            .fold((0, 0), |(files, bytes), (f, b)| (files + f, bytes + b)),
    }
}

fn render_into(
    node: &Node,
    depth: usize,
    prefix: &str,
    imports: &ImportGraph,
    hubs: &Hubs,
    out: &mut String,
) {
    for (name, child) in &node.children {
        let indent = "  ".repeat(depth);
        let path = if prefix.is_empty() {
            name.clone()
        } else {
            format!("{prefix}/{name}")
        };
        match child.size {
            Some(bytes) => {
                out.push_str(&format!("{indent}{name}  {bytes}"));
                let shown: Vec<&String> = match imports.imports(&path) {
                    Some(targets) if !hubs.importing_many.contains(&path) => targets
                        .iter()
                        .filter(|target| !hubs.imported_by_many.contains(*target))
                        .collect(),
                    _ => Vec::new(),
                };
                if !shown.is_empty() {
                    let listed: Vec<&str> = shown
                        .iter()
                        .take(MAX_SHOWN_IMPORTS)
                        .map(|target| target.as_str())
                        .collect();
                    out.push_str(&format!("  → {}", listed.join(", ")));
                    if shown.len() > MAX_SHOWN_IMPORTS {
                        out.push_str(&format!(" (+{} more)", shown.len() - MAX_SHOWN_IMPORTS));
                    }
                }
                out.push('\n');
            }
            None => {
                let (files, bytes) = totals(child);
                out.push_str(&format!(
                    "{indent}{name}/  ({files} file(s), {bytes} bytes)\n"
                ));
                render_into(child, depth + 1, &path, imports, hubs, out);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn file(path: &str, bytes: usize) -> FileEntry {
        FileEntry {
            path: path.to_string(),
            bytes,
        }
    }

    fn files() -> Vec<FileEntry> {
        vec![
            file("src/main.rs", 100),
            file("src/agent/mod.rs", 200),
            file("src/agent/loop.rs", 300),
            file("Cargo.lock", 9000),
        ]
    }

    fn options() -> UnitOptions {
        UnitOptions {
            max_unit_bytes: 1000,
            max_files_per_unit: 0,
        }
    }

    #[test]
    fn the_input_is_a_tree_with_a_size_per_file() {
        let text = input(&files(), &ImportGraph::default());
        assert!(text.starts_with("Repository: 4 file(s), 9600 bytes in total."));
        assert!(text.contains("src/  (3 file(s), 600 bytes)"));
        assert!(text.contains("  agent/  (2 file(s), 500 bytes)"));
        assert!(text.contains("    mod.rs  200"));
        assert!(text.contains("Cargo.lock  9000"));
    }

    #[test]
    fn the_input_lists_imports_and_names_hubs_once() {
        let mut sources: Vec<(String, String)> = vec![
            (
                "pino.js".into(),
                (0..5).map(|i| format!("require('./lib/f{i}')\n")).collect(),
            ),
            ("lib/symbols.js".into(), String::new()),
            (
                "lib/proto.js".into(),
                "require('./f0')\nrequire('./symbols')".into(),
            ),
        ];
        for i in 0..5 {
            sources.push((format!("lib/f{i}.js"), "require('./symbols')".into()));
        }
        let graph = ImportGraph::build(sources.iter().map(|(p, t)| (p.as_str(), t.as_bytes())));
        let entries: Vec<FileEntry> = sources
            .iter()
            .map(|(path, text)| file(path, text.len()))
            .collect();
        let text = input(&entries, &graph);
        assert!(
            text.contains("Imported by many files, so not listed after them: lib/symbols.js"),
            "{text}"
        );
        assert!(
            text.contains("Importing many files, so their imports are not listed: pino.js"),
            "{text}"
        );
        // The edge to the hub is gone, the edge between two ordinary files stays.
        assert!(text.contains("proto.js  36  → lib/f0.js\n"), "{text}");
        let pino = text
            .lines()
            .find(|line| line.starts_with("pino.js"))
            .unwrap();
        assert!(!pino.contains('→'), "{text}");
    }

    #[test]
    fn the_input_is_deterministic() {
        assert_eq!(
            input(&files(), &ImportGraph::default()),
            input(&files(), &ImportGraph::default())
        );
    }

    #[test]
    fn a_complete_grouping_passes() {
        let value = json!({
            "groups": [["src/main.rs", "src/agent/mod.rs"], ["src/agent/loop.rs"]],
            "drop": [{ "path": "Cargo.lock", "reason": "a lock file" }],
        });
        assert!(check(&files(), &value).is_empty());
    }

    #[test]
    fn an_invented_path_is_refused() {
        let value = json!({
            "groups": [["src/main.rs", "src/ghost.rs", "src/agent/mod.rs"], ["src/agent/loop.rs"]],
            "drop": [{ "path": "Cargo.lock", "reason": "a lock file" }],
        });
        let errors = check(&files(), &value);
        assert!(errors
            .iter()
            .any(|error| error.contains("not in the review")));
    }

    #[test]
    fn a_missing_file_is_refused() {
        let value = json!({
            "groups": [["src/main.rs"]],
            "drop": [{ "path": "Cargo.lock", "reason": "a lock file" }],
        });
        let errors = check(&files(), &value);
        assert!(errors
            .iter()
            .any(|error| error.contains("neither grouped nor dropped")));
    }

    #[test]
    fn a_file_twice_is_refused() {
        let value = json!({
            "groups": [["src/main.rs", "src/agent/mod.rs", "src/agent/loop.rs"], ["src/main.rs"]],
            "drop": [{ "path": "Cargo.lock", "reason": "a lock file" }],
        });
        let errors = check(&files(), &value);
        assert!(errors.iter().any(|error| error.contains("appears twice")));
    }

    #[test]
    fn a_grouped_file_that_is_also_dropped_is_refused() {
        let value = json!({
            "groups": [["src/main.rs", "src/agent/mod.rs", "src/agent/loop.rs"]],
            "drop": [{ "path": "src/main.rs", "reason": "and dropped" }],
        });
        assert!(!check(&files(), &value).is_empty());
    }

    #[test]
    fn an_empty_group_and_a_reasonless_drop_are_refused() {
        let value = json!({
            "groups": [[]],
            "drop": [
                { "path": "Cargo.lock", "reason": "  " },
                { "path": "src/main.rs", "reason": "x" },
                { "path": "src/agent/mod.rs", "reason": "x" },
                { "path": "src/agent/loop.rs", "reason": "x" },
            ],
        });
        let errors = check(&files(), &value);
        assert!(errors.iter().any(|error| error.contains("is empty")));
        assert!(errors
            .iter()
            .any(|error| error.contains("carries no reason")));
        // The empty group means nothing was grouped; the drops cover the rest, so
        // the only complaint is the empty group and the missing reason.
    }

    #[test]
    fn a_plan_packs_each_group_and_never_spans_two() {
        let value = json!({
            "groups": [["src/main.rs", "src/agent/loop.rs"], ["src/agent/mod.rs"]],
            "drop": [{ "path": "Cargo.lock", "reason": "a lock file" }],
        });
        let planned = plan(&files(), &value, &options()).unwrap();
        assert_eq!(planned.groups, 2);
        assert_eq!(planned.dropped.len(), 1);
        // Two groups, so at least two units, and no unit mixes the two groups.
        assert_eq!(planned.units.len(), 2);
        assert_eq!(
            planned.units[0].paths,
            vec!["src/main.rs", "src/agent/loop.rs"]
        );
        assert_eq!(planned.units[1].paths, vec!["src/agent/mod.rs"]);
    }

    #[test]
    fn a_plan_that_fails_the_check_is_refused_rather_than_half_applied() {
        let value = json!({ "groups": [["src/main.rs"]], "drop": [] });
        assert!(plan(&files(), &value, &options()).is_err());
    }
}
