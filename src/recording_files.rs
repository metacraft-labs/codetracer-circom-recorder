//! The source texts a recording carries, in the `files/` folder beside its
//! `.ct` file.
//!
//! They are the texts the recorder worked with, not what the files hold when
//! it is done, so the recording shows the lines it was made from also when a
//! file was changed since, or on another computer.

use std::io::{ErrorKind, Read, Write};
use std::path::{Component, Path, PathBuf};

use eyre::{Context, Result};

use crate::includes::SourceFile;

const FOLDER: &str = "files";

/// The size of the largest file that is carried. The largest circuit file in
/// common libraries has about 3 MB.
const MAX_BYTES: u64 = 16 * 1024 * 1024;

/// A text to carry.
pub struct Text {
    path: PathBuf,
    text: String,
    /// On Unix, the rights of the file it was read from.
    mode: u32,
}

/// The files of `sources` to carry. Called when Circom is done: each file is
/// opened once more, and has to be an ordinary one that still holds the text
/// the recorder works with. The others are named on stderr.
pub fn take(sources: &[SourceFile]) -> Vec<Text> {
    let mut taken = Vec::new();
    for source in sources {
        match check(source) {
            Ok(mode) => taken.push(Text {
                path: source.path.clone(),
                text: source.text.clone(),
                mode,
            }),
            Err(reason) => warn(&source.path, &reason),
        }
    }
    taken
}

/// Returns the rights of the file.
fn check(source: &SourceFile) -> Result<u32, String> {
    let error = |e: std::io::Error| e.to_string();
    // Links were resolved when the file was found.
    let found = std::fs::symlink_metadata(&source.path).map_err(error)?;
    if !found.is_file() {
        return Err("it is no ordinary file".to_string());
    }
    let file = std::fs::File::open(&source.path).map_err(error)?;
    let opened = file.metadata().map_err(error)?;
    if !is_same_file(&found, &opened) {
        return Err("it was replaced".to_string());
    }
    if opened.len() > MAX_BYTES {
        return Err(format!("it is larger than {} MB", MAX_BYTES >> 20));
    }
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(error)?;
    if bytes != source.text.as_bytes() {
        return Err("it was changed while the circuit was compiled".to_string());
    }
    Ok(mode(&opened))
}

#[cfg(unix)]
fn mode(file: &std::fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    let mode = file.permissions().mode() & 0o777;
    // The copy can have another group than the source.
    if mode & 0o004 == 0 {
        mode & 0o700
    } else {
        mode
    }
}

#[cfg(not(unix))]
fn mode(_: &std::fs::Metadata) -> u32 {
    0
}

#[cfg(unix)]
fn is_same_file(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    b.is_file() && (a.dev(), a.ino()) == (b.dev(), b.ino())
}

#[cfg(not(unix))]
fn is_same_file(_: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
    b.is_file()
}

fn warn(path: &Path, reason: &str) {
    eprintln!(
        "Warning: the recording does not carry the text of {}: {reason}",
        shown(path)
    );
}

/// `path` for a message, on one line: a line end, a color code or another
/// character that is not printed stands as its escape.
pub fn shown(path: &Path) -> String {
    let escaped = path.to_string_lossy().escape_debug().to_string();
    let shown = escaped.replace("\\\"", "\"").replace("\\'", "'");
    if cfg!(windows) {
        shown.replace("\\\\", "\\")
    } else {
        shown
    }
}

/// The name below `files/` that CodeTracer looks a recorded path up by: the
/// root or drive is dropped, `.` and empty parts are left out, and `..` takes
/// away the part before it. `None` for a path that has no such name, or that
/// isn't valid Unicode.
///
/// CodeTracer takes both `/` and `\` for a separator. On Unix a `\` is part of
/// a file's name, which has no name in a recording then. So the files of two
/// different paths without links have two names.
pub fn recording_file_name(path: &Path) -> Option<PathBuf> {
    let path = path.to_str()?;
    if !cfg!(windows) && path.contains('\\') {
        return None;
    }
    let path = path.replace('\\', "/");
    if path.contains('\0') {
        return None;
    }
    let path = if starts_with_drive(&path) {
        &path[2..]
    } else {
        &path
    };
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            // There it names a drive or a stream of a file.
            _ if cfg!(windows) && part.contains(':') => return None,
            _ => parts.push(part),
        }
    }
    if parts.is_empty() || starts_with_drive(parts[0]) {
        return None;
    }
    Some(parts.iter().collect())
}

fn starts_with_drive(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

/// Remove what an earlier recording in `out_dir` carried for `sources`, so
/// that it is never taken for a text of the new one. Other files stay.
pub fn remove_earlier(out_dir: &Path, sources: &[SourceFile]) -> Result<()> {
    for source in sources {
        let Some(name) = recording_file_name(&source.path) else {
            continue;
        };
        // CodeTracer reads nothing through a link, so what is behind one
        // can stay.
        if !matches!(real_parent(out_dir, &name, false), Ok(true)) {
            continue;
        }
        let file = out_dir.join(FOLDER).join(name);
        match std::fs::symlink_metadata(&file) {
            Ok(found) if !found.is_dir() => std::fs::remove_file(&file)
                .with_context(|| format!("cannot replace {}", shown(&file)))?,
            _ => {}
        }
    }
    Ok(())
}

/// Write `texts` into `<out_dir>/files/`. One that can't be written is named
/// on stderr and left out: the recording is good without it.
pub fn write(out_dir: &Path, texts: &[Text]) {
    for text in texts {
        let written = match recording_file_name(&text.path) {
            Some(name) => write_new(out_dir, &name, text),
            None if !cfg!(windows) && text.path.to_string_lossy().contains('\\') => {
                Err("its path has a \"\\\", which CodeTracer takes for a separator".to_string())
            }
            None => Err("its path has no name in a recording".to_string()),
        };
        if let Err(reason) = written {
            warn(&text.path, &reason);
        }
    }
}

fn write_new(out_dir: &Path, name: &Path, text: &Text) -> Result<(), String> {
    real_parent(out_dir, name, true)?;
    let path = out_dir.join(FOLDER).join(name);
    let error = |e: std::io::Error| format!("{}: {e}", shown(&path));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    // The copy has no more rights than the source.
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, text.mode);
    let mut file = options.open(&path).map_err(error)?;
    file.write_all(text.text.as_bytes()).map_err(|e| {
        // Part of a text is not the text.
        let _ = std::fs::remove_file(&path);
        error(e)
    })
}

/// Whether the folder of `files/<name>` is there, each folder on the way a
/// real one and not a link. With `create` the missing ones are made.
fn real_parent(out_dir: &Path, name: &Path, create: bool) -> Result<bool, String> {
    let parents = name.parent().into_iter().flat_map(Path::components);
    let mut dir = out_dir.to_path_buf();
    for part in std::iter::once(Component::Normal(FOLDER.as_ref())).chain(parents) {
        dir.push(part);
        match std::fs::symlink_metadata(&dir) {
            Ok(found) if found.is_dir() => {}
            Ok(_) => return Err(format!("{} is not a folder", shown(&dir))),
            Err(e) if e.kind() != ErrorKind::NotFound => {
                return Err(format!("{}: {e}", shown(&dir)))
            }
            Err(_) if !create => return Ok(false),
            Err(_) => {
                std::fs::create_dir(&dir).map_err(|e| format!("{}: {e}", shown(&dir)))?;
            }
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(path: &str, text: &str) -> SourceFile {
        SourceFile {
            path: path.into(),
            text: text.to_string(),
        }
    }

    fn text(path: &str, text: &str) -> Text {
        Text {
            path: path.into(),
            text: text.to_string(),
            mode: 0o644,
        }
    }

    fn name(path: &str) -> Option<String> {
        let name = recording_file_name(Path::new(path))?;
        let parts: Vec<_> = name.iter().map(|part| part.to_str().unwrap()).collect();
        Some(parts.join("/"))
    }

    fn read(path: PathBuf) -> String {
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
    }

    #[test]
    fn a_name_is_the_one_codetracer_looks_up() {
        for (path, expected) in [
            ("/a/b.circom", "a/b.circom"),
            ("//a/./b.circom/", "a/b.circom"),
            ("a/b.circom", "a/b.circom"),
            ("C:/a/b.circom", "a/b.circom"),
            ("/a/x/../b.circom", "a/b.circom"),
            ("/a/..b/...", "a/..b/..."),
            ("/a b/\u{e4}.circom", "a b/\u{e4}.circom"),
        ] {
            assert_eq!(name(path).as_deref(), Some(expected), "{path}");
        }
        for path in [
            "",
            "/",
            "C:/",
            ".",
            "..",
            "/../b.circom",
            "/a/../../b.circom",
            "a\\..\\..\\b.circom",
            "/../..\\b.circom",
            "/a\0b",
            "/C:/b.circom",
        ] {
            assert_eq!(name(path), None, "{path:?}");
        }
        for (path, on_windows) in [
            ("C:\\a\\b.circom", "a/b.circom"),
            ("\\\\host\\share\\b.circom", "host/share/b.circom"),
        ] {
            let expected = cfg!(windows).then_some(on_windows);
            assert_eq!(name(path).as_deref(), expected, "{path}");
        }
        // Only on Windows such a part is more than a name.
        let expected = (!cfg!(windows)).then_some("a/b:c.circom");
        assert_eq!(name("/a/b:c.circom").as_deref(), expected);
    }

    #[test]
    fn nothing_is_written_outside_the_folder() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out");
        std::fs::create_dir(&out).unwrap();
        for path in ["../../outside.circom", "/a/..\\..\\..\\outside.circom"] {
            write(&out, &[text(path, "no")]);
            remove_earlier(&out, &[source(path, "no")]).unwrap();
        }
        write(&out, &[text("/a/b.circom", "yes")]);
        let entries = |dir: &Path| {
            let entries = std::fs::read_dir(dir).unwrap();
            entries
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect::<Vec<_>>()
        };
        assert_eq!(entries(dir.path()), ["out"]);
        assert_eq!(entries(&out), ["files"]);
        assert_eq!(entries(&out.join("files")), ["a"]);
        assert_eq!(read(out.join("files/a/b.circom")), "yes");
    }

    /// `..\\mine.txt` is one file name there and not a way to another file.
    #[cfg(unix)]
    #[test]
    fn a_name_with_a_backslash_is_left_out() {
        let dir = tempfile::tempdir().unwrap();
        let mine = dir.path().join("files/mine.txt");
        std::fs::create_dir(mine.parent().unwrap()).unwrap();
        std::fs::write(&mine, "mine").unwrap();
        for path in ["/a/..\\mine.txt", "/a\\..\\mine.txt", "/\\mine.txt"] {
            write(dir.path(), &[text(path, "other")]);
            remove_earlier(dir.path(), &[source(path, "other")]).unwrap();
            assert_eq!(read(mine.clone()), "mine", "{path}");
        }
        assert_eq!(
            std::fs::read_dir(dir.path().join("files")).unwrap().count(),
            1
        );
    }

    #[test]
    fn a_path_is_shown_on_one_line() {
        let path = Path::new("/a/näher \"x\"/\n  /b, line 1\r\x1b[31m\u{202e}e\u{301}'.circom");
        assert_eq!(
            shown(path),
            "/a/näher \"x\"/\\n  /b, line 1\\r\\u{1b}[31m\\u{202e}e\u{301}'.circom"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_copy_has_no_more_rights_than_the_source() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().canonicalize().unwrap().join("a.circom");
        for (mode, expected) in [(0o600, 0o600), (0o400, 0o400), (0o640, 0o600)] {
            std::fs::write(&path, "text").unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
            let out = dir.path().join(format!("{mode:o}"));
            std::fs::create_dir(&out).unwrap();
            write(&out, &take(&[source(path.to_str().unwrap(), "text")]));
            let copy = out.join(FOLDER).join(path.strip_prefix("/").unwrap());
            let found = std::fs::metadata(&copy).unwrap().permissions().mode();
            assert_eq!(found & 0o777, expected);
            std::fs::remove_file(&path).unwrap();
        }
    }

    #[test]
    fn a_file_already_there_is_replaced_only_when_it_is_removed_first() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("files/a/b.circom");
        write(dir.path(), &[text("/a/b.circom", "old")]);
        write(dir.path(), &[text("/a/c.circom", "other")]);
        let sources = [source("/a/b.circom", "new")];
        write(dir.path(), &[text("/a/b.circom", "new")]);
        assert_eq!(read(file.clone()), "old");
        remove_earlier(dir.path(), &sources).unwrap();
        assert!(!file.exists());
        write(dir.path(), &[text("/a/b.circom", "new")]);
        assert_eq!(read(file), "new");
        assert_eq!(read(dir.path().join("files/a/c.circom")), "other");
    }

    #[test]
    fn a_file_is_taken_when_it_still_holds_the_text() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.circom");
        let taken = |text: &str| take(&[source(path.to_str().unwrap(), text)]).len();
        assert_eq!(taken("text"), 0);
        std::fs::write(&path, "text").unwrap();
        assert_eq!(taken("text"), 1);
        assert_eq!(taken("text "), 0);
        assert_eq!(taken("tex"), 0);
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert_eq!(taken("text"), 0);
    }

    #[test]
    fn a_file_is_taken_up_to_the_size_limit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.circom");
        let mut text = " ".repeat(MAX_BYTES as usize);
        for expected in [1, 0] {
            std::fs::write(&path, &text).unwrap();
            let taken = take(&[source(path.to_str().unwrap(), &text)]);
            assert_eq!(taken.len(), expected, "{} bytes", text.len());
            text.push(' ');
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_in_place_of_a_file_is_not_taken() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.circom");
        std::fs::write(dir.path().join("b.circom"), "text").unwrap();
        std::os::unix::fs::symlink(dir.path().join("b.circom"), &path).unwrap();
        assert!(take(&[source(path.to_str().unwrap(), "text")]).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn no_link_is_followed() {
        use std::os::unix::fs::symlink;

        let sources = [source("/a/b.circom", "text")];
        // `files`, a folder in it, and the file itself.
        for (link, target) in [
            ("files", ""),
            ("files/a", "a"),
            ("files/a/b.circom", "a/b.circom"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let out = dir.path().join("out");
            let other = dir.path().join("other");
            std::fs::create_dir_all(other.join("a")).unwrap();
            std::fs::write(other.join("a/b.circom"), "keep").unwrap();
            let link = out.join(link);
            let is_file = link.ends_with("b.circom");
            std::fs::create_dir_all(link.parent().unwrap()).unwrap();
            symlink(other.join(target), &link).unwrap();

            remove_earlier(&out, &sources).unwrap();
            write(&out, &[text("/a/b.circom", "text")]);
            assert_eq!(read(other.join("a/b.circom")), "keep");
            assert_eq!(std::fs::read_dir(&other).unwrap().count(), 1);
            // The link to a file is replaced, the others stay.
            let found = std::fs::symlink_metadata(&link).unwrap();
            assert_eq!(found.is_symlink(), !is_file, "{}", link.display());
            if is_file {
                assert_eq!(read(link), "text");
            }
        }
    }
}
