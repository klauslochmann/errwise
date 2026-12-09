//! Print the unit plan for a repository, so the generic planner can be tried
//! and eyeballed without wiring it into a run.
//!
//! ```sh
//! cargo run --quiet --example units -- --budget 65536 --files 8 /path/to/repo
//! ```
//!
//! `--budget` is the largest unit in bytes and `--files` the most files in one
//! unit (`0` for no cap). The plan is printed as JSON: one entry per unit with
//! its paths, its byte count and whether it holds an oversized file.

use std::path::PathBuf;
use std::process::ExitCode;

use errwise::units::{plan, FileEntry, UnitOptions};
use errwise::workspace::Workspace;

fn main() -> ExitCode {
    let mut options = UnitOptions::default();
    let mut root: Option<PathBuf> = None;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--budget" => match args.next().and_then(|value| value.parse().ok()) {
                Some(bytes) => options.max_unit_bytes = bytes,
                None => {
                    eprintln!("units: --budget needs a byte count");
                    return ExitCode::from(2);
                }
            },
            "--files" => match args.next().and_then(|value| value.parse().ok()) {
                Some(count) => options.max_files_per_unit = count,
                None => {
                    eprintln!("units: --files needs a count");
                    return ExitCode::from(2);
                }
            },
            other => root = Some(PathBuf::from(other)),
        }
    }
    let root = root.unwrap_or_else(|| PathBuf::from("."));

    let workspace = match Workspace::discover(&root) {
        Ok(workspace) => workspace,
        Err(error) => {
            eprintln!("units: {error:#}");
            return ExitCode::from(2);
        }
    };
    let files = match workspace.files() {
        Ok(files) => files,
        Err(error) => {
            eprintln!("units: {error:#}");
            return ExitCode::from(2);
        }
    };

    let entries: Vec<FileEntry> = files
        .into_iter()
        .filter_map(|path| {
            let bytes = std::fs::metadata(workspace.root().join(&path)).ok()?.len();
            Some(FileEntry {
                path,
                bytes: bytes as usize,
            })
        })
        .collect();

    let units = plan(&entries, &options);
    let oversized = units.iter().filter(|unit| unit.oversized).count();
    let largest = units.iter().map(|unit| unit.bytes).max().unwrap_or(0);

    let report: Vec<serde_json::Value> = units
        .iter()
        .map(|unit| {
            serde_json::json!({
                "paths": unit.paths,
                "bytes": unit.bytes,
                "oversized": unit.oversized,
            })
        })
        .collect();
    println!(
        "{}",
        serde_json::to_string_pretty(&report).unwrap_or_else(|_| "[]".to_string())
    );

    eprintln!(
        "units: {} file(s) -> {} unit(s), largest {} bytes, {} oversized, budget {} bytes / {} file(s)",
        entries.len(),
        units.len(),
        largest,
        oversized,
        options.max_unit_bytes,
        options.max_files_per_unit,
    );
    ExitCode::SUCCESS
}
