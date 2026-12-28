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

/// Collect every top-level `include "<path>";` argument in source order.
pub fn find_includes(source: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line_text in source.lines() {
        let trimmed = line_text.trim();
        let Some(after_include) = trimmed.strip_prefix("include ") else {
            continue;
        };
        let after_include = after_include.trim_start();
        let s = after_include.trim_start_matches('"');
        let Some(end) = s.find('"') else {
            continue;
        };
        let path = s[..end].to_string();
        if !path.is_empty() {
            out.push(path);
        }
    }
    out
}
