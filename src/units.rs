//! Generic units: split a list of files into review units.
//!
//! A repo-wide run must not put every file of a selection into one agent turn:
//! the context compacts mid-turn, drops what was read, and the model reads it
//! again. The design behind the fix is in `docs/Legacy/repo-units.md`. This module is
//! its **deterministic floor** — the part that needs neither a model nor a
//! parser.
//!
//! It is deliberately generic. The input is a list of files with their sizes
//! (a path and a byte count), never the file contents, so it knows nothing about
//! a language and never guesses one. The output is a **partition of that list
//! into subsets**: every file appears exactly once, in a unit of its own or
//! packed with others. Given the same input and options the same plan comes out.
//!
//! What it does *not* do: it never splits a *file*. A file larger than the
//! budget becomes a unit of its own and is flagged [`Unit::oversized`], for a
//! later pass — the block scanner (Tier 1) or the model planner — to split
//! within the file.

use std::collections::HashMap;

use clap::ValueEnum;

/// One file as the planner sees it: its path and how large it is.
///
/// Only these two fields exist on purpose. A size is enough to pack; anything
/// more would mean reading the file, and reading it would mean guessing a
/// language.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileEntry {
    /// A `/`-separated path, relative to the repository root.
    pub path: String,
    /// The file's size in bytes.
    pub bytes: usize,
}

/// How a repo-wide run forms its units.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum UnitMode {
    /// One turn over every file.
    Off,
    /// Pack whole files into budget-sized units; no model call.
    Pack,
    /// A model groups the files and drops what is not worth reading; the packer
    /// then packs each group. Falls back to `pack` on any failure.
    ///
    /// The default: a repository should not have to be sized by hand before it
    /// can be reviewed. A selection that already fits one unit skips the call.
    #[default]
    Plan,
}

/// How far a unit's read-only tools may reach.
///
/// A unit exists so a turn holds only its own files. Without confinement the
/// model can read the whole repository again and the turn is as wide as before,
/// which is the failure the units are for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum UnitReach {
    /// `read`/`grep`/`list` see the unit's files only. The default with units.
    #[default]
    Unit,
    /// The tools reach the whole repository, so a unit can cite its callers.
    Repo,
}

/// The unit settings of a run, with the packer's own options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitPlan {
    pub mode: UnitMode,
    pub reach: UnitReach,
    pub pack: UnitOptions,
    /// How many units may be in flight at once. The units do not depend on each
    /// other, and a repository of many small ones would otherwise spend the whole
    /// run on round-trips it could overlap.
    pub parallel: usize,
}

/// How many units run at once unless the caller says otherwise.
pub const DEFAULT_PARALLEL: usize = 5;

impl UnitPlan {
    /// The pre-units behaviour: one turn over every file. Named so a caller that
    /// wants the old shape does not have to spell out why.
    pub fn off() -> Self {
        Self {
            mode: UnitMode::Off,
            ..Self::default()
        }
    }
}

impl Default for UnitPlan {
    fn default() -> Self {
        Self {
            mode: UnitMode::default(),
            reach: UnitReach::default(),
            pack: UnitOptions::default(),
            parallel: DEFAULT_PARALLEL,
        }
    }
}

/// How the planner packs. A byte budget stands in for a token budget — roughly
/// four bytes to a token for source text — so a unit is a fraction of the
/// model's window rather than the whole of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitOptions {
    /// Largest unit, in bytes. A file over this becomes an oversized unit.
    pub max_unit_bytes: usize,
    /// Most files in one unit; `0` means no cap.
    pub max_files_per_unit: usize,
}

impl Default for UnitOptions {
    fn default() -> Self {
        // ~64 KiB is ~16k tokens: a comfortable slice of a 250k-token window
        // that leaves the model room to read anchors around the unit.
        Self {
            max_unit_bytes: 64 * 1024,
            // No file cap: the byte budget bounds a unit, and a cap only cuts
            // a coherent group of small files apart.
            max_files_per_unit: 0,
        }
    }
}

/// One unit: a subset of the input list, and what it costs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unit {
    /// The files of this unit, in the order they were planned.
    pub paths: Vec<String>,
    /// Sum of the files' sizes.
    pub bytes: usize,
    /// True when a single file exceeded the budget and stands alone, needing a
    /// within-file split before it can be reviewed as one context.
    pub oversized: bool,
}

impl Unit {
    /// How many files the unit holds.
    pub fn len(&self) -> usize {
        self.paths.len()
    }

    /// True when the unit holds no file (never returned by [`plan`]).
    pub fn is_empty(&self) -> bool {
        self.paths.is_empty()
    }
}

/// Partition `files` into units.
///
/// Guarantees, in order of importance:
///
/// - **every file appears exactly once** — the plan is a partition, so nothing
///   is reviewed twice and nothing is dropped;
/// - **no unit exceeds `max_unit_bytes`** unless the file itself does, in which
///   case it stands alone and is flagged;
/// - **a directory stays together** where the budget allows: files are grouped
///   by parent directory, and the input order survives inside a directory;
/// - **deterministic**: the plan is a pure function of `files` and `options`.
pub fn plan(files: &[FileEntry], options: &UnitOptions) -> Vec<Unit> {
    let mut order: Vec<&FileEntry> = files.iter().collect();

    // Rank each parent directory by first appearance, then sort by that rank
    // with a *stable* sort, so files of one directory stay adjacent and the
    // caller's order survives inside a directory.
    let mut rank: HashMap<&str, usize> = HashMap::new();
    for file in &order {
        let next = rank.len();
        rank.entry(parent(&file.path)).or_insert(next);
    }
    order.sort_by_key(|file| rank[parent(&file.path)]);

    let mut units: Vec<Unit> = Vec::new();
    for file in order {
        let oversized = file.bytes > options.max_unit_bytes;
        let fits = !oversized
            && units.last().is_some_and(|unit| {
                let under_file_cap = options.max_files_per_unit == 0
                    || unit.paths.len() < options.max_files_per_unit;
                under_file_cap && unit.bytes + file.bytes <= options.max_unit_bytes
            });
        if fits {
            let unit = units.last_mut().expect("checked by `fits`");
            unit.paths.push(file.path.clone());
            unit.bytes += file.bytes;
        } else {
            units.push(Unit {
                paths: vec![file.path.clone()],
                bytes: file.bytes,
                oversized,
            });
        }
    }
    units
}

/// The parent directory of a `/`-separated path, or `""` at the root.
fn parent(path: &str) -> &str {
    match path.rfind('/') {
        Some(index) => &path[..index],
        None => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, bytes: usize) -> FileEntry {
        FileEntry {
            path: path.to_string(),
            bytes,
        }
    }

    fn options(max_unit_bytes: usize, max_files_per_unit: usize) -> UnitOptions {
        UnitOptions {
            max_unit_bytes,
            max_files_per_unit,
        }
    }

    fn paths_of(units: &[Unit]) -> Vec<Vec<String>> {
        units.iter().map(|unit| unit.paths.clone()).collect()
    }

    #[test]
    fn an_empty_list_plans_no_units() {
        assert!(plan(&[], &UnitOptions::default()).is_empty());
    }

    #[test]
    fn files_that_fit_share_a_unit() {
        let files = vec![file("a.rs", 100), file("b.rs", 100), file("c.rs", 100)];
        let units = plan(&files, &options(1000, 8));
        assert_eq!(units.len(), 1);
        assert_eq!(units[0].bytes, 300);
        assert!(!units[0].oversized);
    }

    #[test]
    fn a_unit_never_exceeds_the_budget() {
        let files = vec![file("a.rs", 400), file("b.rs", 400), file("c.rs", 400)];
        let units = plan(&files, &options(500, 8));
        assert_eq!(units.len(), 3);
        assert!(units.iter().all(|unit| unit.bytes <= 500));
    }

    #[test]
    fn a_file_larger_than_the_budget_is_its_own_flagged_unit() {
        let files = vec![
            file("small.rs", 10),
            file("big.rs", 9999),
            file("other.rs", 10),
        ];
        let units = plan(&files, &options(500, 8));
        let big = units
            .iter()
            .find(|unit| unit.paths.contains(&"big.rs".to_string()))
            .expect("the oversized file is planned");
        assert!(big.oversized);
        assert_eq!(big.paths, vec!["big.rs".to_string()]);
        // The small neighbours did not join it.
        assert!(units
            .iter()
            .all(|unit| unit.paths.len() <= 1 || !unit.oversized));
    }

    #[test]
    fn every_file_appears_exactly_once() {
        let files = vec![
            file("src/a.rs", 100),
            file("src/agent/b.rs", 9000),
            file("src/c.rs", 100),
            file("docs/x.md", 100),
            file("Cargo.toml", 50),
        ];
        let units = plan(&files, &options(400, 2));
        let mut seen: Vec<String> = units.iter().flat_map(|unit| unit.paths.clone()).collect();
        let planned = seen.len();
        seen.sort();
        seen.dedup();
        assert_eq!(seen.len(), files.len(), "a file was lost or duplicated");
        assert_eq!(planned, files.len(), "a file appeared twice");
    }

    #[test]
    fn the_plan_is_deterministic() {
        let files = vec![file("a.rs", 10), file("b.rs", 20), file("c/d.rs", 30)];
        let first = plan(&files, &options(40, 8));
        let second = plan(&files, &options(40, 8));
        assert_eq!(first, second);
    }

    #[test]
    fn a_directory_stays_together_and_the_input_order_survives() {
        let files = vec![
            file("src/a.rs", 10),
            file("docs/x.md", 10),
            file("src/b.rs", 10),
        ];
        let units = plan(&files, &options(1000, 8));
        // Everything fits, so one unit; inside it, `src/` files are adjacent
        // and keep the order they arrived in.
        assert_eq!(
            paths_of(&units),
            vec![vec![
                "src/a.rs".to_string(),
                "src/b.rs".to_string(),
                "docs/x.md".to_string(),
            ]]
        );
    }

    #[test]
    fn the_file_cap_starts_a_new_unit() {
        let files = vec![file("a.rs", 1), file("b.rs", 1), file("c.rs", 1)];
        let units = plan(&files, &options(1000, 2));
        assert_eq!(units.len(), 2);
        assert_eq!(units[0].paths.len(), 2);
        assert_eq!(units[1].paths.len(), 1);
    }

    #[test]
    fn a_zero_file_cap_means_no_cap() {
        let files: Vec<FileEntry> = (0..20).map(|i| file(&format!("f{i}.rs"), 1)).collect();
        let units = plan(&files, &options(1000, 0));
        assert_eq!(units.len(), 1);
        assert_eq!(units[0].paths.len(), 20);
    }
}
