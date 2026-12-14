use std::path::Path;

use anyhow::{Context, Result};
use serde_json::Value;

use crate::model::{Evidence, Finding, ReviewInput};
use crate::source::{safe_relative_path, Source, WorktreeSource};

pub const FINDING_SCHEMA: &str = include_str!("../schemas/findings.schema.json");
pub const RELIABILITY_FINDING_SCHEMA: &str =
    include_str!("../schemas/findings-reliability.schema.json");
pub const ALL_FINDING_SCHEMA: &str = include_str!("../schemas/findings-all.schema.json");
pub const DEDUP_SCHEMA: &str = include_str!("../schemas/dedup.schema.json");
pub const REFUTATION_SCHEMA: &str = include_str!("../schemas/refutation.schema.json");
pub const DAMAGE_SCHEMA: &str = include_str!("../schemas/damage.schema.json");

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
    schema_errors_for(FINDING_SCHEMA, value)
}

/// Validate against the schema of the selected review scope. The default
/// `schema_errors` remains the error-handling contract for callers that do not
/// run a model review.
pub fn schema_errors_for(schema_text: &str, value: &Value) -> Result<Vec<String>> {
    schema_violations(schema_text, value)
}

pub fn dedup_schema_errors(value: &Value) -> Result<Vec<String>> {
    schema_violations(DEDUP_SCHEMA, value)
}

pub fn refutation_schema_errors(value: &Value) -> Result<Vec<String>> {
    schema_violations(REFUTATION_SCHEMA, value)
}

pub fn damage_schema_errors(value: &Value) -> Result<Vec<String>> {
    schema_violations(DAMAGE_SCHEMA, value)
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
                    "{prefix}: {}:{}-{} does not touch the reviewed diff",
                    finding.path, finding.line_start, finding.line_end
                ));
            }
        }
        for (evidence_index, evidence) in finding.evidence.iter().enumerate() {
            let evidence_prefix = format!("{prefix}.evidence[{evidence_index}]");
            evidence_error(source, evidence, &evidence_prefix, &mut errors);
        }
    }
    errors
}

/// Validate one evidence item against the source. An empty error list means the
/// path exists and the quote matches the line it names.
fn evidence_error(
    source: &dyn Source,
    evidence: &Evidence,
    prefix: &str,
    errors: &mut Vec<String>,
) {
    if evidence.line == 0 {
        errors.push(format!("{prefix}: line must be >= 1"));
        return;
    }
    if evidence.quote.is_empty() {
        errors.push(format!("{prefix}: quote must not be empty"));
    }
    let lines = match read_lines(source, &evidence.path) {
        Ok(lines) => lines,
        Err(reason) => {
            errors.push(format!("{prefix}: file {:?} {reason}", evidence.path));
            return;
        }
    };
    let Some(actual) = lines.get(evidence.line - 1) else {
        errors.push(format!(
            "{prefix}: line {} is outside {:?} ({} lines)",
            evidence.line,
            evidence.path,
            lines.len()
        ));
        return;
    };
    if !quote_matches(actual, &evidence.quote) {
        errors.push(format!(
            "{prefix}: quote does not match {}:{}; the source line is {:?}, the submitted quote is {:?}",
            evidence.path, evidence.line, actual, evidence.quote
        ));
    }
}

/// Validate a list of evidence items against the source. Used by the refutation
/// verdict, whose claim stands or falls with the lines it quotes.
pub fn evidence_errors(source: &dyn Source, evidence: &[Evidence]) -> Vec<String> {
    let mut errors = Vec::new();
    for (index, item) in evidence.iter().enumerate() {
        let prefix = format!("evidence[{index}]");
        evidence_error(source, item, &prefix, &mut errors);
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

/// The lines of a source file, or why there are none: absent, unreadable (with
/// the cause) and not UTF-8 are three different things to fix.
fn read_lines(source: &dyn Source, path: &str) -> Result<Vec<String>, String> {
    let bytes = match source.read(path) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return Err("does not exist or is not a regular file".into()),
        Err(error) => return Err(format!("is unreadable: {error:#}")),
    };
    let text = String::from_utf8(bytes).map_err(|_| "is not valid UTF-8".to_string())?;
    Ok(text.lines().map(ToOwned::to_owned).collect())
}

/// Does a submitted quote point at the real source line?
///
/// The check stays strict about content: the quote must be the line, not a
/// paraphrase of it. It is tolerant about three presentation differences that
/// models reliably produce without lying about the code, each of which was
/// observed to kill a whole review run:
///
/// * Rust/JSON unicode escapes: a model writes `\u{2014}` where the file holds
///   the character itself, or `\u2014` where the file holds the escape.
/// * one trailing `,` or `;` appended to an otherwise exact line.
/// * surrounding whitespace, which both sides were already trimmed of.
fn quote_matches(actual: &str, submitted: &str) -> bool {
    let actual = normalise_quote(actual);
    let submitted = normalise_quote(submitted);
    if actual == submitted {
        return true;
    }
    // A trailing `,`/`;` is the model's or the file's line terminator, and a
    // separator written as the other one is a transcription slip. Dropping at
    // most one separator from each side keeps the comparison about content:
    // a different line still differs in more than its last character.
    let strip = |text: &str| {
        let trimmed = text.trim_end();
        if trimmed.ends_with([';', ',']) {
            trimmed[..trimmed.len() - 1].trim_end().to_owned()
        } else {
            trimmed.to_owned()
        }
    };
    strip(&actual) == strip(&submitted)
}

/// Trim whitespace and resolve `\u{...}` / `\uXXXX` escapes on both sides, so
/// an escape is compared against the character it denotes.
fn normalise_quote(text: &str) -> String {
    unescape_rust_unicode(text.trim())
}

fn unescape_rust_unicode(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(index) = rest.find("\\u") {
        out.push_str(&rest[..index]);
        let after = &rest[index + 2..];
        // How many characters the escape occupies, counting the `\u` prefix.
        let parsed = if let Some(inner) = after.strip_prefix('{') {
            inner.find('}').and_then(|end| {
                u32::from_str_radix(&inner[..end], 16)
                    .ok()
                    .and_then(char::from_u32)
                    .map(|character| (character, index + 2 + end + 2))
            })
        } else {
            after
                .get(..4)
                .filter(|digits| digits.chars().all(|c| c.is_ascii_hexdigit()))
                .and_then(|digits| {
                    u32::from_str_radix(digits, 16)
                        .ok()
                        .and_then(char::from_u32)
                        .map(|character| (character, index + 2 + 4))
                })
        };
        match parsed {
            Some((character, next)) => {
                out.push(character);
                rest = &rest[next..];
            }
            None => {
                out.push_str("\\u");
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

#[derive(Debug, Clone, Default)]
pub struct DiffScope {
    ranges: Vec<(String, usize, usize)>,
}

impl DiffScope {
    /// A scope from explicit ranges. The block scanner uses this to make one
    /// piece of a large file the reportable scope of its turn.
    pub fn from_ranges(ranges: Vec<(String, usize, usize)>) -> Self {
        Self { ranges }
    }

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
    read_input_for(path, FINDING_SCHEMA)
}

pub fn read_input_for(path: &Path, schema_text: &str) -> Result<ReviewInput> {
    let text = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    let value: Value =
        serde_json::from_str(&text).with_context(|| format!("parse {} as JSON", path.display()))?;
    let errors = schema_errors_for(schema_text, &value)?;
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

    #[test]
    fn quote_matching_tolerates_escapes_and_a_trailing_separator() {
        // Exact match, with and without surrounding whitespace.
        assert!(quote_matches("    let x = 1;", "let x = 1;"));
        assert!(quote_matches("    let x = 1;", "    let x = 1;    "));
        // One appended separator is a transcription slip, not another line.
        assert!(quote_matches(
            "        .expect(\"build http client\")",
            "        .expect(\"build http client\");"
        ));
        // A Rust escape stands for the character in the file, and vice versa.
        assert!(quote_matches(
            "            \"exit \\u{2014} crash\",",
            "            \"exit — crash\","
        ));
        assert!(quote_matches(
            "            \"exit \\u{2014} crash\",",
            "            \"exit \\u{2014} crash\","
        ));
        assert!(quote_matches("\"a\\u2014b\"", "\"a—b\""));
    }

    #[test]
    fn quote_matching_still_rejects_a_different_line() {
        assert!(!quote_matches(
            "            let state = if busy {",
            "                \"busy (a call is in progress)\""
        ));
        // Rewording, extra text and a changed separator are all rejected.
        assert!(!quote_matches("let x = 1;", "let x = 2;"));
        assert!(!quote_matches("let x = 1;", "let x = 1;;"));
        assert!(!quote_matches("let x = 1;", "x = 1;"));
    }

    #[test]
    fn unicode_escapes_resolve_to_the_character_they_denote() {
        assert_eq!(unescape_rust_unicode("a\\u{2014}b"), "a—b");
        assert_eq!(unescape_rust_unicode("a\\u2014b"), "a—b");
        // An incomplete escape is left untouched rather than dropped.
        assert_eq!(unescape_rust_unicode("a\\u12"), "a\\u12");
    }

    /// The four submission errors that killed reviews in a real Ergo
    /// experiment. All four are presentation slips and must now validate.
    #[test]
    fn the_observed_real_world_slips_validate() {
        // src/telegram.rs:131 — a `;` written as `,`.
        assert!(quote_matches(
            "        let (stream, _) = listener.accept().await.map_err(|e| e.to_string())?;",
            "        let (stream, _) = listener.accept().await.map_err(|e| e.to_string())?,"
        ));
        // src/telegram.rs:1971 — `\u{2014}` written as the character itself.
        assert!(quote_matches(
            "            \"\\nPrevious run: unexpected exit (no shutdown marker) \\u{2014} crash or kill.\",",
            "            \"\\nPrevious run: unexpected exit (no shutdown marker) — crash or kill.\","
        ));
        // src/tools/web.rs:66 — a `;` appended that the file does not have.
        assert!(quote_matches(
            "        .expect(\"build http client\")",
            "        .expect(\"build http client\");"
        ));
        // src/tools/mcp.rs:1870 — wrong line: still rejected, it is not a slip.
        assert!(!quote_matches(
            "            let state = if busy {",
            "                \"busy (a call is in progress)\""
        ));
    }
}
