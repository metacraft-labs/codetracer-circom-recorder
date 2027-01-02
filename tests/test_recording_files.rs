//! A recording carries the text of every source file it was made from.
//!
//! The compiler in the first tests is a script around the real one. Later,
//! when the recorder reads Circom's `.sym` file, it changes all the sources,
//! so a copy made from the disk at the end of the run would hold another
//! text.

// The compiler is a shell script.
#![cfg(unix)]

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

/// Main, a file beside it, a file from the `-l` folder, and one which that
/// file includes from its own folder. Two of them are named `common.circom`.
/// The bytes are not all plain: a Windows line end, a letter outside ASCII,
/// and no line end at the end.
const SOURCES: [(&str, &str); 4] = [
    (
        "project/main.circom",
        "pragma circom 2.0.0;\n\
        include \"common.circom\";\n\
        include \"gates/twice.circom\";\n\
        template Main() {\n\
        signal input x;\n\
        signal output y;\n\
        component twice = Twice();\n\
        twice.x <== x + near();\n\
        y <== twice.y;\n\
        y === 14;\n\
        }\n\
        component main = Main();\n",
    ),
    (
        "project/common.circom",
        "pragma circom 2.0.0;\r\n// näher\r\nfunction near() { return 5; }",
    ),
    (
        "lib/gates/twice.circom",
        "pragma circom 2.0.0;\n\
        include \"common.circom\";\n\
        template Twice() {\n\
        signal input x;\n\
        signal output y;\n\
        y <== 2 * x + far();\n\
        }\n",
    ),
    (
        "lib/gates/common.circom",
        "pragma circom 2.0.0;\nfunction far() { return 4; }\n\n",
    ),
];

struct Project {
    _dir: tempfile::TempDir,
    root: PathBuf,
}

impl Project {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        // The paths in a recording have no links.
        let root = dir.path().canonicalize().unwrap();
        for (name, text) in SOURCES {
            let path = root.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        Project { _dir: dir, root }
    }

    fn write(&self, name: &str, text: &str) {
        std::fs::write(self.root.join(name), text).unwrap();
    }

    fn out_dir(&self) -> PathBuf {
        self.root.join("recording")
    }

    /// Record main with a compiler that is the shell script `script`. In it
    /// `circom` is the real one, `change` changes every source, and `later`
    /// runs a command when the recorder reads the `.sym` file: that file is a
    /// pipe then, and the recorder waits for its text. `pause` tells
    /// `record_and_stop` that the recorder can be ended, and waits until it is.
    fn recorder(&self, script: &str) -> Command {
        let change: String = SOURCES
            .iter()
            .map(|(name, _)| format!("echo changed > '{}'\n", self.root.join(name).display()))
            .collect();
        let circom = std::env::var("CIRCOM_BIN").unwrap_or_else(|_| "circom".to_string());
        let compiler = self.root.join("circom.sh");
        let root = self.root.display();
        // The sixth argument is Circom's output folder.
        let text = format!(
            "#!/bin/sh\n\
            sym=\"$6/main.sym\"\n\
            circom() {{ command '{circom}' \"$@\"; }}\n\
            change() {{\n{change}}}\n\
            later() {{\n\
            mv \"$sym\" \"$sym.text\" && mkfifo \"$sym\" || exit\n\
            (exec 3> \"$sym\"; \"$@\"; cat \"$sym.text\" >&3) < /dev/null > /dev/null 2>&1 &\n\
            }}\n\
            pause() {{\n\
            : > '{root}/ready'; n=0\n\
            until [ -e '{root}/go' ] || [ $n -ge 600 ]; do sleep 0.1; n=$((n + 1)); done\n\
            : > '{root}/gone'\n\
            }}\n\
            {script}\n"
        );
        std::fs::write(&compiler, text).unwrap();
        std::fs::set_permissions(&compiler, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut recorder = Command::new(env!("CARGO_BIN_EXE_codetracer-circom-recorder"));
        recorder
            .arg("record")
            .arg(self.root.join("project/main.circom"))
            .arg("-l")
            .arg(self.root.join("lib"))
            .arg("--out-dir")
            .arg(self.out_dir())
            .env("CIRCOM_BIN", &compiler);
        recorder
    }

    fn record(&self, script: &str) -> Output {
        self.recorder(script).output().expect("run the recorder")
    }

    /// Record like `record`, and end the recorder when `script` is at its
    /// `pause`. Only the process started here is ended, by its handle.
    fn record_and_stop(&self, script: &str) {
        let mut recorder = self
            .recorder(script)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("run the recorder");
        let ready = appears(&self.root.join("ready"));
        let ended_before = recorder.try_wait().unwrap();
        recorder.kill().unwrap();
        let status = recorder.wait().unwrap();
        // The script goes on only now, and has to end as well.
        self.write("go", "");
        assert!(ready, "the script didn't come to its pause");
        assert_eq!(ended_before, None, "the recorder ended by itself");
        assert_eq!(status.code(), None);
        assert!(appears(&self.root.join("gone")), "the script didn't end");
    }

    /// The sources as the recording should hold them, `main` with this text.
    fn expected(&self, main: &str) -> BTreeMap<PathBuf, String> {
        SOURCES
            .iter()
            .enumerate()
            .map(|(i, (name, text))| {
                let path = self.root.join(name);
                let name = path.strip_prefix("/").unwrap().to_path_buf();
                (name, if i == 0 { main } else { text }.to_string())
            })
            .collect()
    }

    fn assert_sources_are_changed(&self) {
        for (name, _) in SOURCES {
            let text = std::fs::read_to_string(self.root.join(name)).unwrap();
            assert_eq!(text, "changed\n", "{name}");
        }
    }
}

/// Wait until there is a file at `path`, for a minute at most.
fn appears(path: &Path) -> bool {
    let start = Instant::now();
    while !path.exists() {
        if start.elapsed() > Duration::from_secs(60) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    true
}

/// The real compiler.
const CIRCOM: &str = "circom \"$@\"";

/// The real compiler. The sources change when the recorder goes on.
const CIRCOM_THEN_CHANGE: &str = "circom \"$@\" || exit\nlater change";

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// Every file below `<out_dir>/files`, by its name there.
fn carried(out_dir: &Path) -> BTreeMap<PathBuf, String> {
    fn walk(dir: &Path, root: &Path, found: &mut BTreeMap<PathBuf, String>) {
        for entry in std::fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())) {
            let path = entry.unwrap().path();
            if path.is_dir() {
                walk(&path, root, found);
            } else {
                let name = path.strip_prefix(root).unwrap().to_path_buf();
                let bytes = std::fs::read(&path).unwrap();
                found.insert(name, String::from_utf8(bytes).unwrap());
            }
        }
    }
    let root = out_dir.join("files");
    let mut found = BTreeMap::new();
    if root.exists() {
        walk(&root, &root, &mut found);
    }
    found
}

/// The recording in `out_dir`, decoded with `ct-print --full`.
fn decode(out_dir: &Path) -> serde_json::Value {
    let ct_print = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../codetracer-trace-format-nim")
        .join(format!("ct-print{}", std::env::consts::EXE_SUFFIX));
    let output = Command::new(ct_print)
        .arg("--full")
        .arg(out_dir.join("main.ct"))
        .output()
        .expect("run ct-print");
    assert!(output.status.success(), "{}", stderr(&output));
    serde_json::from_slice(&output.stdout).expect("ct-print writes JSON")
}

/// Every step stands on a line that the recording carries.
fn assert_steps_stand_on_carried_lines(out_dir: &Path) {
    let files = carried(out_dir);
    let doc = decode(out_dir);
    let mut stepped = std::collections::BTreeSet::new();
    for event in doc["events"].as_array().expect("events") {
        if event["kind"] != "step" {
            continue;
        }
        let path = event["path"].as_str().expect("path");
        let name = path.strip_prefix('/').expect("an absolute path");
        let text = files
            .get(Path::new(name))
            .unwrap_or_else(|| panic!("{path} is not carried"));
        let line = event["line"].as_u64().expect("line") as usize;
        assert!(
            line >= 1 && line <= text.split('\n').count(),
            "{path}:{line}"
        );
        stepped.insert(name.to_string());
    }
    assert!(stepped.len() >= 2, "steps in {stepped:?} only");
}

#[test]
fn a_recording_carries_the_text_it_was_made_from() {
    let project = Project::new();
    let output = project.record(CIRCOM_THEN_CHANGE);
    assert!(output.status.success(), "{}", stderr(&output));
    project.assert_sources_are_changed();
    assert_eq!(carried(&project.out_dir()), project.expected(SOURCES[0].1));
    assert_steps_stand_on_carried_lines(&project.out_dir());
    let versions = "pragma_versions=main.circom:2.0.0;common.circom:2.0.0";
    let events = event_texts(&project.out_dir().join("main.ct"));
    assert!(events.contains(&versions.to_string()), "{events:?}");
}

#[test]
fn a_recording_that_fails_in_an_assert_carries_it_too() {
    let project = Project::new();
    let main = SOURCES[0].1.replace("y === 14", "y === 15");
    project.write(SOURCES[0].0, &main);
    let output = project.record(CIRCOM_THEN_CHANGE);
    assert!(!output.status.success());
    let error = stderr(&output);
    assert!(error.contains("Assert Failed"), "{error}");
    project.assert_sources_are_changed();
    assert_eq!(carried(&project.out_dir()), project.expected(&main));
    assert_steps_stand_on_carried_lines(&project.out_dir());
}

/// A circuit that was changed while it was compiled: the recorder cannot
/// tell which text Circom read.
#[test]
fn a_file_changed_during_the_compilation_is_not_carried() {
    let project = Project::new();
    let output = project.record("circom \"$@\" || exit\nchange");
    let error = stderr(&output);
    assert!(output.status.success(), "{error}");
    project.assert_sources_are_changed();
    assert_eq!(carried(&project.out_dir()), BTreeMap::new());
    for (name, _) in SOURCES {
        let warning = format!("{}: it was changed", project.root.join(name).display());
        assert!(error.contains(&warning), "{name}: {error}");
    }
}

#[test]
fn a_second_recording_replaces_its_sources_and_nothing_else() {
    let project = Project::new();
    let output = project.record(CIRCOM_THEN_CHANGE);
    assert!(output.status.success(), "{}", stderr(&output));
    let own = project.out_dir().join("files/mine.txt");
    std::fs::write(&own, "mine").unwrap();

    for (name, text) in SOURCES {
        project.write(name, text);
    }
    let main = SOURCES[0]
        .1
        .replace("signal input x;", "signal input x; // second");
    project.write(SOURCES[0].0, &main);
    let output = project.record(CIRCOM_THEN_CHANGE);
    assert!(output.status.success(), "{}", stderr(&output));
    let mut expected = project.expected(&main);
    expected.insert("mine.txt".into(), "mine".to_string());
    assert_eq!(carried(&project.out_dir()), expected);
}

/// A recording that was stopped has no sources rather than those of an
/// earlier one.
#[test]
fn a_recording_that_is_stopped_does_not_keep_earlier_sources() {
    let project = Project::new();
    let output = project.record(CIRCOM);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(carried(&project.out_dir()).len(), SOURCES.len());

    project.record_and_stop("circom \"$@\" || exit\nlater pause");
    assert_eq!(carried(&project.out_dir()), BTreeMap::new());
}

/// Until Circom is done, an earlier recording is left as it is.
#[test]
fn a_recorder_stopped_during_the_compilation_leaves_an_earlier_recording() {
    let project = Project::new();
    let output = project.record(CIRCOM);
    assert!(output.status.success(), "{}", stderr(&output));
    let recording = || {
        let container = std::fs::read(project.out_dir().join("main.ct")).unwrap();
        (container, carried(&project.out_dir()))
    };
    let earlier = recording();
    assert_eq!(earlier.1.len(), SOURCES.len());

    project.record_and_stop("pause");
    assert!(recording() == earlier);
}

/// A new folder with `files` and `links`, and the empty folders `lib1` and
/// `lib2`.
fn folder(files: &[(&str, &str)], links: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    for name in ["lib1", "lib2"] {
        std::fs::create_dir(root.join(name)).unwrap();
    }
    for (name, text) in files {
        let path = root.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    for (name, target) in links {
        std::os::unix::fs::symlink(root.join(target), root.join(name)).unwrap();
    }
    (dir, root)
}

/// Record `main.circom` in `root` into `recording`, with `lib1` and `lib2`
/// as `-l` folders.
fn record_main(root: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_codetracer-circom-recorder"))
        .arg("record")
        .arg(root.join("main.circom"))
        .arg("-l")
        .arg(root.join("lib1"))
        .arg("-l")
        .arg(root.join("lib2"))
        .arg("--out-dir")
        .arg(root.join("recording"))
        .output()
        .expect("run the recorder")
}

/// The names carried in `root`'s recording, without the folder's own path.
fn names_in(root: &Path) -> Vec<String> {
    let prefix = root.strip_prefix("/").unwrap();
    carried(&root.join("recording"))
        .into_keys()
        .map(|name| {
            let name = name.strip_prefix(prefix).unwrap();
            name.to_str().unwrap().to_string()
        })
        .collect()
}

/// Record a circuit that Circom accepts. Returns the names carried, which
/// are also the ones listed.
fn names_carried(files: &[(&str, &str)], links: &[(&str, &str)]) -> Vec<String> {
    let (_dir, root) = folder(files, links);
    let output = record_main(&root);
    assert!(output.status.success(), "{}", stderr(&output));
    let mut listed: Vec<String> =
        serde_json::from_value(decode(&root.join("recording"))["paths"].clone()).unwrap();
    listed.sort();
    let names = names_in(&root);
    let carried: Vec<_> = names
        .iter()
        .map(|name| root.join(name).display().to_string())
        .collect();
    assert_eq!(listed, carried);
    names
}

/// A main file that includes what `includes` says. Circom fails the
/// constraint unless the functions it finds add up to `sum`.
fn main_with(includes: &str, sum: &str, value: u32) -> String {
    format!(
        "pragma circom 2.0.0;\n{includes}\ntemplate Main() {{\nsignal output y;\n\
        y <== {sum};\ny === {value};\n}}\ncomponent main = Main();\n"
    )
}

/// Circom accepts each of these, and would not if it read `note.txt`.
#[test]
fn a_file_named_in_a_comment_or_a_string_is_no_include() {
    for text in [
        "// include \"note.txt\";",
        "// one\r include \"note.txt\";",
        "/* include \"note.txt\"; */",
        "/*/ include \"note.txt\"; /* */",
        "/*\n include \"note.txt\";\n **/",
        "function f() { log(\"include \", \"note.txt\"); return 0; }",
        "function f() { log(\"include \\\", \"note.txt\"); return 0; }",
    ] {
        let main = main_with(text, "1", 1);
        let files = [("main.circom", main.as_str()), ("note.txt", "no circuit")];
        assert_eq!(names_carried(&files, &[]), ["main.circom"], "{text}");
    }
}

#[test]
fn includes_on_one_line_and_after_a_comment_are_carried() {
    let includes = "include \"a.circom\"; include \"b.circom\";/***/include/**/\"c.circom\";";
    let main = main_with(includes, "a() + b() + c()", 7);
    let files = [
        ("main.circom", main.as_str()),
        ("a.circom", "function a() { return 1; }"),
        ("b.circom", "function b() { return 2; }"),
        ("c.circom", "function c() { return 4; }"),
    ];
    let expected = ["a.circom", "b.circom", "c.circom", "main.circom"];
    assert_eq!(names_carried(&files, &[]), expected);
}

/// One name in several folders: the value shows which file Circom took.
#[test]
fn the_file_that_circom_takes_is_the_one_carried() {
    let main = main_with(
        "include \"own.circom\";\ninclude \"lib.circom\";\ninclude \"folder.circom\";\n\
        include \"gone.circom\";",
        "own() + lib() + folder() + gone()",
        1111,
    );
    let files = [
        ("main.circom", main.as_str()),
        ("own.circom", "function own() { return 1; }"),
        ("lib1/own.circom", "function own() { return 2; }"),
        ("lib1/lib.circom", "function lib() { return 10; }"),
        ("lib2/lib.circom", "function lib() { return 20; }"),
        // A folder is no include, and neither is a link to nothing.
        ("folder.circom/note.txt", "no circuit"),
        ("lib2/folder.circom", "function folder() { return 100; }"),
        ("lib2/gone.circom", "function gone() { return 1000; }"),
    ];
    let expected = [
        "lib1/lib.circom",
        "lib2/folder.circom",
        "lib2/gone.circom",
        "main.circom",
        "own.circom",
    ];
    assert_eq!(
        names_carried(&files, &[("gone.circom", "nothing")]),
        expected
    );
}

/// The includes of a file behind a link are those beside the file, and the
/// name carried is the file's own.
#[test]
fn a_linked_file_is_carried_under_its_own_path() {
    let main = main_with("include \"linked.circom\";", "linked()", 15);
    let files = [
        ("main.circom", main.as_str()),
        ("near.circom", "function near() { return 6; }"),
        (
            "far/real.circom",
            "include \"near.circom\";\nfunction linked() { return near() + 10; }",
        ),
        ("far/near.circom", "function near() { return 5; }"),
    ];
    assert_eq!(
        names_carried(&files, &[("linked.circom", "far/real.circom")]),
        ["far/near.circom", "far/real.circom", "main.circom"]
    );
}

/// A main file behind a link, given to the library itself.
#[test]
fn a_linked_main_file_is_recorded_as_the_file_itself() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::create_dir(root.join("far")).unwrap();
    let main = main_with("include \"near.circom\";", "near()", 5);
    for (name, text) in [
        ("far/main.circom", main.as_str()),
        ("far/near.circom", "function near() { return 5; }"),
        ("near.circom", "function near() { return 6; }"),
    ] {
        std::fs::write(root.join(name), text).unwrap();
    }
    let link = root.join("main.circom");
    std::os::unix::fs::symlink(root.join("far/main.circom"), &link).unwrap();
    let out_dir = root.join("recording");
    codetracer_circom_recorder::recorder::record(&link, &out_dir, false).expect("record");
    let far = root.join("far").strip_prefix("/").unwrap().to_path_buf();
    let names: Vec<PathBuf> = carried(&out_dir).into_keys().collect();
    assert_eq!(names, [far.join("main.circom"), far.join("near.circom")]);
}

/// On a file system that tells them apart, upper and lower case are two
/// names.
#[test]
fn an_include_is_found_by_its_exact_name() {
    let main = main_with("include \"Case.circom\";", "case()", 2);
    let files = [
        ("main.circom", main.as_str()),
        ("lib1/Case.circom", "function case() { return 2; }"),
    ];
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("case"), "").unwrap();
    if dir.path().join("CASE").exists() {
        // There, one of the two would replace the other.
        assert_eq!(
            names_carried(&files, &[]),
            ["lib1/Case.circom", "main.circom"]
        );
        return;
    }
    let other = [("case.circom", "function case() { return 1; }")];
    let files = [&files[..], &other[..]].concat();
    assert_eq!(
        names_carried(&files, &[]),
        ["lib1/Case.circom", "main.circom"]
    );
}

/// The texts of the events in a recording.
fn event_texts(container: &Path) -> Vec<String> {
    let reader =
        codetracer_trace_writer_nim::NimTraceReaderHandle::open(container.to_str().unwrap())
            .expect("open the recording");
    (0..reader.event_count())
        .map(|i| {
            let event: serde_json::Value =
                serde_json::from_str(&reader.event_json(i).unwrap()).unwrap();
            let data = event["data"].as_array().expect("data");
            let bytes = data.iter().map(|b| b.as_u64().unwrap() as u8).collect();
            String::from_utf8(bytes).unwrap()
        })
        .collect()
}

/// A circuit that does not compile because of `file`, a file it includes as
/// `include`. The recording has the main file, and about the others only
/// where they are.
fn assert_recording_has_the_main_file_only(include: &str, file: &str, links: &[(&str, &str)]) {
    const PLANTED: &str = "planted words 4711\n";
    let good = main_with("include \"good.circom\";", "good()", 3);
    let main = main_with(
        &format!("include \"good.circom\";\ninclude \"{include}\";"),
        "good()",
        3,
    );
    let files = [
        ("main.circom", good.as_str()),
        ("good.circom", "function good() { return 3; }"),
        (file, PLANTED),
    ];
    let (_dir, root) = folder(&files, links);
    // An earlier recording carries the good file.
    let output = record_main(&root);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(names_in(&root), ["good.circom", "main.circom"]);

    std::fs::write(root.join("main.circom"), &main).unwrap();
    let output = record_main(&root);
    let error = stderr(&output);
    assert!(!output.status.success(), "{error}");
    assert!(error.contains("planted"), "Circom quotes the line: {error}");

    let recording = root.join("recording");
    assert_eq!(names_in(&root), ["main.circom"]);
    let doc = decode(&recording);
    let main_path = root.join("main.circom").display().to_string();
    assert_eq!(doc["counts"]["paths"], 1);
    assert_eq!(doc["paths"], serde_json::json!([main_path]));
    for event in doc["events"].as_array().unwrap() {
        if event["kind"] == "step" {
            assert_eq!(event["path"], main_path.as_str());
        }
    }
    let warning = format!(
        "The recording has the main file only, and not:\n  {}\n  {}",
        root.join("good.circom").display(),
        root.join(file).display()
    );
    assert!(error.contains(&warning), "{error}");
    assert_eq!(
        event_texts(&recording.join("main.ct")),
        [format!(
            "circom compilation failed\n  {}, line 1\n{warning}",
            root.join(file).display()
        )]
    );
    assert!(!doc.to_string().contains("planted"));
    // Nothing else is in the folder.
    let mut names: Vec<_> = std::fs::read_dir(&recording)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert_eq!(names, ["files", "main.ct"]);
    let container = std::fs::read(recording.join("main.ct")).unwrap();
    assert!(!container.windows(7).any(|part| part == b"planted"));
}

#[test]
fn a_circuit_that_does_not_compile_is_recorded_with_its_main_file_only() {
    assert_recording_has_the_main_file_only("beside/note.txt", "beside/note.txt", &[]);
}

#[test]
fn the_same_holds_for_an_include_behind_a_link() {
    assert_recording_has_the_main_file_only(
        "linked.circom",
        "beside/note.txt",
        &[("linked.circom", "beside/note.txt")],
    );
}

/// An error in the main file itself: the recording says where.
#[test]
fn an_error_in_the_main_file_is_recorded_with_its_line() {
    let main = "pragma circom 2.0.0;\n\
        template Main() {\n\
        signal output y;\n\
        y <== planted;\n\
        }\n\
        component main = Main();\n";
    let (_dir, root) = folder(&[("main.circom", main)], &[]);
    let output = record_main(&root);
    let error = stderr(&output);
    assert!(!output.status.success(), "{error}");
    assert!(error.contains("planted"), "Circom quotes the line: {error}");
    assert_eq!(names_in(&root), ["main.circom"]);
    assert_eq!(
        event_texts(&root.join("recording/main.ct")),
        [format!(
            "circom compilation failed\n  {}, line 4",
            root.join("main.circom").display()
        )]
    );
}

/// On Unix a `\\` is part of a file's name. CodeTracer takes it for a
/// separator, so such a file has no name in a recording. The name here would
/// lead up to a file that the user has in `files/`.
#[test]
fn a_file_with_a_backslash_in_its_name_touches_no_other_file() {
    for (text, is_accepted) in [
        ("function five() { return 5; }", true),
        ("planted words 4711", false),
    ] {
        let (_dir, root) = folder(&[], &[]);
        let name = format!("{}mine.txt", "..\\".repeat(root.components().count() + 1));
        let main = main_with(&format!("include \"{name}\";"), "five()", 5);
        std::fs::write(root.join("main.circom"), main).unwrap();
        std::fs::write(root.join(&name), text).unwrap();
        let mine = root.join("recording/files/mine.txt");
        std::fs::create_dir_all(mine.parent().unwrap()).unwrap();
        std::fs::write(&mine, "mine\n").unwrap();

        let output = record_main(&root);
        let error = stderr(&output);
        assert_eq!(output.status.success(), is_accepted, "{error}");
        assert_eq!(std::fs::read_to_string(&mine).unwrap(), "mine\n", "{error}");
        let files = carried(&root.join("recording"));
        assert_eq!(files.len(), 2, "{files:?}");
        let shown = format!("{}", root.join(&name).display()).replace('\\', "\\\\");
        let warning = format!("{shown}: its path has a \"\\\", which CodeTracer takes");
        assert!(error.contains(&shown), "{error}");
        assert_eq!(error.contains(&warning), is_accepted, "{error}");
    }
}

/// A main file that is given through a link and is no circuit: the recording
/// has its path and not its text.
#[test]
fn a_linked_main_file_that_does_not_compile_is_recorded_without_its_text() {
    for (link, target, given) in [
        ("main.circom", "beside/note.txt", "main.circom"),
        ("linked", "beside", "linked/note.txt"),
    ] {
        let files = [("beside/note.txt", "planted words 4711\n")];
        let (_dir, root) = folder(&files, &[(link, target)]);
        let output = Command::new(env!("CARGO_BIN_EXE_codetracer-circom-recorder"))
            .current_dir(&root)
            .args(["record", given, "--out-dir", "recording"])
            .output()
            .expect("run the recorder");
        let error = stderr(&output);
        assert!(!output.status.success(), "{error}");
        assert!(error.contains("planted"), "Circom quotes the line: {error}");
        assert_eq!(names_in(&root), Vec::<String>::new());
        let note = root.join("beside/note.txt").display().to_string();
        assert_eq!(
            event_texts(&root.join("recording/note.ct")),
            [format!(
                "circom compilation failed\n  {note}, line 1\n\
                The recording does not carry the main file's text: Circom did not compile it, \
                and its path has a link."
            )]
        );
    }
}

/// A file's name can have line ends and color codes. It is shown on one
/// line, so it does not look like a line of the recorder.
#[test]
fn a_name_with_control_characters_is_shown_escaped() {
    let name = "a\n  /b, line 7\r\x1b[31m";
    let (_dir, root) = folder(&[(name, "planted words 4711\n")], &[]);
    let main = main_with(&format!("include \"{name}\";"), "5", 5);
    std::fs::write(root.join("main.circom"), main).unwrap();
    let output = record_main(&root);
    let error = stderr(&output);
    assert!(!output.status.success(), "{error}");
    let shown = format!("{}/a\\n  /b, line 7\\r\\u{{1b}}[31m", root.display());
    let warning = format!("The recording has the main file only, and not:\n  {shown}");
    assert!(error.contains(&format!("Warning: {warning}")), "{error}");
    assert!(!error.contains("\n  /b, line 7"), "{error}");
    assert_eq!(
        event_texts(&root.join("recording/main.ct")),
        [format!(
            "circom compilation failed\n  {shown}, line 1\n{warning}"
        )]
    );
}

/// Circom prints a quote, a backslash or an accent of its own in a name as an
/// escape.
#[test]
fn the_line_of_an_error_is_found_for_every_name() {
    for name in [
        "o'brien",
        "it's \"x\"",
        "a\\'b",
        "cafe\u{301}",
        "na\u{ef}ve",
    ] {
        let (_dir, root) = folder(&[], &[]);
        let main = root.join(format!("{name}.circom"));
        std::fs::write(&main, "planted words 4711\n").unwrap();
        assert_eq!(
            error_places_of(&root, &main),
            [format!("{name}.circom, line 1")]
        );

        // Circom's include can't have a `"` in its name.
        if !name.contains('"') {
            let included = root.join(format!("{name}.txt"));
            std::fs::write(&included, "planted words 4711\n").unwrap();
            let text = main_with(&format!("include \"{name}.txt\";"), "5", 5);
            std::fs::write(&main, text).unwrap();
            assert_eq!(
                error_places_of(&root, &main),
                [format!("{name}.txt, line 1")]
            );
        }
    }
}

/// The places of errors that a recording of `main` has, as it shows them
/// without the folder.
fn error_places_of(root: &Path, main: &Path) -> Vec<String> {
    let out = root.join("recording");
    if out.exists() {
        std::fs::remove_dir_all(&out).unwrap();
    }
    let output = Command::new(env!("CARGO_BIN_EXE_codetracer-circom-recorder"))
        .arg("record")
        .arg(main)
        .arg("--out-dir")
        .arg(&out)
        .output()
        .expect("run the recorder");
    assert!(!output.status.success(), "{}", stderr(&output));
    let container = std::fs::read_dir(&out)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().is_some_and(|e| e == "ct"))
        .unwrap();
    let events = event_texts(&container);
    assert_eq!(events.len(), 1);
    let folder = format!("  {}/", root.display());
    events[0]
        .lines()
        .filter(|line| line.contains(", line "))
        .map(|line| line.strip_prefix(&folder).unwrap().replace("\\\\", "\\"))
        .collect()
}
