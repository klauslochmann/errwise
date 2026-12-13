//! Which file of a selection imports which: a heuristic for the unit planner.
//!
//! The planner sees paths and sizes, not contents, and a name alone says little
//! about what belongs together. This module reads the import lines and resolves
//! them to files of the same selection, so the planner can group by what the
//! code actually uses.
//!
//! It is a heuristic, not a parser. Each language has a few line patterns and a
//! resolution rule; anything else falls to a generic rule that looks for an
//! import-like keyword and matches the names after it against the file names.
//! An edge is only kept when it resolves to exactly one file of the selection:
//! a missing edge costs a hint, a wrong one misleads, so ambiguity drops it.
//! External packages never resolve and never appear.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::OnceLock;

use regex::Regex;

/// Imports resolved to files of the selection: importer → imported.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportGraph {
    files: usize,
    edges: BTreeMap<String, BTreeSet<String>>,
}

/// Files whose edges carry no grouping signal because they touch too much of
/// the selection: a shared constants file, or an entry point that pulls in
/// everything.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Hubs {
    pub imported_by_many: BTreeSet<String>,
    pub importing_many: BTreeSet<String>,
}

impl ImportGraph {
    /// Build the graph of `files` (path, contents). Paths are `/`-separated and
    /// relative to the repository root, as everywhere else in a run.
    pub fn build<'a>(files: impl IntoIterator<Item = (&'a str, &'a [u8])>) -> Self {
        let files: Vec<(&str, &[u8])> = files.into_iter().collect();
        let index = Index::new(files.iter().map(|(path, _)| *path));
        let mut edges: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for (path, bytes) in &files {
            if bytes.iter().take(8192).any(|byte| *byte == 0) {
                continue;
            }
            let text = String::from_utf8_lossy(bytes);
            let targets: BTreeSet<String> = imports_of(&index, path, &text)
                .into_iter()
                .filter(|target| target != path)
                .collect();
            if !targets.is_empty() {
                edges.insert((*path).to_string(), targets);
            }
        }
        Self {
            files: files.len(),
            edges,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.edges.is_empty()
    }

    /// Number of resolved import edges.
    pub fn edge_count(&self) -> usize {
        self.edges.values().map(BTreeSet::len).sum()
    }

    /// What `path` imports, in path order.
    pub fn imports(&self, path: &str) -> Option<&BTreeSet<String>> {
        self.edges.get(path)
    }

    /// A file is a hub when it touches at least a third of the selection, and
    /// at least four files: below that a "hub" is just a small repository.
    pub fn hubs(&self) -> Hubs {
        let threshold = |degree: usize| degree >= 4 && degree * 3 >= self.files;
        let mut incoming: BTreeMap<&str, usize> = BTreeMap::new();
        for targets in self.edges.values() {
            for target in targets {
                *incoming.entry(target).or_default() += 1;
            }
        }
        Hubs {
            imported_by_many: incoming
                .into_iter()
                .filter(|(_, degree)| threshold(*degree))
                .map(|(path, _)| path.to_string())
                .collect(),
            importing_many: self
                .edges
                .iter()
                .filter(|(_, targets)| threshold(targets.len()))
                .map(|(path, _)| path.clone())
                .collect(),
        }
    }
}

/// Lookup tables over the selection.
struct Index {
    paths: BTreeSet<String>,
    /// File name → paths with that name.
    by_name: HashMap<String, Vec<String>>,
    /// Normalized stem (see [`norm`]) → paths, for the generic rule.
    by_stem: HashMap<String, Vec<String>>,
    /// Directory → its Go files, tests excluded.
    go_dirs: BTreeMap<String, Vec<String>>,
}

impl Index {
    fn new<'a>(paths: impl Iterator<Item = &'a str>) -> Self {
        let mut index = Index {
            paths: BTreeSet::new(),
            by_name: HashMap::new(),
            by_stem: HashMap::new(),
            go_dirs: BTreeMap::new(),
        };
        for path in paths {
            let name = file_name(path);
            index.paths.insert(path.to_string());
            index
                .by_name
                .entry(name.to_string())
                .or_default()
                .push(path.to_string());
            index
                .by_stem
                .entry(norm(stem(name)))
                .or_default()
                .push(path.to_string());
            if name.ends_with(".go") && !name.ends_with("_test.go") {
                index
                    .go_dirs
                    .entry(dir(path).to_string())
                    .or_default()
                    .push(path.to_string());
            }
        }
        index
    }

    fn has(&self, path: &str) -> bool {
        self.paths.contains(path)
    }

    fn first(&self, candidates: impl IntoIterator<Item = String>) -> Option<String> {
        candidates.into_iter().find(|path| self.has(path))
    }

    /// Paths equal to `suffix` or ending in `/suffix`.
    fn suffix_matches(&self, suffix: &str) -> Vec<String> {
        let suffix = suffix.trim_start_matches("./");
        self.by_name
            .get(file_name(suffix))
            .map(|paths| {
                paths
                    .iter()
                    .filter(|path| {
                        *path == suffix
                            || (path.len() > suffix.len()
                                && path.ends_with(suffix)
                                && path.as_bytes()[path.len() - suffix.len() - 1] == b'/')
                    })
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    fn suffix_unique(&self, suffix: &str) -> Option<String> {
        let mut matches = self.suffix_matches(suffix);
        (matches.len() == 1).then(|| matches.remove(0))
    }
}

fn imports_of(index: &Index, path: &str, text: &str) -> Vec<String> {
    let ext = extension(path);
    match ext {
        "js" | "mjs" | "cjs" | "jsx" | "ts" | "mts" | "cts" | "tsx" | "vue" | "svelte" => {
            javascript(index, path, text)
        }
        "py" | "pyi" => python(index, path, text),
        "rs" => rust(index, path, text),
        "go" => go(index, path, text),
        "java" | "kt" | "kts" | "scala" | "groovy" => jvm(index, text),
        "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx" | "m" | "mm" => {
            c_family(index, path, text)
        }
        // Documents and data import nothing; prose would only feed the generic
        // rule false keywords.
        "md" | "markdown" | "txt" | "rst" | "adoc" | "json" | "jsonc" | "yaml" | "yml" | "toml"
        | "lock" | "csv" | "tsv" | "svg" | "xml" | "html" | "htm" | "css" | "scss" | "ini"
        | "cfg" | "conf" | "env" | "sum" | "mod" => Vec::new(),
        _ => generic(index, path, text),
    }
}

fn regex(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).expect("a valid built-in pattern"))
}

// ---------------------------------------------------------------- JS / TS

const JS_EXTENSIONS: &[&str] = &[
    ".js", ".mjs", ".cjs", ".jsx", ".ts", ".mts", ".cts", ".tsx", ".vue", ".svelte",
];

fn javascript(index: &Index, path: &str, text: &str) -> Vec<String> {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    let pattern = regex(
        &PATTERN,
        r#"(?m)(?:\brequire\s*\(\s*|\bimport\s*\(\s*|\bfrom\s+|^\s*import\s+)['"]([^'"\n]+)['"]"#,
    );
    let base = dir(path);
    pattern
        .captures_iter(text)
        .filter_map(|captures| {
            let spec = captures.get(1)?.as_str();
            // Only relative specifiers name a file of this repository; the
            // rest are packages.
            if !spec.starts_with("./") && !spec.starts_with("../") {
                return None;
            }
            let target = join_normalized(base, spec)?;
            let mut candidates = vec![target.clone()];
            candidates.extend(JS_EXTENSIONS.iter().map(|ext| format!("{target}{ext}")));
            candidates.extend(
                JS_EXTENSIONS
                    .iter()
                    .map(|ext| format!("{target}/index{ext}")),
            );
            // TypeScript imports `./x.js` for the source `./x.ts`.
            for (written, sources) in [
                (".js", &[".ts", ".tsx"][..]),
                (".mjs", &[".mts"][..]),
                (".cjs", &[".cts"][..]),
            ] {
                if let Some(stripped) = target.strip_suffix(written) {
                    candidates.extend(sources.iter().map(|ext| format!("{stripped}{ext}")));
                }
            }
            index.first(candidates)
        })
        .collect()
}

// ----------------------------------------------------------------- Python

fn python(index: &Index, path: &str, text: &str) -> Vec<String> {
    static FROM: OnceLock<Regex> = OnceLock::new();
    static IMPORT: OnceLock<Regex> = OnceLock::new();
    let from = regex(
        &FROM,
        r"(?m)^\s*from\s+(\.*)([A-Za-z_][\w.]*)?\s+import\s+\(?([^)#\n]*)",
    );
    let import = regex(&IMPORT, r"(?m)^\s*import\s+([^#\n]+)");
    let mut out = Vec::new();
    for captures in from.captures_iter(text) {
        let dots = captures.get(1).map_or(0, |m| m.as_str().len());
        let module: Vec<&str> = captures
            .get(2)
            .map(|m| m.as_str().split('.').filter(|s| !s.is_empty()).collect())
            .unwrap_or_default();
        let names = import_names(captures.get(3).map_or("", |m| m.as_str()));
        if dots > 0 {
            let mut base = dir(path).to_string();
            for _ in 1..dots {
                base = dir(&base).to_string();
            }
            let package = join(&base, &module.join("/"));
            // `from .x import y` may name a submodule `y`, else the module `x`.
            let mut found = false;
            for name in &names {
                if let Some(target) = python_module(index, &join(&package, name)) {
                    out.push(target);
                    found = true;
                }
            }
            if !found && !module.is_empty() {
                out.extend(python_module(index, &package));
            }
        } else if !module.is_empty() {
            let mut found = false;
            for name in &names {
                let mut segments = module.clone();
                segments.push(name);
                if let Some(target) = python_absolute(index, &segments) {
                    out.push(target);
                    found = true;
                }
            }
            if !found {
                out.extend(python_absolute(index, &module));
            }
        }
    }
    for captures in import.captures_iter(text) {
        for item in captures[1].split(',') {
            let module = item.split_whitespace().next().unwrap_or("");
            let segments: Vec<&str> = module.split('.').filter(|s| !s.is_empty()).collect();
            if !segments.is_empty() {
                out.extend(python_absolute(index, &segments));
            }
        }
    }
    out
}

fn import_names(list: &str) -> Vec<&str> {
    list.split(',')
        .filter_map(|item| item.split_whitespace().next())
        .filter(|name| *name != "*" && *name != "(")
        .collect()
}

fn python_module(index: &Index, module: &str) -> Option<String> {
    index.first([
        format!("{module}.py"),
        format!("{module}.pyi"),
        format!("{module}/__init__.py"),
    ])
}

/// An absolute import, from the longest prefix that resolves. The file must sit
/// at an import root: the directory above the match must not itself be a
/// package, or `import json` would resolve to some `pkg/json.py`.
fn python_absolute(index: &Index, segments: &[&str]) -> Option<String> {
    for length in (1..=segments.len()).rev() {
        let module = segments[..length].join("/");
        for candidate in [
            format!("{module}.py"),
            format!("{module}.pyi"),
            format!("{module}/__init__.py"),
        ] {
            let rooted: Vec<String> = index
                .suffix_matches(&candidate)
                .into_iter()
                .filter(|found| {
                    let prefix = found[..found.len() - candidate.len()].trim_end_matches('/');
                    prefix.is_empty() || !index.has(&format!("{prefix}/__init__.py"))
                })
                .collect();
            if rooted.len() == 1 {
                return rooted.into_iter().next();
            }
        }
    }
    None
}

// ------------------------------------------------------------------- Rust

fn rust(index: &Index, path: &str, text: &str) -> Vec<String> {
    static MOD: OnceLock<Regex> = OnceLock::new();
    static ANCHOR: OnceLock<Regex> = OnceLock::new();
    let declared = regex(
        &MOD,
        r"(?m)^\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+([A-Za-z_]\w*)\s*;",
    );
    let anchor = regex(
        &ANCHOR,
        r"\b(crate|self|super)\b((?:\s*::\s*super\b)*)\s*::\s*",
    );
    let module_dir = rust_module_dir(path);
    let crate_root = rust_crate_root(index, path);
    let mut out = Vec::new();
    for captures in declared.captures_iter(text) {
        let name = join(&module_dir, &captures[1]);
        out.extend(index.first([format!("{name}.rs"), format!("{name}/mod.rs")]));
    }
    for captures in anchor.captures_iter(text) {
        let base = match &captures[1] {
            "crate" => match &crate_root {
                Some(root) => root.clone(),
                None => continue,
            },
            "self" => module_dir.clone(),
            _ => {
                let ups = 1 + captures[2].matches("super").count();
                let mut base = module_dir.clone();
                for _ in 0..ups {
                    base = dir(&base).to_string();
                }
                base
            }
        };
        let end = captures.get(0).map_or(0, |m| m.end());
        let mut paths = Vec::new();
        rust_tree(text.as_bytes(), &mut { end }, &mut Vec::new(), &mut paths);
        for segments in paths {
            out.extend(rust_resolve(index, &base, &segments, crate_root.as_deref()));
        }
    }
    out
}

/// Where the children of the module in `path` live.
fn rust_module_dir(path: &str) -> String {
    let name = file_name(path);
    if matches!(name, "mod.rs" | "lib.rs" | "main.rs") {
        dir(path).to_string()
    } else {
        join(dir(path), stem(name))
    }
}

/// The nearest directory at or above the file with a `lib.rs` or `main.rs`.
fn rust_crate_root(index: &Index, path: &str) -> Option<String> {
    let mut current = dir(path).to_string();
    loop {
        if index.has(&join(&current, "lib.rs")) || index.has(&join(&current, "main.rs")) {
            return Some(current);
        }
        if current.is_empty() {
            return None;
        }
        current = dir(&current).to_string();
    }
}

/// The longest prefix of `segments` that is a module file below `base`, else
/// the module file of `base` itself (an item defined there).
fn rust_resolve(
    index: &Index,
    base: &str,
    segments: &[String],
    crate_root: Option<&str>,
) -> Option<String> {
    for length in (1..=segments.len()).rev() {
        let module = join(base, &segments[..length].join("/"));
        if let Some(found) = index.first([format!("{module}.rs"), format!("{module}/mod.rs")]) {
            return Some(found);
        }
    }
    // An item of the crate root is no edge: `lib.rs` re-exports everything,
    // so pointing at it says nothing about what belongs together.
    if crate_root == Some(base) || base.is_empty() {
        return None;
    }
    index.first([format!("{base}.rs"), join(base, "mod.rs")])
}

/// Read a `use` tree or a path at `*at`: `a::b`, `a::{b, c::d}`, `{a, b}`.
/// Every leaf path is pushed to `out`, prefixed by `prefix`.
fn rust_tree(text: &[u8], at: &mut usize, prefix: &mut Vec<String>, out: &mut Vec<Vec<String>>) {
    skip_space(text, at);
    if text.get(*at) == Some(&b'{') {
        *at += 1;
        loop {
            skip_space(text, at);
            match text.get(*at) {
                None => return,
                Some(b'}') => {
                    *at += 1;
                    return;
                }
                Some(b',') => {
                    *at += 1;
                    continue;
                }
                _ => {}
            }
            let before = *at;
            rust_tree(text, at, &mut prefix.clone(), out);
            // Whatever follows a leaf (`as x`, a stray token) up to the next
            // item.
            while let Some(byte) = text.get(*at) {
                if *byte == b',' || *byte == b'}' {
                    break;
                }
                *at += 1;
            }
            if *at == before {
                *at += 1;
            }
        }
    }
    let start = *at;
    while text
        .get(*at)
        .is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
    {
        *at += 1;
    }
    if *at == start {
        out.push(prefix.clone());
        return;
    }
    let ident = String::from_utf8_lossy(&text[start..*at]).into_owned();
    if ident == "self" {
        out.push(prefix.clone());
        return;
    }
    prefix.push(ident);
    let mut lookahead = *at;
    skip_space(text, &mut lookahead);
    if text[lookahead..].starts_with(b"::") {
        *at = lookahead + 2;
        rust_tree(text, at, prefix, out);
    } else {
        out.push(prefix.clone());
    }
}

fn skip_space(text: &[u8], at: &mut usize) {
    while text.get(*at).is_some_and(u8::is_ascii_whitespace) {
        *at += 1;
    }
}

// --------------------------------------------------------------------- Go

fn go(index: &Index, path: &str, text: &str) -> Vec<String> {
    static SINGLE: OnceLock<Regex> = OnceLock::new();
    static BLOCK: OnceLock<Regex> = OnceLock::new();
    static QUOTED: OnceLock<Regex> = OnceLock::new();
    let single = regex(&SINGLE, r#"(?m)^\s*import\s+(?:[\w.]+\s+)?"([^"]+)""#);
    let block = regex(&BLOCK, r"(?s)\bimport\s*\((.*?)\)");
    let quoted = regex(&QUOTED, r#""([^"]+)""#);
    let mut specs: Vec<String> = single
        .captures_iter(text)
        .map(|captures| captures[1].to_string())
        .collect();
    for captures in block.captures_iter(text) {
        specs.extend(
            quoted
                .captures_iter(&captures[1])
                .map(|inner| inner[1].to_string()),
        );
    }
    let own = dir(path);
    let mut out = Vec::new();
    for spec in specs {
        // The package directory is the longest directory the import path ends
        // with; the module prefix in front of it is not in the tree.
        let best = index
            .go_dirs
            .keys()
            .filter(|found| !found.is_empty() && found.as_str() != own)
            .filter(|found| spec == **found || spec.ends_with(&format!("/{found}")))
            .max_by_key(|found| found.len());
        if let Some(found) = best {
            out.extend(index.go_dirs[found].iter().cloned());
        }
    }
    out
}

// -------------------------------------------------------- Java and Kotlin

fn jvm(index: &Index, text: &str) -> Vec<String> {
    static IMPORT: OnceLock<Regex> = OnceLock::new();
    let import = regex(
        &IMPORT,
        r"(?m)^\s*import\s+(?:static\s+)?([A-Za-z_][\w.]*?)(\.\*|\.\{([^}]*)\})?\s*;?\s*$",
    );
    let mut out = Vec::new();
    for captures in import.captures_iter(text) {
        let base: Vec<&str> = captures[1].split('.').collect();
        if captures.get(2).is_some_and(|m| m.as_str() == ".*") {
            continue;
        }
        let mut paths: Vec<Vec<&str>> = Vec::new();
        match captures.get(3) {
            Some(group) => {
                for item in group.as_str().split(',') {
                    if let Some(name) = item.split_whitespace().next() {
                        let mut path = base.clone();
                        path.push(name);
                        paths.push(path);
                    }
                }
            }
            None => paths.push(base),
        }
        for path in paths {
            // `import static a.B.m` and nested classes: drop trailing members
            // until a file matches.
            'lengths: for length in (2..=path.len()).rev() {
                let stem = path[..length].join("/");
                for ext in [".java", ".kt", ".scala", ".groovy"] {
                    if let Some(found) = index.suffix_unique(&format!("{stem}{ext}")) {
                        out.push(found);
                        break 'lengths;
                    }
                }
            }
        }
    }
    out
}

// ---------------------------------------------------------------- C, C++

fn c_family(index: &Index, path: &str, text: &str) -> Vec<String> {
    static INCLUDE: OnceLock<Regex> = OnceLock::new();
    let include = regex(&INCLUDE, r#"(?m)^\s*#\s*(?:include|import)\s*"([^"]+)""#);
    include
        .captures_iter(text)
        .filter_map(|captures| {
            let spec = &captures[1];
            join_normalized(dir(path), spec)
                .filter(|target| index.has(target))
                .or_else(|| index.suffix_unique(spec))
        })
        .collect()
}

// ---------------------------------------------------------------- generic

/// Words that start an import in some language: `import` (Haskell, Nim,
/// Dart, Swift), `use` (Perl, PHP), `require` (Ruby, Lua), `open` (OCaml,
/// F#), `uses` (Pascal), `include`/`load`/`source` (shell, Julia, R),
/// `alias` (Elixir), `mod` and `from` as elsewhere.
const KEYWORDS: &[&str] = &[
    "import",
    "include",
    "require",
    "require_relative",
    "use",
    "uses",
    "using",
    "load",
    "source",
    "open",
    "from",
    "mod",
    "alias",
    "imports",
];

/// Words that follow an import keyword without naming anything.
const MODIFIERS: &[&str] = &[
    "qualified",
    "static",
    "type",
    "public",
    "private",
    "pub",
    "all",
    "std",
];

fn generic(index: &Index, path: &str, text: &str) -> Vec<String> {
    static CALL: OnceLock<Regex> = OnceLock::new();
    static TOKEN: OnceLock<Regex> = OnceLock::new();
    let call = regex(
        &CALL,
        r#"\b(?:require|require_relative|include|import|load|source|use|dofile)\s*\(\s*["']([^"']+)["']"#,
    );
    let token = regex(&TOKEN, r#""([^"]+)"|'([^']+)'|([A-Za-z_./\\][\w.:/\\-]*)"#);
    let mut out = Vec::new();
    for line in text.lines() {
        for captures in call.captures_iter(line) {
            out.extend(generic_resolve(index, path, &captures[1]));
        }
        let Some(rest) = import_line_rest(line) else {
            continue;
        };
        // The first name after the keyword, and further names only while
        // they are a comma list: `uses A, B;` but not `from a import b`.
        let mut previous_end: Option<usize> = None;
        for captures in token.captures_iter(rest) {
            let whole = captures.get(0).map_or(0..0, |m| m.range());
            if let Some(end) = previous_end {
                let between = rest[end..whole.start].trim();
                if between != "," {
                    break;
                }
            }
            let name = captures
                .get(1)
                .or_else(|| captures.get(2))
                .or_else(|| captures.get(3))
                .map_or("", |m| m.as_str());
            if previous_end.is_none() && MODIFIERS.contains(&name) {
                continue;
            }
            previous_end = Some(whole.end);
            out.extend(generic_resolve(index, path, name));
        }
    }
    out
}

/// The text after an import keyword that opens the line, or `None`. A sigil may
/// precede the keyword only when it is attached (`#include`, `@import`), so a
/// comment such as `# use the cache` is not an import.
fn import_line_rest(line: &str) -> Option<&str> {
    let trimmed = line.trim_start();
    if let Some(rest) = trimmed.strip_prefix(". ") {
        return Some(rest);
    }
    let body = trimmed
        .strip_prefix(['#', '@', '\\', '%'])
        .unwrap_or(trimmed);
    let word_end = body
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .unwrap_or(body.len());
    let word = &body[..word_end];
    if !KEYWORDS.contains(&word) {
        return None;
    }
    let rest = &body[word_end..];
    let separated = rest.starts_with(|c: char| c.is_whitespace() || matches!(c, '(' | '"' | '\''));
    separated.then(|| rest.trim_start_matches(|c: char| c.is_whitespace() || c == '('))
}

/// A name from an import line: a path relative to the file or to the root, or a
/// module name whose parts match the end of a path (`A.B`, `A::B`, `a/b`,
/// compared without case, `_` or `-`).
fn generic_resolve(index: &Index, from: &str, name: &str) -> Option<String> {
    let name = name.trim_end_matches([';', ',', ')']);
    if name.is_empty() {
        return None;
    }
    let own_ext = extension(from);
    if name.contains('/') || name.contains('.') {
        let mut candidates = Vec::new();
        if let Some(relative) = join_normalized(dir(from), name) {
            if !own_ext.is_empty() {
                candidates.push(format!("{relative}.{own_ext}"));
            }
            candidates.push(relative);
        }
        if let Some(found) = index.first(candidates) {
            return Some(found);
        }
        if name.contains('/') {
            if let Some(found) = index.suffix_unique(name) {
                return Some(found);
            }
        }
    }
    let parts: Vec<String> = name
        .split(['/', '\\', ':', '.'])
        .filter(|part| !part.is_empty())
        .map(norm)
        .collect();
    let last = parts.last()?;
    let hits: Vec<&String> = index
        .by_stem
        .get(last)?
        .iter()
        .filter(|path| path.as_str() != from)
        .filter(|path| {
            let mut components: Vec<String> = path.split('/').map(norm).collect();
            if let Some(file) = components.last_mut() {
                *file = norm(stem(file_name(path)));
            }
            components.ends_with(&parts)
        })
        .collect();
    match hits.as_slice() {
        [one] => Some((*one).clone()),
        _ => {
            let same: Vec<&&String> = hits
                .iter()
                .filter(|path| extension(path) == own_ext)
                .collect();
            (same.len() == 1).then(|| (*same[0]).clone())
        }
    }
}

// ------------------------------------------------------------------ paths

fn dir(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

fn file_name(path: &str) -> &str {
    path.rsplit_once('/').map_or(path, |(_, name)| name)
}

fn stem(name: &str) -> &str {
    match name.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem,
        _ => name,
    }
}

fn extension(path: &str) -> &str {
    let name = file_name(path);
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => ext,
        _ => "",
    }
}

fn join(base: &str, rest: &str) -> String {
    match (base.is_empty(), rest.is_empty()) {
        (true, _) => rest.to_string(),
        (_, true) => base.to_string(),
        _ => format!("{base}/{rest}"),
    }
}

/// `base/rest` with `.` and `..` resolved; `None` when it leaves the root.
fn join_normalized(base: &str, rest: &str) -> Option<String> {
    let mut parts: Vec<&str> = base.split('/').filter(|part| !part.is_empty()).collect();
    for part in rest.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            part => parts.push(part),
        }
    }
    Some(parts.join("/"))
}

/// Lower case without `_` and `-`, so `MyApp`, `my_app` and `my-app` compare
/// equal.
fn norm(text: &str) -> String {
    text.chars()
        .filter(|c| *c != '_' && *c != '-')
        .flat_map(char::to_lowercase)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graph(files: &[(&str, &str)]) -> ImportGraph {
        ImportGraph::build(files.iter().map(|(path, text)| (*path, text.as_bytes())))
    }

    fn imports(graph: &ImportGraph, path: &str) -> Vec<String> {
        graph
            .imports(path)
            .map(|set| set.iter().cloned().collect())
            .unwrap_or_default()
    }

    #[test]
    fn javascript_resolves_relative_requires_and_imports() {
        let g = graph(&[
            (
                "pino.js",
                "const a = require('./lib/proto')\nconst x = require('fs')\n",
            ),
            (
                "lib/proto.js",
                "import { s } from './symbols.js'\nexport * from '../util'\n",
            ),
            ("lib/symbols.js", ""),
            ("util/index.ts", "import './side'\n"),
            ("util/side.ts", ""),
            ("lazy.ts", "const m = await import('./util/side.js')"),
        ]);
        assert_eq!(imports(&g, "pino.js"), ["lib/proto.js"]);
        assert_eq!(
            imports(&g, "lib/proto.js"),
            ["lib/symbols.js", "util/index.ts"]
        );
        assert_eq!(imports(&g, "util/index.ts"), ["util/side.ts"]);
        assert_eq!(imports(&g, "lazy.ts"), ["util/side.ts"]);
    }

    #[test]
    fn python_resolves_relative_and_rooted_imports_only() {
        let g = graph(&[
            ("app/__init__.py", ""),
            (
                "app/main.py",
                "from . import db\nfrom .web.routes import index\nimport app.util\nimport json\n",
            ),
            ("app/db.py", "from app.util import helper\n"),
            ("app/util.py", ""),
            ("app/web/__init__.py", ""),
            ("app/web/routes.py", ""),
            ("app/json.py", ""),
        ]);
        assert_eq!(
            imports(&g, "app/main.py"),
            ["app/db.py", "app/util.py", "app/web/routes.py"]
        );
        // `app/json.py` sits inside a package: `import json` is the stdlib.
        assert_eq!(imports(&g, "app/db.py"), ["app/util.py"]);
    }

    #[test]
    fn rust_resolves_mod_crate_super_and_use_groups() {
        let g = graph(&[
            (
                "src/lib.rs",
                "pub mod review;\nmod usage;\npub const X: i32 = 1;\n",
            ),
            (
                "src/review.rs",
                "mod multi;\nuse crate::{usage::Totals, hash};\nfn f() { crate::X; }\n",
            ),
            (
                "src/review/multi.rs",
                "use super::refute::{self, Summary};\nuse super::write_json;\n",
            ),
            ("src/review/refute.rs", ""),
            ("src/usage.rs", ""),
            ("src/hash/mod.rs", ""),
        ]);
        assert_eq!(imports(&g, "src/lib.rs"), ["src/review.rs", "src/usage.rs"]);
        assert_eq!(
            imports(&g, "src/review.rs"),
            ["src/hash/mod.rs", "src/review/multi.rs", "src/usage.rs"]
        );
        assert_eq!(
            imports(&g, "src/review/multi.rs"),
            ["src/review.rs", "src/review/refute.rs"]
        );
    }

    #[test]
    fn go_imports_resolve_to_the_package_directory() {
        let g = graph(&[
            (
                "cmd/main.go",
                "import (\n\t\"fmt\"\n\tst \"example.com/x/internal/store\"\n)\n",
            ),
            ("internal/store/store.go", ""),
            ("internal/store/store_test.go", ""),
            ("internal/store/disk.go", ""),
        ]);
        assert_eq!(
            imports(&g, "cmd/main.go"),
            ["internal/store/disk.go", "internal/store/store.go"]
        );
    }

    #[test]
    fn jvm_and_c_imports_resolve() {
        let g = graph(&[
            (
                "src/main/java/a/App.java",
                "import a.db.Store;\nimport static a.db.Store.open;\nimport java.util.List;\n",
            ),
            ("src/main/java/a/db/Store.java", ""),
            (
                "src/x.c",
                "#include \"x.h\"\n#include <stdio.h>\n#include \"util/str.h\"\n",
            ),
            ("src/x.h", ""),
            ("include/util/str.h", ""),
        ]);
        assert_eq!(
            imports(&g, "src/main/java/a/App.java"),
            ["src/main/java/a/db/Store.java"]
        );
        assert_eq!(imports(&g, "src/x.c"), ["include/util/str.h", "src/x.h"]);
    }

    #[test]
    fn the_generic_rule_covers_other_languages() {
        let g = graph(&[
            (
                "lib/app.rb",
                "require_relative 'store'\nrequire 'json'\n# use the cache\n",
            ),
            ("lib/store.rb", ""),
            ("lib/cache.rb", ""),
            (
                "src/Main.hs",
                "import qualified Data.Store as S\nimport Data.List\n",
            ),
            ("src/Data/Store.hs", ""),
            ("lib/my_app/web.ex", "alias MyApp.Repo\n"),
            ("lib/my_app/repo.ex", ""),
            ("init.lua", "local s = require(\"core.store\")\n"),
            ("core/store.lua", ""),
            ("run.sh", ". ./lib/env.sh\nsource lib/env.sh\n"),
            ("lib/env.sh", ""),
            ("Main.pas", "uses SysUtils, Store;\n"),
            ("Store.pas", ""),
            ("README.md", "import Store\n"),
        ]);
        assert_eq!(imports(&g, "lib/app.rb"), ["lib/store.rb"]);
        assert_eq!(imports(&g, "src/Main.hs"), ["src/Data/Store.hs"]);
        assert_eq!(imports(&g, "lib/my_app/web.ex"), ["lib/my_app/repo.ex"]);
        assert_eq!(imports(&g, "init.lua"), ["core/store.lua"]);
        assert_eq!(imports(&g, "run.sh"), ["lib/env.sh"]);
        assert_eq!(imports(&g, "Main.pas"), ["Store.pas"]);
        assert!(g.imports("README.md").is_none());
    }

    #[test]
    fn an_ambiguous_name_resolves_to_nothing() {
        let g = graph(&[
            ("main.nim", "import store\n"),
            ("a/store.nim", ""),
            ("b/store.nim", ""),
        ]);
        assert!(g.is_empty());
    }

    #[test]
    fn hubs_are_files_touching_a_third_of_the_selection() {
        let mut files: Vec<(String, String)> = Vec::new();
        let all: Vec<String> = (0..6).map(|i| format!("require('./f{i}')")).collect();
        files.push(("main.js".into(), all.join("\n")));
        for i in 0..6 {
            files.push((format!("f{i}.js"), "require('./symbols')".into()));
        }
        files.push(("symbols.js".into(), String::new()));
        let g = ImportGraph::build(files.iter().map(|(p, t)| (p.as_str(), t.as_bytes())));
        let hubs = g.hubs();
        assert_eq!(
            hubs.imported_by_many,
            BTreeSet::from(["symbols.js".to_string()])
        );
        assert_eq!(hubs.importing_many, BTreeSet::from(["main.js".to_string()]));
    }
}
