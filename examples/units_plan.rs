//! Plan units for a repository with a model, and fall back to the packer when
//! the model cannot be used.
//!
//! ```sh
//! cargo run --quiet --example units_plan -- \
//!   --repo /path/to/repo --provider openrouter --model <id> \
//!   --budget 65536 --files 8
//! ```
//!
//! The model groups the files and names what to drop (a small call over a tree
//! of paths and sizes, never contents). The packer turns its groups into
//! budget-sized units. If the call fails, or the grouping fails the check and
//! the repair rounds run out, the packer plans alone — the deterministic floor.

use std::path::PathBuf;
use std::process::ExitCode;

use errwise::model::ProviderKind;
use errwise::planner;
use errwise::providers;
use errwise::units::{plan as pack_files, FileEntry, Unit, UnitOptions};
use errwise::workspace::Workspace;

#[tokio::main]
async fn main() -> ExitCode {
    let mut root = PathBuf::from(".");
    let mut kind = ProviderKind::Openrouter;
    let mut model: Option<String> = None;
    let mut options = UnitOptions::default();

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--repo" => match args.next() {
                Some(path) => root = PathBuf::from(path),
                None => return fail("--repo needs a path"),
            },
            "--provider" => match args.next().as_deref() {
                Some("openai") => kind = ProviderKind::Openai,
                Some("openrouter") => kind = ProviderKind::Openrouter,
                _ => return fail("--provider is openai or openrouter"),
            },
            "--model" => match args.next() {
                Some(value) => model = Some(value),
                None => return fail("--model needs an id"),
            },
            "--budget" => match args.next().and_then(|value| value.parse().ok()) {
                Some(bytes) => options.max_unit_bytes = bytes,
                None => return fail("--budget needs a byte count"),
            },
            "--files" => match args.next().and_then(|value| value.parse().ok()) {
                Some(count) => options.max_files_per_unit = count,
                None => return fail("--files needs a count"),
            },
            other => root = PathBuf::from(other),
        }
    }
    let Some(model) = model else {
        return fail("--model is required");
    };

    let files = match collect(&root) {
        Ok(files) => files,
        Err(error) => {
            eprintln!("units_plan: {error}");
            return ExitCode::from(2);
        }
    };

    let (units, dropped, source) = match providers::sampling_from_env(kind, None, None, false)
        .and_then(|sampling| providers::make_provider(kind, model, sampling))
    {
        Ok(provider) => match plan_with_model(&provider, &files, &options).await {
            Ok((units, dropped)) => (units, dropped, "model"),
            Err(error) => {
                eprintln!("units_plan: the model plan was not usable ({error:#}); packing alone");
                (
                    pack_files(&files, &options),
                    Vec::new(),
                    "packer (fallback)",
                )
            }
        },
        Err(error) => {
            eprintln!("units_plan: no provider ({error:#}); packing alone");
            (
                pack_files(&files, &options),
                Vec::new(),
                "packer (fallback)",
            )
        }
    };

    let report = serde_json::json!({
        "source": source,
        "files": files.len(),
        "units": units
            .iter()
            .map(|unit| serde_json::json!({
                "paths": unit.paths,
                "bytes": unit.bytes,
                "oversized": unit.oversized,
            }))
            .collect::<Vec<_>>(),
        "dropped": dropped
            .iter()
            .map(|entry| serde_json::json!({ "path": entry.path, "reason": entry.reason }))
            .collect::<Vec<_>>(),
    });
    println!(
        "{}",
        serde_json::to_string_pretty(&report).unwrap_or_default()
    );

    eprintln!(
        "units_plan: {} file(s) -> {} unit(s), {} dropped, via {}",
        files.len(),
        units.len(),
        dropped.len(),
        source
    );
    ExitCode::SUCCESS
}

/// One planning call, with the check wired as the tool's refusals so the model
/// has a chance to repair a grouping the harness cannot use.
async fn plan_with_model(
    provider: &dyn providers::ReviewProvider,
    files: &[FileEntry],
    options: &UnitOptions,
) -> anyhow::Result<(Vec<Unit>, Vec<planner::DropEntry>)> {
    let contract = providers::units_contract()?;
    let input = planner::input(files);
    // The check is handed to the call and outlives this frame, so it owns the
    // file list rather than borrowing it.
    let known = files.to_vec();
    let (payload, _usage) = errwise::review::one_shot_checked(
        provider,
        contract.system_prompt,
        &input,
        contract.tool_name,
        contract.description,
        contract.parameters,
        move |value| planner::check(&known, value),
        // One call, plus room to repair a refused grouping.
        4,
    )
    .await?;
    let planned = planner::plan(files, &payload, options)?;
    Ok((planned.units, planned.dropped))
}

fn collect(root: &std::path::Path) -> anyhow::Result<Vec<FileEntry>> {
    let workspace = Workspace::discover(root)?;
    let mut entries = Vec::new();
    for path in workspace.files()? {
        if let Ok(metadata) = std::fs::metadata(workspace.root().join(&path)) {
            entries.push(FileEntry {
                path,
                bytes: metadata.len() as usize,
            });
        }
    }
    Ok(entries)
}

fn fail(message: &str) -> ExitCode {
    eprintln!("units_plan: {message}");
    ExitCode::from(2)
}
