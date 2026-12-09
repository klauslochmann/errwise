//! The read-only inspection tools errwise still owns.
//!
//! The review runs on Thegan's `read` and `grep` now (see `review/agent.rs`);
//! the refutation pass still drives its own rounds and calls these. Everything
//! here is read-only and bounded: the path must be one of the unit's files or
//! one of the run's selected files, the range is clamped to the file, and the
//! answer is capped.

use serde_json::{json, Value};

use crate::providers::LIST_FILES_TOOL_NAME;
use crate::source::Source;

use super::Unit;

/// Largest line range one `read_file` may return.
const MAX_READ_LINES: usize = 400;
/// Largest byte count one `read_file` may return.
const MAX_READ_BYTES: usize = 32 * 1024;
/// Largest number of paths one `list_files` may return.
const MAX_LIST_PATHS: usize = 200;
/// Largest number of matching lines one `search` may return.
const MAX_SEARCH_HITS: usize = 200;


/// Append the model's tool call and the tool's answer to the conversation.
///
/// The assistant turn is replayed from the raw call so a strict provider sees a
/// well-formed tool-call history; the tool message carries the truncated result.
pub(super) fn push_tool_result(
    messages: &mut Vec<Value>,
    name: &str,
    arguments: &str,
    result: &str,
) {
    messages.push(json!({
        "role": "assistant",
        "content": null,
        "tool_calls": [{
            "id": format!("call_{}", messages.len()),
            "type": "function",
            "function": {"name": name, "arguments": arguments}
        }]
    }));
    messages.push(json!({
        "role": "tool",
        "tool_call_id": format!("call_{}", messages.len() - 1),
        "name": name,
        "content": truncate(result)
    }));
}


/// Read a line range of a file of this unit, or of a file of the review as
/// caller context.
///
/// Three things are enforced here rather than trusted: the path must be one of
/// the unit's files or one of the run's selected files, the range is clamped to
/// the file, and the answer is capped. A read outside the unit is marked in the
/// result, so the model can see that the lines it is looking at are not lines it
/// may report on.
pub(super) fn read_file(
    unit: &Unit,
    source: &dyn Source,
    arguments: &Value,
    read_bytes: &mut usize,
    context_bytes: &mut usize,
) -> std::result::Result<String, String> {
    let path = arguments
        .get("path")
        .and_then(Value::as_str)
        .ok_or_else(|| "read_file requires a string path".to_string())?;
    let in_unit = unit.files.iter().any(|file| file == path);
    if !in_unit && !unit.context.iter().any(|file| file == path) {
        // The model can recover from this in exactly two ways, so the message
        // names both: read a file of the unit, or use the repository scope when
        // what it is looking for is a caller that lives elsewhere.
        return Err(format!(
            "{path} is neither part of this unit nor a file of this review; files of this unit: {}. Use search with scope \"repo\" to find the callers of a file of this unit",
            unit.files.join(", ")
        ));
    }
    let start = arguments
        .get("line_start")
        .and_then(Value::as_u64)
        .ok_or_else(|| "read_file requires an integer line_start".to_string())?
        as usize;
    let end = arguments
        .get("line_end")
        .and_then(Value::as_u64)
        .ok_or_else(|| "read_file requires an integer line_end".to_string())?
        as usize;
    if start == 0 || end < start {
        return Err(format!("invalid range {start}-{end}"));
    }
    let bytes = source
        .read(path)
        .map_err(|error| format!("cannot read {path}: {error:#}"))?
        .ok_or_else(|| format!("{path} is not a readable source file"))?;
    if bytes.contains(&0) {
        return Err(format!("{path} is a binary file"));
    }
    let text = String::from_utf8(bytes).map_err(|_| format!("{path} is not UTF-8"))?;
    let lines: Vec<&str> = text.lines().collect();
    let end = end.min(lines.len());
    if start > end {
        return Err(format!(
            "range starts at {start} but {path} has only {} line(s)",
            lines.len()
        ));
    }
    let end = end.min(start + MAX_READ_LINES - 1);
    // The header keeps its shape for a read inside the unit, because
    // `count_new_lines` and the archived traces parse it. A read outside the
    // unit gets a marker instead: it is not progress inside the unit, and the
    // model has to see at a glance that these lines are not reportable.
    let mut out = if in_unit {
        format!("--- {path} lines {start}-{end} ---\n")
    } else {
        format!("--- (context) {path} lines {start}-{end} ---\n")
    };
    for line in start..=end {
        out.push_str(&format!("{line:6}\t{}\n", lines[line - 1]));
    }
    if !in_unit {
        out.push_str("(caller context, outside the reviewed unit: read for the decision, never report on these lines)\n");
    }
    if out.len() > MAX_READ_BYTES {
        truncate_to(&mut out, MAX_READ_BYTES);
        out.push_str("\n[truncated by the read budget]\n");
    }
    if in_unit {
        *read_bytes += out.len();
    } else {
        *context_bytes += out.len();
    }
    Ok(out)
}


/// List the unit's own files matching a glob. Never the repository: a unit is
/// the entire scope of a review.
pub(super) fn list_files(unit: &Unit, arguments: &Value) -> std::result::Result<String, String> {
    let pattern = arguments
        .get("pattern")
        .and_then(Value::as_str)
        .ok_or_else(|| "list_files requires a string pattern".to_string())?;
    let limit = arguments
        .get("limit")
        .and_then(Value::as_u64)
        .ok_or_else(|| "list_files requires an integer limit".to_string())?
        as usize;
    let glob =
        globset::Glob::new(pattern).map_err(|error| format!("invalid glob {pattern}: {error}"))?;
    let matcher = glob.compile_matcher();
    let matches: Vec<&String> = unit
        .files
        .iter()
        .filter(|file| matcher.is_match(file.as_str()))
        .take(limit.min(MAX_LIST_PATHS))
        .collect();
    if matches.is_empty() {
        return Ok(format!(
            "no file of this unit matches {pattern}; unit files: {}",
            unit.files.join(", ")
        ));
    }
    Ok(matches
        .iter()
        .map(|file| file.as_str())
        .collect::<Vec<_>>()
        .join("\n"))
}


/// Search for a literal substring and return the matching lines with their
/// numbers.
///
/// `scope: "unit"` (the default) searches the unit's own files; `scope: "repo"`
/// searches every file the run selected, which is how the model finds the callers
/// of a function and the sites that handle the error it returns. The repository
/// scope is still a bounded scope: the selected set, after `--include` and
/// `--exclude`.
///
/// A plain substring, not a regex: a regex would need a more forgiving schema
/// and invites a model to search for the defect it expects rather than the
/// construct in the code. The result is capped like a read, and counts against
/// the read budget of whichever scope it searched.
pub(super) fn search(
    unit: &Unit,
    source: &dyn Source,
    arguments: &Value,
    read_bytes: &mut usize,
    context_bytes: &mut usize,
) -> std::result::Result<String, String> {
    let pattern = arguments
        .get("pattern")
        .and_then(Value::as_str)
        .ok_or_else(|| "search requires a string pattern".to_string())?;
    if pattern.trim().is_empty() {
        return Err("search requires a non-empty pattern".to_string());
    }
    let repo_scope = match arguments.get("scope").and_then(Value::as_str) {
        None | Some("unit") => false,
        Some("repo") => true,
        Some(other) => {
            return Err(format!(
                "search scope must be \"unit\" or \"repo\", not {other:?}"
            ))
        }
    };
    let scope_files: Vec<&String> = if repo_scope {
        unit.context.iter().collect()
    } else {
        unit.files.iter().collect()
    };
    // `limit` and `path_glob` are required *keys* under a strict tool schema,
    // and an optional argument is spelled as an explicit null there. Both null
    // and an absent key mean "use the default", so a model that omits one out
    // of habit is served the same answer.
    let limit = arguments
        .get("limit")
        .and_then(Value::as_u64)
        .map(|value| value as usize)
        .unwrap_or(MAX_SEARCH_HITS);
    let paths: Vec<&String> = match arguments.get("path_glob").and_then(Value::as_str) {
        None => scope_files,
        Some(glob) => {
            let glob = globset::Glob::new(glob)
                .map_err(|error| format!("invalid path_glob {glob}: {error}"))?;
            let matcher = glob.compile_matcher();
            scope_files
                .into_iter()
                .filter(|file| matcher.is_match(file.as_str()))
                .collect()
        }
    };
    let mut hits: Vec<String> = Vec::new();
    let mut total = 0usize;
    for path in paths {
        let Some(bytes) = source
            .read(path)
            .map_err(|error| format!("cannot read {path}: {error:#}"))?
        else {
            continue;
        };
        if bytes.contains(&0) {
            continue;
        }
        let Ok(text) = String::from_utf8(bytes) else {
            continue;
        };
        for (index, line) in text.lines().enumerate() {
            if !line.contains(pattern) {
                continue;
            }
            total += 1;
            if hits.len() < limit.min(MAX_SEARCH_HITS) {
                hits.push(format!("{}:{}: {}", path, index + 1, line));
            }
        }
    }
    if total == 0 {
        // A miss on a pattern that carries regex syntax is usually the model
        // writing `a|b` or `.*`, not a missing symbol. The terse "try a
        // different spelling" hides that, so name it: the search is literal,
        // and one search per name is the fix.
        let hint = if looks_like_regex(pattern) {
            "; note that search is a literal substring, not a regex, so `|`, `.*` and `\\d` match those characters \u{2014} to look for any of several names, issue one search per name"
        } else {
            ""
        };
        return Ok(if repo_scope {
            format!(
                "no line of this review contains {pattern:?}{hint}; try a different spelling, or scope \"unit\" for the files of this unit alone"
            )
        } else {
            format!(
                "no line of this unit contains {pattern:?}{hint}; search the unit's files with {LIST_FILES_TOOL_NAME} if you are unsure of the name, or scope \"repo\" to search the whole review"
            )
        });
    }
    let mut out = hits.join("\n");
    if total > hits.len() {
        out.push_str(&format!(
            "\n[{} of {total} match(es) shown; narrow the pattern or add path_glob]",
            hits.len()
        ));
    }
    if out.len() > MAX_READ_BYTES {
        truncate_to(&mut out, MAX_READ_BYTES);
        out.push_str("\n[truncated by the read budget]\n");
    }
    if repo_scope {
        *context_bytes += out.len();
    } else {
        *read_bytes += out.len();
    }
    Ok(out)
}


/// Does this pattern look like the model wrote regex syntax?
///
/// The search is a literal substring match, so `a|b` looks for those three
/// characters, not for `a` or `b`. The signals here are the ones a model uses
/// when it means a regex and a literal search almost never contains: `|` as an
/// alternation, `.*`/`.+` as wildcards, and a backslash escape. Anything else
/// stays literal — `(` and `[` are ordinary code characters and are not treated
/// as regex syntax.
fn looks_like_regex(pattern: &str) -> bool {
    pattern.contains('|')
        || pattern.contains(".*")
        || pattern.contains(".+")
        || pattern.contains('\\')
}


/// Shorten `text` in place to at most `max` bytes, never splitting a character.
///
/// `String::truncate` panics when the index is not a UTF-8 character boundary, so
/// a valid source line whose multibyte character crosses the cutoff would end
/// the whole review. The cut is moved back to the nearest boundary instead.
fn truncate_to(text: &mut String, max: usize) {
    let mut cut = max.min(text.len());
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    text.truncate(cut);
}


fn truncate(text: &str) -> String {
    if text.len() <= MAX_READ_BYTES {
        return text.to_string();
    }
    let mut cut = text.to_string();
    truncate_to(&mut cut, MAX_READ_BYTES);
    format!("{cut}\n[truncated]\n")
}
