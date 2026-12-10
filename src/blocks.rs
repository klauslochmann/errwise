//! Tier 1: the language-independent block scanner.
//!
//! A file larger than a unit's budget has to be reviewed in pieces, and a piece
//! must not end in the middle of a function. This module cuts a file at its
//! **block boundaries** — between sibling statements or items — without knowing
//! the language. See `docs/Legacy/repo-units.md`.
//!
//! It uses two signals that hold in most languages:
//!
//! - **bracket nesting** of `()`, `[]` and `{}`, with strings and comments
//!   skipped so a brace in a literal does not count; and
//! - **indentation**, which is what carries the structure in languages that have
//!   no braces.
//!
//! The rule is one rule, applied recursively: inside a range, a boundary is a
//! line that sits at the range's outermost bracket depth *and* its outermost
//! indentation, and that does not merely close something. A line that is deeper
//! in either signal still belongs to the block around it, so a function body is
//! one block in Rust and in Python alike.
//!
//! The scanner is a heuristic and its cuts are provisional; the one thing it
//! guarantees is that the ranges **tile the file exactly** — every line in
//! exactly one range — so a piece can never be lost by a bad guess about the
//! language. Where it finds no boundary it falls back to splitting by lines,
//! which is coarse but still bounded.

/// One block of a file, as 1-based inclusive line numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Block {
    pub start: usize,
    pub end: usize,
}

/// What one line tells the scanner.
struct Line {
    /// Brackets open at the line's first character.
    depth: usize,
    /// Leading whitespace characters.
    indent: usize,
    /// Only whitespace on the line.
    blank: bool,
    /// The first non-whitespace character closes something (`}`, `)` or `]`).
    closer: bool,
}

/// The lines of `text`, each with the structure the scanner reads.
fn lines(text: &str) -> Vec<Line> {
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut in_block_comment = false;

    for raw in text.lines() {
        let mut indent = 0usize;
        let mut first: Option<char> = None;
        for character in raw.chars() {
            if character.is_whitespace() {
                indent += 1;
            } else {
                first = Some(character);
                break;
            }
        }
        let closer = matches!(first, Some('}') | Some(')') | Some(']'));
        let blank = first.is_none();
        let start_depth = depth;

        let characters: Vec<char> = raw.chars().collect();
        let mut index = 0usize;
        let mut at_start = true;
        while index < characters.len() {
            if in_block_comment {
                if characters[index] == '*' && characters.get(index + 1) == Some(&'/') {
                    in_block_comment = false;
                    index += 2;
                } else {
                    index += 1;
                }
                at_start = false;
                continue;
            }
            let character = characters[index];
            if at_start && character.is_whitespace() {
                index += 1;
                continue;
            }
            // `#` opens a line comment only at the start of a line. A hash in
            // the middle is a Rust attribute (`#[...]`) or an operator, and
            // treating the rest of the line as a comment there would lose
            // brackets.
            if at_start && character == '#' {
                break;
            }
            at_start = false;
            if character == '/' {
                match characters.get(index + 1) {
                    Some('/') => break,
                    Some('*') => {
                        in_block_comment = true;
                        index += 2;
                        continue;
                    }
                    _ => {}
                }
            }
            if character == '"' || character == '\'' || character == '`' {
                let next = skip_string(&characters, index);
                if next > index {
                    index = next;
                    continue;
                }
            }
            match character {
                '{' | '[' | '(' => depth += 1,
                '}' | ']' | ')' => depth = depth.saturating_sub(1),
                _ => {}
            }
            index += 1;
        }

        out.push(Line {
            depth: start_depth,
            indent,
            blank,
            closer,
        });
    }
    out
}

/// The index just past the string that starts at `from`, or `from` when what is
/// there is not a string after all.
///
/// The `'` case is the delicate one: in Rust it is also a lifetime marker
/// (`&'a str`), so a lone `'` before a single identifier is only a literal when a
/// closing `'` follows close by.
fn skip_string(characters: &[char], from: usize) -> usize {
    let quote = characters[from];
    if quote == '\'' {
        let mut look = from + 1;
        let mut closed = None;
        while look < characters.len() && look <= from + 8 {
            if characters[look] == '\'' {
                closed = Some(look);
                break;
            }
            if characters[look].is_whitespace() {
                break;
            }
            look += 1;
        }
        let Some(closed) = closed else {
            return from;
        };
        return closed + 1;
    }

    // A triple quote is one string, and it is what carries braces in a Python
    // docstring.
    let triple =
        characters.get(from + 1) == Some(&quote) && characters.get(from + 2) == Some(&quote);
    let mut index = from + if triple { 3 } else { 1 };
    while index < characters.len() {
        if characters[index] == '\\' {
            index += 2;
            continue;
        }
        if characters[index] == quote {
            if triple {
                if characters.get(index + 1) == Some(&quote)
                    && characters.get(index + 2) == Some(&quote)
                {
                    return index + 3;
                }
                index += 1;
                continue;
            }
            return index + 1;
        }
        index += 1;
    }
    characters.len()
}

/// The outermost lines inside a range: where one sibling ends and the next
/// begins. The returned ranges are contiguous and cover `start..=end`.
fn subranges(info: &[Line], start: usize, end: usize) -> Vec<(usize, usize)> {
    let mut min_depth = usize::MAX;
    let mut min_indent = usize::MAX;
    for line in info.iter().take(end).skip(start) {
        if line.blank || line.closer {
            continue;
        }
        if line.depth < min_depth {
            min_depth = line.depth;
            min_indent = line.indent;
        } else if line.depth == min_depth && line.indent < min_indent {
            min_indent = line.indent;
        }
    }
    if min_depth == usize::MAX {
        return vec![(start, end)];
    }

    let mut bounds = vec![start];
    for (offset, line) in info.iter().enumerate().take(end).skip(start) {
        if line.blank || line.closer {
            continue;
        }
        if line.depth == min_depth && line.indent == min_indent {
            bounds.push(offset + 1);
        }
    }

    let mut out = Vec::new();
    for (position, begin) in bounds.iter().enumerate() {
        let stop = bounds.get(position + 1).map(|next| next - 1).unwrap_or(end);
        if *begin <= stop {
            out.push((*begin, stop));
        }
    }
    out
}

/// The blocks of a file, top level first: the ranges between one sibling and the
/// next. They tile the file exactly.
pub fn scan(text: &str) -> Vec<Block> {
    let info = lines(text);
    if info.is_empty() {
        return Vec::new();
    }
    subranges(&info, 1, info.len())
        .into_iter()
        .map(|(start, end)| Block { start, end })
        .collect()
}

/// Line ranges no larger than `budget_bytes`, cut at block boundaries where the
/// budget allows and by lines where it does not. The ranges tile the file
/// exactly, so nothing is dropped.
pub fn split(text: &str, budget_bytes: usize) -> Vec<(usize, usize)> {
    let info = lines(text);
    if info.is_empty() {
        return Vec::new();
    }
    // Byte size of a line range, as a prefix sum: `size(s, e) = offsets[e] - offsets[s - 1]`.
    let mut offsets = Vec::with_capacity(info.len() + 1);
    offsets.push(0usize);
    for line in text.lines() {
        let last = *offsets.last().expect("seeded");
        offsets.push(last + line.len() + 1);
    }
    let budget = budget_bytes.max(1);
    let ranges = refine(&info, &offsets, 1, info.len(), budget, 0);
    debug_assert!(
        ranges_tile(&ranges, info.len()),
        "the ranges must tile the file"
    );
    ranges
}

/// Cut a range to the budget, recursing into its inner boundaries when one
/// boundary level is not enough and falling back to lines when there is none.
fn refine(
    info: &[Line],
    offsets: &[usize],
    start: usize,
    end: usize,
    budget: usize,
    level: usize,
) -> Vec<(usize, usize)> {
    if size(offsets, start, end) <= budget {
        return vec![(start, end)];
    }
    if level > 8 {
        return by_lines(offsets, start, end, budget);
    }
    let parts = subranges(info, start, end);
    if parts.len() <= 1 {
        return by_lines(offsets, start, end, budget);
    }

    let mut out = Vec::new();
    let mut group: Option<(usize, usize)> = None;
    for (part_start, part_end) in parts {
        match group {
            Some((group_start, _)) if size(offsets, group_start, part_end) <= budget => {
                group = Some((group_start, part_end));
            }
            Some((group_start, group_end)) => {
                out.extend(finish(info, offsets, group_start, group_end, budget, level));
                group = Some((part_start, part_end));
            }
            None => group = Some((part_start, part_end)),
        }
    }
    if let Some((group_start, group_end)) = group {
        out.extend(finish(info, offsets, group_start, group_end, budget, level));
    }
    out
}

/// Emit a group: whole when it fits, deeper when it does not.
fn finish(
    info: &[Line],
    offsets: &[usize],
    start: usize,
    end: usize,
    budget: usize,
    level: usize,
) -> Vec<(usize, usize)> {
    if size(offsets, start, end) <= budget {
        vec![(start, end)]
    } else {
        refine(info, offsets, start, end, budget, level + 1)
    }
}

/// The last resort: chunks of whole lines, at least one line each, so a range
/// that has no boundary inside it is still bounded.
fn by_lines(offsets: &[usize], start: usize, end: usize, budget: usize) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut begin = start;
    for line in start..=end {
        if line > begin && size(offsets, begin, line) > budget {
            out.push((begin, line - 1));
            begin = line;
        }
    }
    out.push((begin, end));
    out
}

fn size(offsets: &[usize], start: usize, end: usize) -> usize {
    offsets[end] - offsets[start - 1]
}

fn ranges_tile(ranges: &[(usize, usize)], lines: usize) -> bool {
    let mut expected = 1usize;
    for (start, end) in ranges {
        if *start != expected || end < start {
            return false;
        }
        expected = end + 1;
    }
    expected == lines + 1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ranges_of(text: &str, budget: usize) -> Vec<(usize, usize)> {
        let ranges = split(text, budget);
        assert!(
            ranges_tile(&ranges, text.lines().count()),
            "ranges do not tile {text:?}: {ranges:?}"
        );
        ranges
    }

    #[test]
    fn a_brace_function_body_is_one_block() {
        let text = "fn a() {\n    let x = 1;\n}\n\nfn b() {\n    let y = 2;\n}\n";
        let blocks = scan(text);
        assert_eq!(
            blocks,
            vec![Block { start: 1, end: 4 }, Block { start: 5, end: 7 }]
        );
    }

    #[test]
    fn an_indented_function_body_is_one_block() {
        let text = "def a():\n    x = 1\n    return x\n\ndef b():\n    return 2\n";
        let blocks = scan(text);
        assert_eq!(
            blocks,
            vec![Block { start: 1, end: 4 }, Block { start: 5, end: 6 }]
        );
    }

    #[test]
    fn braces_in_strings_and_comments_do_not_count() {
        let text = "fn a() {\n    let s = \"}\";\n    // }\n    /* }\n       } */\n    let t = '}';\n}\nfn b() {}\n";
        let blocks = scan(text);
        assert_eq!(
            blocks,
            vec![Block { start: 1, end: 7 }, Block { start: 8, end: 8 }]
        );
    }

    #[test]
    fn a_triple_quoted_docstring_does_not_end_a_block() {
        let text =
            "def a():\n    \"\"\"Doc.\n\n    }\"\"\"\n    return 1\ndef b():\n    return 2\n";
        let blocks = scan(text);
        assert_eq!(blocks[0].start, 1);
        assert_eq!(blocks[1].start, 6);
    }

    #[test]
    fn a_rust_lifetime_is_not_a_char_literal() {
        // `&'a str` must not be read as a string, which would swallow the brace.
        let text = "fn a<'a>(x: &'a str) -> &'a str {\n    x\n}\nfn b() {}\n";
        let blocks = scan(text);
        assert_eq!(
            blocks,
            vec![Block { start: 1, end: 3 }, Block { start: 4, end: 4 }]
        );
    }

    #[test]
    fn a_hash_attribute_keeps_its_brackets() {
        // `#[cfg(...)]` is not a comment, and its brackets are balanced.
        let text = "#[derive(Debug)]\nstruct A;\n\n#[cfg(test)]\nmod t {}\n";
        let blocks = scan(text);
        assert_eq!(blocks.len(), 4);
    }

    #[test]
    fn the_ranges_always_tile_the_file() {
        let text = "fn a() {\n    let x = vec![1, 2];\n}\nfn b() {\n}\n";
        for budget in [1, 5, 20, 1000] {
            ranges_of(text, budget);
        }
    }

    #[test]
    fn an_empty_file_has_no_ranges() {
        assert!(split("", 100).is_empty());
        assert!(scan("").is_empty());
    }

    #[test]
    fn a_file_that_fits_is_one_range() {
        let text = "a\nb\nc\n";
        assert_eq!(split(text, 1000), vec![(1, 3)]);
    }

    #[test]
    fn a_large_file_is_cut_at_block_boundaries() {
        // Three sibling functions, each smaller than the budget, so the cuts
        // fall between them rather than through them.
        let one = "fn a() {\n    let x = 1;\n    let y = 2;\n}\n";
        let text = format!("{one}{one}{one}").replace("fn a", "fn f");
        let ranges = ranges_of(&text, 60);
        assert!(ranges.len() > 1);
        // No range starts inside a body: every start is a `fn` line or follows one.
        for (start, _) in &ranges {
            let line = text.lines().nth(start - 1).unwrap();
            assert!(text.lines().count() >= *start);
            assert!(!line.starts_with("    ") || *start == 1 || line.trim().is_empty());
        }
    }

    #[test]
    fn a_single_giant_statement_is_still_bounded_by_lines() {
        // One line is over the budget and there is no boundary inside it, so the
        // only way to bound it is by lines.
        let text = "fn a() {\n    let x = 1;\n    let y = 2;\n    let z = 3;\n}\n";
        let ranges = ranges_of(text, 10);
        assert!(ranges.len() > 1);
    }
}
