//! Circom `include` resolution.
//!
//! Paths are resolved the way the Circom compiler does: first relative to
//! the directory of the including file, then in each `-l` library folder.
//! Each canonical path is loaded once, including when includes form a cycle.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use eyre::{eyre, Context, Result};

/// One Circom source file that belongs to the recording.
#[derive(Debug, Clone)]
pub struct SourceFile {
    pub path: PathBuf,
    pub text: String,
}

/// Load `entry` and every file it includes, transitively.
///
/// The returned list starts with the entry file and then follows includes
/// in discovery order. Duplicate canonical paths are omitted.
pub fn load_program(entry: &Path, libs: &[PathBuf]) -> Result<Vec<SourceFile>> {
    let entry = canonicalize_existing(entry)?;
    let mut files = Vec::new();
    let mut seen = HashSet::new();
    let mut stack = vec![entry];

    while let Some(path) = stack.pop() {
        if !seen.insert(path.clone()) {
            continue;
        }
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("failed to read source file: {}", path.display()))?;
        let includes = find_includes(&text);
        let dir = path.parent().unwrap_or_else(|| Path::new("."));
        // Push in reverse so the first include is processed first.
        for inc in includes.into_iter().rev() {
            let resolved = resolve_include(&inc, dir, libs).ok_or_else(|| {
                eyre!(
                    "include \"{inc}\" not found relative to {} or the -l folders",
                    path.display()
                )
            })?;
            if !seen.contains(&resolved) {
                stack.push(resolved);
            }
        }
        files.push(SourceFile { path, text });
    }
    Ok(files)
}

fn canonicalize_existing(path: &Path) -> Result<PathBuf> {
    std::fs::canonicalize(path)
        .with_context(|| format!("source file not found: {}", path.display()))
}

fn resolve_include(name: &str, including_dir: &Path, libs: &[PathBuf]) -> Option<PathBuf> {
    let mut candidates = Vec::with_capacity(1 + libs.len());
    candidates.push(including_dir.join(name));
    for lib in libs {
        candidates.push(lib.join(name));
    }
    for cand in candidates {
        if cand.is_file() {
            if let Ok(canon) = std::fs::canonicalize(&cand) {
                return Some(canon);
            }
        }
    }
    None
}

/// Every `include "<path>"` in source order, on any part of a line. Comments
/// and strings are skipped as Circom does: a string has no escapes.
pub fn find_includes(source: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = source;
    let mut after_include = false;
    while let Some(c) = rest.chars().next() {
        if c.is_whitespace() {
            rest = &rest[c.len_utf8()..];
        } else if rest.starts_with("//") {
            rest = rest.find('\n').map_or("", |end| &rest[end..]);
        } else if rest.starts_with("/*") {
            let end = rest[2..].find("*/");
            rest = end.map_or("", |end| &rest[2 + end + 2..]);
        } else if c == '"' {
            let Some(end) = rest[1..].find('"') else {
                break;
            };
            if after_include {
                out.push(rest[1..1 + end].to_string());
            }
            after_include = false;
            rest = &rest[1 + end + 1..];
        } else {
            let is_word = |c: char| c.is_alphanumeric() || c == '_' || c == '$';
            let end = rest.find(|c| !is_word(c)).unwrap_or(rest.len());
            after_include = &rest[..end] == "include";
            rest = &rest[end.max(c.len_utf8())..];
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn includes_are_found_anywhere_on_a_line() {
        let source = "include\t\"a\"; include \"b\";include/* x */\n\"c\";include\"d\";";
        assert_eq!(find_includes(source), ["a", "b", "c", "d"]);
    }

    #[test]
    fn comments_strings_and_longer_words_are_no_includes() {
        let source = "/* include \"a\"; */ // include \"b\";\n\
                    log(\"include \", \"back\\\"); my_include \"c\"; include x \"d\"; /*";
        assert_eq!(find_includes(source), Vec::<String>::new());
    }
}
