use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result};
use globset::{Glob, GlobSet, GlobSetBuilder};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::baseline::{Baseline, BaselineDiff};
use crate::git::GitRepo;
use crate::model::{Finding, Priority, ReviewInput, ScoredReport};
use crate::policy::Policy;
use crate::providers::{ReviewProvider, TOOL_NAME};
use crate::source::{GitSource, Source, WorktreeSource};
use crate::validate::{schema_errors, semantic_errors_with_source, DiffScope};

#[derive(Debug, Clone)]
pub struct ReviewOptions {
    pub repo: PathBuf,
    pub mode: ReviewMode,
    pub policy_path: Option<PathBuf>,
    pub output_dir: PathBuf,
    pub baseline_path: Option<PathBuf>,
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    pub max_file_bytes: usize,
    pub max_unit_chars: usize,
    pub context_lines: usize,
    pub max_units: usize,
    pub fail_on: Vec<Priority>,
    pub baseline_aware: bool,
}

#[derive(Debug, Clone)]
pub enum ReviewMode {
    Diff { base: String, head: String },
    Repo,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunReport {
    pub tool: String,
    pub version: String,
    pub status: String,
    pub mode: String,
    pub provider: String,
    pub model: String,
    pub policy: String,
    pub policy_version: String,
    pub findings: usize,
    pub blocking: bool,
    pub exit_code: i32,
    pub duration_ms: u128,
    pub base: Option<String>,
    pub head: Option<String>,
    pub units: usize,
    pub reviewed_files: usize,
    pub skipped_files: usize,
    pub repair_attempts: usize,
    pub warnings: Vec<String>,
    pub usage: Vec<Value>,
    /// SHA-256 over the canonical raw findings, the effective policy and
    /// scoring-relevant metadata. Identical inputs produce identical values.
    pub input_fingerprint: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CoverageReport {
    pub complete: bool,
    pub reviewed_files: Vec<String>,
    pub skipped: Vec<SkippedFile>,
    pub units: Vec<ReviewUnitInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkippedFile {
    pub path: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewUnitInfo {
    pub id: usize,
    pub files: Vec<String>,
    pub chars: usize,
    pub findings: usize,
    pub repaired: bool,
}

pub struct ReviewOutcome {
    pub report: ScoredReport,
    pub raw: ReviewInput,
    pub run: RunReport,
    pub baseline_diff: Option<BaselineDiff>,
    pub coverage: Option<CoverageReport>,
}

struct Unit {
    id: usize,
    files: Vec<String>,
    prompt: String,
}

#[derive(Debug, Clone)]
struct SelectedFile {
    path: String,
    bytes: Vec<u8>,
}

pub struct Reviewer<'a> {
    provider: &'a dyn ReviewProvider,
}

impl<'a> Reviewer<'a> {
    pub fn new(provider: &'a dyn ReviewProvider) -> Self {
        Self { provider }
    }

    pub async fn run(&self, options: &ReviewOptions) -> Result<ReviewOutcome> {
        let started = Instant::now();
        let policy = Policy::load(options.policy_path.as_deref())?;
        std::fs::create_dir_all(&options.output_dir)
            .with_context(|| format!("create output directory {}", options.output_dir.display()))?;
        let repo = GitRepo::discover(&options.repo)?;
        let include = build_globs(&options.include)?;
        let exclude = build_globs(&options.exclude)?;

        let (mode, base, head, diff_scope, files, source) = match &options.mode {
            ReviewMode::Diff { base, head } => {
                let resolved_head = repo.resolve(head)?;
                let merge_base = repo.merge_base(base, &resolved_head)?;
                let diff = repo.diff_unified_zero(&merge_base, &resolved_head)?;
                let scope = DiffScope::from_unified_diff(&diff);
                let files = scope.paths();
                (
                    "diff",
                    Some(merge_base),
                    Some(resolved_head.clone()),
                    Some(scope),
                    files,
                    Box::new(GitSource::new(&repo, resolved_head)) as Box<dyn Source>,
                )
            }
            ReviewMode::Repo => (
                "repo",
                None,
                None,
                None,
                repo.tracked_files()?,
                Box::new(WorktreeSource::new(repo.root())) as Box<dyn Source>,
            ),
        };

        let mut skipped = Vec::new();
        let mut selected = Vec::new();
        for path in files {
            if !include.is_match(&path) {
                skipped.push(SkippedFile {
                    path,
                    reason: "not included".into(),
                });
                continue;
            }
            if exclude.is_match(&path) {
                skipped.push(SkippedFile {
                    path,
                    reason: "excluded".into(),
                });
                continue;
            }
            let bytes = match source.read(&path)? {
                Some(bytes) => bytes,
                None => {
                    skipped.push(SkippedFile {
                        path,
                        reason: "not a regular source file".into(),
                    });
                    continue;
                }
            };
            if bytes.len() > options.max_file_bytes {
                skipped.push(SkippedFile {
                    path,
                    reason: format!("larger than {} bytes", options.max_file_bytes),
                });
                continue;
            }
            if bytes.contains(&0) {
                skipped.push(SkippedFile {
                    path,
                    reason: "binary".into(),
                });
                continue;
            }
            if std::str::from_utf8(&bytes).is_err() {
                skipped.push(SkippedFile {
                    path,
                    reason: "not UTF-8".into(),
                });
                continue;
            }
            selected.push(SelectedFile { path, bytes });
        }

        let units = build_units(
            &selected,
            diff_scope.as_ref(),
            options.context_lines,
            options.max_unit_chars,
        )?;
        if units.len() > options.max_units {
            anyhow::bail!(
                "review needs {} units, above --max-units {}; narrow the scope",
                units.len(),
                options.max_units
            );
        }

        let mut raw = ReviewInput {
            findings: Vec::new(),
        };
        let mut unit_infos = Vec::new();
        let mut usage = Vec::new();
        let mut observed_models = Vec::new();
        let mut warnings = Vec::new();
        let mut repair_attempts = 0;
        for unit in &units {
            let (payload, repaired, unit_usage, observed_model) = self
                .submit_with_repair(unit, source.as_ref(), diff_scope.as_ref())
                .await
                .with_context(|| format!("review unit {}", unit.id))?;
            if repaired {
                repair_attempts += 1;
            }
            if !observed_model.is_empty() && !observed_models.contains(&observed_model) {
                observed_models.push(observed_model);
            }
            if let Some(value) = unit_usage {
                usage.push(value);
            }
            let mut input: ReviewInput =
                serde_json::from_value(payload).context("deserialize validated findings")?;
            let before = input.findings.len();
            dedupe_findings(&mut input.findings);
            if input.findings.len() != before {
                warnings.push(format!(
                    "unit {}: removed {} duplicate finding(s)",
                    unit.id,
                    before - input.findings.len()
                ));
            }
            let unit_findings = input.findings.len();
            raw.findings.append(&mut input.findings);
            unit_infos.push(ReviewUnitInfo {
                id: unit.id,
                files: unit.files.clone(),
                chars: unit.prompt.len(),
                findings: unit_findings,
                repaired,
            });
        }
        raw.findings.sort_by(|a, b| {
            (&a.path, a.line_start, a.line_end, a.pattern_id).cmp(&(
                &b.path,
                b.line_start,
                b.line_end,
                b.pattern_id,
            ))
        });

        let mut report = policy.score(&raw);
        let reviewed_files = selected.len();
        let skipped_files = skipped.len();
        let reviewed_paths: Vec<String> = selected.iter().map(|file| file.path.clone()).collect();
        let input_fingerprint = fingerprint_input(&raw, &policy)?;
        let baseline_diff = match &options.baseline_path {
            Some(path) if path.is_file() => {
                let baseline = Baseline::load(path)?;
                Some(baseline.apply(&mut report))
            }
            Some(path) => {
                warnings.push(format!(
                    "baseline {} does not exist; all findings are new",
                    path.display()
                ));
                let baseline = Baseline {
                    version: 1,
                    entries: Vec::new(),
                };
                Some(baseline.apply(&mut report))
            }
            None => None,
        };
        let blocking = report.blocks(&options.fail_on, options.baseline_aware);
        let exit_code = if blocking { 1 } else { 0 };
        let coverage = (mode == "repo").then_some(CoverageReport {
            complete: true,
            reviewed_files: reviewed_paths,
            skipped,
            units: unit_infos,
        });
        let run = RunReport {
            tool: "errwise".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            status: "ok".into(),
            mode: mode.into(),
            provider: self.provider.name().into(),
            model: if observed_models.is_empty() {
                self.provider.model().into()
            } else {
                observed_models.join(",")
            },
            policy: policy.policy.clone(),
            policy_version: policy.version.clone(),
            findings: report.findings.len(),
            blocking,
            exit_code,
            duration_ms: started.elapsed().as_millis(),
            base,
            head,
            units: units.len(),
            reviewed_files,
            skipped_files,
            repair_attempts,
            warnings,
            usage,
            input_fingerprint,
        };
        write_artifacts(
            options,
            &raw,
            &report,
            &run,
            baseline_diff.as_ref(),
            coverage.as_ref(),
        )?;
        Ok(ReviewOutcome {
            report,
            raw,
            run,
            baseline_diff,
            coverage,
        })
    }

    async fn submit_with_repair(
        &self,
        unit: &Unit,
        source: &dyn Source,
        diff_scope: Option<&DiffScope>,
    ) -> Result<(Value, bool, Option<Value>, String)> {
        let first = self.provider.submit(&unit.prompt).await?;
        let observed_model = first.model.clone();
        let mut usage = Vec::new();
        if let Some(value) = first.usage.clone() {
            usage.push(value);
        }
        let first_errors = validate_payload(&first.payload, source, diff_scope);
        if first_errors.is_empty() {
            return Ok((first.payload, false, combine_usage(usage), observed_model));
        }
        let repair_prompt = format!(
            "{}\n\nThe previous submission was invalid. Fix only the reported problems and call {TOOL_NAME} again.\n\nValidation errors:\n{}\n\nPrevious submission:\n{}\n",
            unit.prompt,
            first_errors
                .iter()
                .map(|error| format!("- {error}"))
                .collect::<Vec<_>>()
                .join("\n"),
            serde_json::to_string_pretty(&first.payload)?
        );
        let second = self
            .provider
            .submit(&repair_prompt)
            .await
            .context("repair submission")?;
        if let Some(value) = second.usage.clone() {
            usage.push(value);
        }
        let second_errors = validate_payload(&second.payload, source, diff_scope);
        if !second_errors.is_empty() {
            anyhow::bail!(
                "submission still invalid after one repair attempt:\n  {}",
                second_errors.join("\n  ")
            );
        }
        Ok((second.payload, true, combine_usage(usage), observed_model))
    }
}

fn fingerprint_input(raw: &ReviewInput, policy: &Policy) -> Result<String> {
    let mut hasher = Sha256::new();
    hasher.update(b"errwise-input-v1\0");
    hasher.update(serde_json::to_vec(raw)?);
    hasher.update(b"\0policy\0");
    hasher.update(serde_json::to_vec(policy)?);
    hasher.update(b"\0schema\0");
    hasher.update(crate::validate::FINDING_SCHEMA.as_bytes());
    Ok(format!("sha256:{:x}", hasher.finalize()))
}

fn combine_usage(usage: Vec<Value>) -> Option<Value> {
    match usage.len() {
        0 => None,
        1 => usage.into_iter().next(),
        _ => Some(Value::Array(usage)),
    }
}

fn validate_payload(
    payload: &Value,
    source: &dyn Source,
    diff_scope: Option<&DiffScope>,
) -> Vec<String> {
    let mut errors = match schema_errors(payload) {
        Ok(errors) => errors,
        Err(error) => return vec![error.to_string()],
    };
    if !errors.is_empty() {
        return errors;
    }
    let input: ReviewInput = match serde_json::from_value(payload.clone()) {
        Ok(input) => input,
        Err(error) => return vec![format!("deserialize findings: {error}")],
    };
    errors.extend(semantic_errors_with_source(&input, source, diff_scope));
    errors.extend(crate::validate::duplicate_errors(&input));
    errors
}

fn build_globs(patterns: &[String]) -> Result<GlobSet> {
    let mut builder = GlobSetBuilder::new();
    for pattern in patterns {
        builder.add(Glob::new(pattern).with_context(|| format!("invalid glob {pattern:?}"))?);
    }
    builder.build().context("build glob set")
}

fn build_units(
    files: &[SelectedFile],
    diff_scope: Option<&DiffScope>,
    context_lines: usize,
    max_unit_chars: usize,
) -> Result<Vec<Unit>> {
    let mut units = Vec::new();
    let mut current_files = Vec::new();
    let mut current_body = String::new();
    let mut current_chars = 0;
    for file in files {
        let path = &file.path;
        let text = std::str::from_utf8(&file.bytes)
            .with_context(|| format!("decode selected file {path} as UTF-8"))?;
        let sections = file_sections(path, text, diff_scope, context_lines);
        for section in sections {
            let section_chars = section.len();
            if section_chars > max_unit_chars {
                anyhow::bail!(
                    "review section for {path} has {section_chars} chars, above --max-unit-chars {max_unit_chars}"
                );
            }
            if !current_body.is_empty() && current_chars + section_chars > max_unit_chars {
                units.push(make_unit(units.len() + 1, &current_files, &current_body));
                current_files.clear();
                current_body.clear();
                current_chars = 0;
            }
            if !current_files.contains(path) {
                current_files.push(path.clone());
            }
            current_body.push_str(&section);
            current_chars += section_chars;
        }
    }
    if !current_body.is_empty() {
        units.push(make_unit(units.len() + 1, &current_files, &current_body));
    }
    Ok(units)
}

fn make_unit(id: usize, files: &[String], body: &str) -> Unit {
    let mut prompt = String::new();
    prompt.push_str(
        "Review the supplied source for error-handling defects. Evidence quotes must be the exact source line without the line-number prefix. Report only defects supported by this code; do not invent context.\n\n",
    );
    prompt.push_str(body);
    Unit {
        id,
        files: files.to_vec(),
        prompt,
    }
}

fn file_sections(
    path: &str,
    text: &str,
    diff_scope: Option<&DiffScope>,
    context_lines: usize,
) -> Vec<String> {
    let lines: Vec<&str> = text.lines().collect();
    let ranges = match diff_scope {
        None => vec![(1, lines.len())],
        Some(scope) => {
            let mut ranges: Vec<(usize, usize)> = Vec::new();
            for line in 1..=lines.len() {
                if scope.contains(path, line, line) {
                    let start = line.saturating_sub(context_lines).max(1);
                    let end = (line + context_lines).min(lines.len());
                    if let Some(last) = ranges.last_mut() {
                        if start <= last.1 + 1 {
                            last.1 = last.1.max(end);
                            continue;
                        }
                    }
                    ranges.push((start, end));
                }
            }
            ranges
        }
    };
    ranges
        .into_iter()
        .filter(|(start, end)| start <= end)
        .map(|(start, end)| {
            let mut section = format!("--- {path} lines {start}-{end} ---\n");
            for line in start..=end {
                section.push_str(&format!("{line:6}\t{}\n", lines[line - 1]));
            }
            section.push('\n');
            section
        })
        .collect()
}

fn dedupe_findings(findings: &mut Vec<Finding>) {
    findings.sort_by(|a, b| {
        (&a.path, a.line_start, a.line_end, a.pattern_id, &a.message).cmp(&(
            &b.path,
            b.line_start,
            b.line_end,
            b.pattern_id,
            &b.message,
        ))
    });
    findings.dedup_by(|a, b| {
        a.fingerprint() == b.fingerprint() && a.message == b.message && a.evidence == b.evidence
    });
}

fn write_artifacts(
    options: &ReviewOptions,
    raw: &ReviewInput,
    report: &ScoredReport,
    run: &RunReport,
    baseline_diff: Option<&BaselineDiff>,
    coverage: Option<&CoverageReport>,
) -> Result<()> {
    let dir = &options.output_dir;
    write_json(&dir.join("findings.raw.json"), raw)?;
    write_json(&dir.join("findings.scored.json"), report)?;
    std::fs::write(
        dir.join("review.md"),
        crate::report::render_markdown(report, baseline_diff),
    )?;
    write_json(
        &dir.join("results.sarif"),
        &crate::report::render_sarif(report),
    )?;
    write_json(&dir.join("run.json"), run)?;
    if let Some(diff) = baseline_diff {
        write_json(&dir.join("baseline-diff.json"), diff)?;
    }
    if let Some(coverage) = coverage {
        write_json(&dir.join("coverage.json"), coverage)?;
    }
    Ok(())
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let text = serde_json::to_string_pretty(value)? + "\n";
    std::fs::write(path, text).with_context(|| format!("write {}", path.display()))
}

pub fn default_excludes() -> Vec<String> {
    [
        ".git/**",
        "target/**",
        "node_modules/**",
        "vendor/**",
        "dist/**",
        "build/**",
        ".venv/**",
        "*.lock",
        "package-lock.json",
        "*.min.js",
        "*.svg",
        "*.png",
        "*.jpg",
        "*.jpeg",
        "*.gif",
        "*.pdf",
        "*.zip",
    ]
    .into_iter()
    .map(String::from)
    .collect()
}

pub fn parse_fail_on(value: &str) -> Result<Vec<Priority>> {
    value
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(str::parse)
        .collect()
}

pub fn baseline_from_file(path: &Path) -> Result<Baseline> {
    let input = crate::validate::read_input(path)?;
    Ok(Baseline::from_input(&input))
}

pub fn empty_report(policy: &Policy) -> ScoredReport {
    policy.score(&ReviewInput {
        findings: Vec::new(),
    })
}

pub fn json_findings(findings: Vec<Finding>) -> Value {
    json!({ "findings": findings })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fail_on_parser_accepts_priorities() {
        assert_eq!(
            parse_fail_on("P0, P1").unwrap(),
            vec![Priority::P0, Priority::P1]
        );
    }

    #[test]
    fn sections_keep_source_text_after_tab() {
        let text = "fn main() {\n    let _ = std::fs::remove_file(\"x\");\n}\n";
        let sections = file_sections("src/main.rs", text, None, 0);
        assert!(sections[0].contains("\t    let _ = std::fs::remove_file(\"x\");"));
    }

    struct FakeProvider;

    #[async_trait::async_trait]
    impl ReviewProvider for FakeProvider {
        async fn submit(&self, _user_prompt: &str) -> Result<crate::providers::Completion> {
            let payload = json!({
                "findings": [{
                    "pattern_id": "EH02",
                    "path": "payment.py",
                    "line_start": 17,
                    "line_end": 19,
                    "facts": {
                        "failure_point": "persistence",
                        "failure_effect": "silent_wrong_persisted",
                        "data_class": "money",
                        "blast_radius": "request",
                        "exposure": "unknown",
                        "test_covers_path": "unknown",
                        "observability": "neither",
                        "recoverability": "unknown"
                    },
                    "evidence": [{"path": "payment.py", "line": 19, "quote": "pass"}],
                    "message": "commit failure is swallowed",
                    "suggestion": null,
                    "confidence": 0.9
                }]
            });
            Ok(crate::providers::Completion {
                payload,
                usage: Some(json!({"total_tokens": 12})),
                model: "gpt-5.1-2025-11-13".into(),
            })
        }

        fn name(&self) -> &'static str {
            "openai"
        }

        fn model(&self) -> &str {
            "gpt-5.1"
        }
    }

    #[tokio::test]
    async fn run_records_the_model_returned_by_the_provider() {
        let repo = tempfile::tempdir().unwrap();
        let output = tempfile::tempdir().unwrap();
        let run_git = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .arg("-C")
                .arg(repo.path())
                .args(args)
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?}");
        };
        run_git(&["init", "-q"]);
        run_git(&["config", "user.email", "errwise@example.invalid"]);
        run_git(&["config", "user.name", "Errwise Test"]);
        std::fs::write(
            repo.path().join("payment.py"),
            include_str!("../tests/fixtures/source/payment.py"),
        )
        .unwrap();
        run_git(&["add", "payment.py"]);
        run_git(&["commit", "-q", "-m", "fixture"]);

        let options = ReviewOptions {
            repo: repo.path().to_path_buf(),
            mode: ReviewMode::Repo,
            policy_path: None,
            output_dir: output.path().to_path_buf(),
            baseline_path: None,
            include: vec!["**".into()],
            exclude: default_excludes(),
            max_file_bytes: 200_000,
            max_unit_chars: 60_000,
            context_lines: 30,
            max_units: 10,
            fail_on: vec![Priority::P0, Priority::P1],
            baseline_aware: false,
        };
        let outcome = Reviewer::new(&FakeProvider).run(&options).await.unwrap();
        assert_eq!(outcome.run.model, "gpt-5.1-2025-11-13");
        let on_disk: RunReport =
            serde_json::from_str(&std::fs::read_to_string(output.path().join("run.json")).unwrap())
                .unwrap();
        assert_eq!(on_disk.model, "gpt-5.1-2025-11-13");
        assert_eq!(on_disk.findings, 1);
    }
}
