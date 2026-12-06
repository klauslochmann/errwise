use std::path::Path;

use anyhow::{Context, Result};
use serde_json::Value;

use crate::model::{Finding, ReviewInput};
use crate::source::{safe_relative_path, Source, WorktreeSource};

pub const FINDING_SCHEMA: &str = include_str!("../schemas/findings.schema.json");
pub const DEDUP_SCHEMA: &str = include_str!("../schemas/dedup.schema.json");

/// Validate a value against an embedded JSON schema and return the violations
/// as human-readable strings. Shared by the finding submission and the dedup
/// verdict contract.
pub fn schema_violations(schema_text: &str, value: &Value) -> Result<Vec<String>> {
    let schema: Value = serde_json::from_str(schema_text).context("parse embedded JSON schema")?;
    let compiled = jsonschema::JSONSchema::compile(&schema)
        .map_err(|error| anyhow::anyhow!("compile embedded schema: {error}"))?;
    if let Err(errors) = compiled.validate(value) {
        return Ok(errors.map(|error| error.to_string()).collect());
    }
    Ok(Vec::new())
}

pub fn schema_errors(value: &Value) -> Result<Vec<String>> {
    schema_violations(FINDING_SCHEMA, value)
}

pub fn dedup_schema_errors(value: &Value) -> Result<Vec<String>> {
    schema_violations(DEDUP_SCHEMA, value)
}

pub fn semantic_errors(
    input: &ReviewInput,
    repo: &Path,
    strict_diff: Option<&DiffScope>,
) -> Vec<String> {
    semantic_errors_with_source(input, &WorktreeSource::new(repo), strict_diff)
}

pub fn semantic_errors_with_source(
    input: &ReviewInput,
    source: &dyn Source,
    strict_diff: Option<&DiffScope>,
) -> Vec<String> {
    let mut errors = Vec::new();
    for (index, finding) in input.findings.iter().enumerate() {
        let prefix = format!("findings[{index}]");
        if finding.line_start == 0 || finding.line_end == 0 {
            errors.push(format!("{prefix}: line numbers must be >= 1"));
        }
        if finding.line_end < finding.line_start {
            errors.push(format!(
                "{prefix}: line_end {} is before line_start {}",
                finding.line_end, finding.line_start
            ));
        }
        if finding.evidence.is_empty() {
            errors.push(format!("{prefix}: at least one evidence item is required"));
        }
        if !(0.0..=1.0).contains(&finding.confidence) {
            errors.push(format!("{prefix}: confidence must be between 0 and 1"));
        }
        if finding.message.trim().is_empty() {
            errors.push(format!("{prefix}: message must not be empty"));
        }
        validate_path(source, &finding.path, &prefix, "path", &mut errors);
        if let Some(scope) = strict_diff {
            if !scope.overlaps(&finding.path, finding.line_start, finding.line_end) {
                errors.push(format!(
                    "{prefix}: {}:{}-{} is outside the reviewed diff",
                    finding.path, finding.line_start, finding.line_end
                ));
            }
        }
        for (evidence_index, evidence) in finding.evidence.iter().enumerate() {
            let evidence_prefix = format!("{prefix}.evidence[{evidence_index}]");
            if evidence.line == 0 {
                errors.push(format!("{evidence_prefix}: line must be >= 1"));
                continue;
            }
            if evidence.quote.is_empty() {
                errors.push(format!("{evidence_prefix}: quote must not be empty"));
            }
            let Some(lines) = read_lines(source, &evidence.path) else {
                errors.push(format!(
                    "{evidence_prefix}: file {:?} does not exist or is not readable",
                    evidence.path
                ));
                continue;
            };
            let Some(actual) = lines.get(evidence.line - 1) else {
                errors.push(format!(
                    "{evidence_prefix}: line {} is outside {:?} ({} lines)",
                    evidence.line,
                    evidence.path,
                    lines.len()
                ));
                continue;
            };
            if actual.trim() != evidence.quote.trim() {
                errors.push(format!(
                    "{evidence_prefix}: quote does not match {}:{} (expected {:?}, got {:?})",
                    evidence.path, evidence.line, evidence.quote, actual
                ));
            }
        }
    }
    errors
}

fn validate_path(
    source: &dyn Source,
    path: &str,
    prefix: &str,
    field: &str,
    errors: &mut Vec<String>,
) {
    if path.is_empty() {
        errors.push(format!("{prefix}: {field} must not be empty"));
        return;
    }
    if !safe_relative_path(path) {
        errors.push(format!(
            "{prefix}: {field} must be a relative Unix-style path without . or .."
        ));
        return;
    }
    match source.read(path) {
        Ok(Some(_)) => {}
        Ok(None) => errors.push(format!(
            "{prefix}: {field} {path:?} does not exist or is not a regular file"
        )),
        Err(error) => errors.push(format!("{prefix}: {field} {path:?} is unreadable: {error}")),
    }
}

fn read_lines(source: &dyn Source, path: &str) -> Option<Vec<String>> {
    let bytes = source.read(path).ok().flatten()?;
    let text = String::from_utf8(bytes).ok()?;
    Some(text.lines().map(ToOwned::to_owned).collect())
}

#[derive(Debug, Clone, Default)]
pub struct DiffScope {
    ranges: Vec<(String, usize, usize)>,
}

impl DiffScope {
    pub fn from_unified_diff(diff: &str) -> Self {
        let mut ranges = Vec::new();
        let mut current_path = None;
        for line in diff.lines() {
            if let Some(path) = line.strip_prefix("+++ b/") {
                current_path = Some(path.to_string());
                continue;
            }
            if let Some(header) = line.strip_prefix("@@ ") {
                let Some(path) = current_path.clone() else {
                    continue;
                };
                if let Some((start, count)) = parse_hunk_new_range(header) {
                    if count > 0 {
                        ranges.push((path, start, start + count - 1));
                    }
                }
            }
        }
        Self { ranges }
    }

    pub fn contains(&self, path: &str, line_start: usize, line_end: usize) -> bool {
        self.ranges.iter().any(|(candidate, start, end)| {
            candidate == path && line_start >= *start && line_end <= *end
        })
    }

    pub fn overlaps(&self, path: &str, line_start: usize, line_end: usize) -> bool {
        self.ranges.iter().any(|(candidate, start, end)| {
            candidate == path && line_start <= *end && line_end >= *start
        })
    }

    pub fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }

    pub fn paths(&self) -> Vec<String> {
        let mut paths: Vec<String> = self
            .ranges
            .iter()
            .map(|(path, _, _)| path.clone())
            .collect();
        paths.sort();
        paths.dedup();
        paths
    }
}

fn parse_hunk_new_range(header: &str) -> Option<(usize, usize)> {
    let plus = header
        .split_whitespace()
        .find(|part| part.starts_with('+'))?;
    let range = plus.trim_start_matches('+');
    let mut parts = range.split(',');
    let start = parts.next()?.parse().ok()?;
    let count = parts.next().unwrap_or("1").parse().ok()?;
    Some((start, count))
}

pub fn parse_input(value: &Value) -> Result<ReviewInput> {
    serde_json::from_value(value.clone()).context("deserialize findings")
}

pub fn read_input(path: &Path) -> Result<ReviewInput> {
    let value = crate::policy::load_json_value(path)?;
    let errors = schema_errors(&value)?;
    if !errors.is_empty() {
        anyhow::bail!(
            "finding schema validation failed:\n  {}",
            errors.join("\n  ")
        );
    }
    parse_input(&value)
}

pub fn duplicate_errors(input: &ReviewInput) -> Vec<String> {
    let mut errors = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for finding in &input.findings {
        if !seen.insert(finding.fingerprint()) {
            errors.push(format!(
                "duplicate finding fingerprint {}",
                finding.fingerprint()
            ));
        }
    }
    errors
}

pub fn evidence_summary(finding: &Finding) -> String {
    finding
        .evidence
        .iter()
        .map(|evidence| format!("{}:{} `{}`", evidence.path, evidence.line, evidence.quote))
        .collect::<Vec<_>>()
        .join("; ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_new_hunk_ranges_only() {
        let diff = "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -10,2 +20,3 @@ fn x()\n context\n";
        let scope = DiffScope::from_unified_diff(diff);
        assert!(scope.contains("src/a.rs", 20, 22));
        assert!(!scope.contains("src/a.rs", 19, 22));
        assert_eq!(scope.paths(), vec!["src/a.rs"]);
    }

    #[test]
    fn deleted_hunks_have_no_new_scope() {
        let diff = "+++ b/src/a.rs\n@@ -1,4 +0,0 @@\n";
        assert!(DiffScope::from_unified_diff(diff).is_empty());
    }
}
