//! Every signal value in a recording must be the value that Circom's own
//! witness calculator computes, digit for digit.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use num_bigint::BigUint;
use serde_json::Value as Json;

fn program(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("test-programs/circom")
        .join(name)
}

fn record(source: &Path, out_dir: &Path, extra: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_codetracer-circom-recorder"))
        .arg("record")
        .arg(source)
        .arg("--out-dir")
        .arg(out_dir)
        .args(extra)
        .output()
        .expect("run the recorder")
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// The recording in `out_dir`, decoded with `ct-print --full`.
fn decode(out_dir: &Path) -> Json {
    let recording = std::fs::read_dir(out_dir)
        .expect("output folder")
        .map(|entry| entry.expect("entry").path())
        .find(|path| path.extension().is_some_and(|e| e == "ct"))
        .expect("a .ct file");
    let ct_print = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../codetracer-trace-format-nim")
        .join(format!("ct-print{}", std::env::consts::EXE_SUFFIX));
    let output = Command::new(ct_print)
        .arg("--full")
        .arg(recording)
        .output()
        .expect("run ct-print");
    assert!(output.status.success(), "{}", stderr(&output));
    serde_json::from_slice(&output.stdout).expect("ct-print writes JSON")
}

/// Compile and run the circuit with Circom's own calculator: signal name (as
/// in the `.sym` file, with `main.`) to value.
fn circom_witness(source: &Path, input_json: &str) -> BTreeMap<String, BigUint> {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = Command::new(default_compiler())
        .arg(source)
        .args(["--wasm", "--sym", "--O0", "-o"])
        .arg(dir.path())
        .output()
        .expect("run circom");
    assert!(output.status.success(), "{}", stderr(&output));

    let stem = source.file_stem().unwrap().to_str().unwrap();
    let js = dir.path().join(format!("{stem}_js"));
    let input = dir.path().join("input.json");
    let witness = dir.path().join("witness.wtns");
    std::fs::write(&input, input_json).unwrap();
    let output = Command::new("node")
        .arg(js.join("generate_witness.js"))
        .arg(js.join(format!("{stem}.wasm")))
        .args([&input, &witness])
        .output()
        .expect("run the witness calculator");
    assert!(output.status.success(), "{}", stderr(&output));

    // 12 bytes of header; section 1 is the field, section 2 the values.
    let data = std::fs::read(witness).unwrap();
    let size = u32::from_le_bytes(data[24..28].try_into().unwrap()) as usize;
    let values = &data[28 + size + 4 + 12..];
    let sym = std::fs::read_to_string(dir.path().join(format!("{stem}.sym"))).unwrap();
    sym.lines()
        .map(|line| {
            let parts: Vec<&str> = line.splitn(4, ',').collect();
            let index: usize = parts[0].parse().unwrap();
            let value = BigUint::from_bytes_le(&values[index * size..(index + 1) * size]);
            (parts[3].to_string(), value)
        })
        .collect()
}

/// Every number in a decoded value, named as in the `.sym` file.
fn leaves(name: &str, value: &Json, out: &mut Vec<(String, BigUint)>) {
    match value["kind"].as_str() {
        Some("Int") => {
            let i = value["i"].as_i64().expect("Int.i");
            let i = u64::try_from(i).unwrap_or_else(|_| panic!("`{name}` is negative: {i}"));
            out.push((name.to_string(), BigUint::from(i)));
        }
        Some("Bool") => {
            let bit = u8::from(value["text"] == "true");
            out.push((name.to_string(), BigUint::from(bit)));
        }
        Some("BigInt") => {
            assert_eq!(value["negative"], Json::Bool(false), "{value}");
            let hex = value["b_hex"].as_str().expect("BigInt.b_hex");
            let n = BigUint::parse_bytes(hex.as_bytes(), 16).expect("hex digits");
            out.push((name.to_string(), n));
        }
        Some("Sequence") => {
            for (i, item) in value["elements"].as_array().unwrap().iter().enumerate() {
                leaves(&format!("{name}[{i}]"), item, out);
            }
        }
        _ => panic!("`{name}` has an unexpected value: {value}"),
    }
}

/// The components of a circuit. The compiler names
/// anonymous ones `Template_<line>_<offset>`; the recording has no calls for
/// them.
fn component_paths(witness: &BTreeMap<String, BigUint>) -> Vec<String> {
    let mut paths = BTreeSet::new();
    for name in witness.keys() {
        let segments: Vec<&str> = name.split('.').collect();
        for end in 1..segments.len() {
            paths.insert(segments[..end].join("."));
        }
    }
    paths.into_iter().filter(|p| !is_anonymous(p)).collect()
}

fn is_anonymous(path: &str) -> bool {
    path.split('.').any(|segment| {
        let mut tail = segment.rsplit('_');
        let number = |part: Option<&str>| {
            part.is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        };
        number(tail.next()) && number(tail.next()) && tail.next().is_some()
    })
}

/// Every value the recording gives to a name, under the component it belongs
/// to. `calls` lists the components in the order of their calls.
fn recorded_values(doc: &Json, calls: &[&str]) -> Vec<(String, BigUint)> {
    let mut out = Vec::new();
    let mut stack: Vec<String> = Vec::new();
    let mut calls = calls.iter();
    for event in doc["events"].as_array().expect("events") {
        match event["kind"].as_str() {
            Some("call_entry") if event["function"] == "<toplevel>" => {
                stack.push("<toplevel>".to_string());
            }
            Some("call_entry") => {
                let path = calls.next().expect("a component for every call");
                stack.push(path.to_string());
                for arg in event["args"].as_array().expect("args") {
                    let name = format!("{path}.{}", arg["varname"].as_str().unwrap());
                    leaves(&name, &arg["value"], &mut out);
                }
            }
            Some("call_exit") => {
                stack.pop().expect("an open call");
            }
            Some("step") => {
                let path = stack.last().expect("a step inside a call");
                for var in event["vars"].as_array().into_iter().flatten() {
                    let name = format!("{path}.{}", var["varname"].as_str().unwrap());
                    leaves(&name, &var["value"], &mut out);
                }
            }
            _ => {}
        }
    }
    assert!(calls.next().is_none(), "a component has no call");
    out
}

/// Compare every signal of the circuit with Circom's witness. `calls` lists
/// the components in the order of their calls.
fn assert_values_match_circom(source: &Path, input_json: &str, extra: &[&str], calls: &[&str]) {
    let dir = tempfile::tempdir().expect("tempdir");
    let output = record(source, dir.path(), extra);
    assert!(output.status.success(), "{}", stderr(&output));
    let witness = circom_witness(source, input_json);

    let expected: BTreeSet<&str> = calls.iter().copied().collect();
    let paths = component_paths(&witness);
    let found: BTreeSet<&str> = paths.iter().map(String::as_str).collect();
    assert_eq!(found, expected, "components of the circuit");

    let mut seen = BTreeSet::new();
    let mut wrong = Vec::new();
    for (name, value) in recorded_values(&decode(dir.path()), calls) {
        if let Some(expected) = witness.get(&name) {
            if *expected != value {
                wrong.push(format!("{name}: recorded {value}, Circom has {expected}"));
            }
            seen.insert(name);
        }
    }
    for name in witness.keys() {
        if !seen.contains(name) && !is_anonymous(name) {
            wrong.push(format!("{name}: not in the recording"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

const UNCHECKED: &str = "The recorded values are not checked against a witness";

const START: &str = r#"{ "start": 0 }"#;

#[test]
fn values_beyond_64_bits_match_circom() {
    assert_values_match_circom(
        &program("large_values_test.circom"),
        START,
        &[],
        &["main", "main.cube"],
    );
}

#[test]
fn operator_order_and_assignment_forms_match_circom() {
    assert_values_match_circom(
        &program("operator_order_test.circom"),
        START,
        &[],
        &["main"],
    );
}

#[test]
fn operators_at_the_edges_of_the_field_match_circom() {
    assert_values_match_circom(
        &program("operator_edges_test.circom"),
        r#"{ "z": 0 }"#,
        &[],
        &["main"],
    );
}

#[test]
fn a_long_loop_runs_to_its_end() {
    assert_values_match_circom(&program("long_loop_test.circom"), START, &[], &["main"]);
}

#[test]
fn components_in_loops_and_anonymous_components_match_circom() {
    assert_values_match_circom(
        &program("nested_wiring_test.circom"),
        START,
        &[],
        &[
            "main",
            "main.rows[0]",
            "main.rows[1]",
            "main.rows[2]",
            "main.flag",
        ],
    );
}

fn default_compiler() -> String {
    std::env::var("CIRCOM_BIN").unwrap_or_else(|_| "circom".to_string())
}

/// Circom 2.2.3, under the name that test_tracer.rs uses too.
fn compiler_2_2() -> String {
    std::env::var("CIRCOM_2_2_BIN").unwrap_or_else(|_| "circom-bus".to_string())
}

/// Record a circuit with a compiler that compiles `other` in its place.
#[cfg(unix)]
fn record_with_other_compiler(circom: &str, text: &str, other: &str) -> (Output, Json) {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("circuit.circom");
    std::fs::write(&source, text).unwrap();
    let other_dir = dir.path().join("other");
    std::fs::create_dir(&other_dir).unwrap();
    std::fs::write(other_dir.join("circuit.circom"), other).unwrap();

    let script = dir.path().join("circom.sh");
    let command = format!(
        "#!/bin/sh\nshift\nexec {circom} {}/circuit.circom \"$@\"\n",
        other_dir.display()
    );
    std::fs::write(&script, command).unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();

    let out_dir = dir.path().join("out");
    let output = Command::new(env!("CARGO_BIN_EXE_codetracer-circom-recorder"))
        .arg("record")
        .arg(&source)
        .arg("--out-dir")
        .arg(&out_dir)
        .env("CIRCOM_BIN", &script)
        .output()
        .expect("run the recorder");
    (output, decode(&out_dir))
}

/// The recorder evaluates the source itself. When its result differs from
/// Circom's, it must not write the values.
#[cfg(unix)]
#[test]
fn values_that_differ_from_the_witness_are_refused() {
    let text = "pragma circom 2.0.0;\n\
                template Sum() {\n\
                signal input a;\n\
                signal output out;\n\
                out <== a + 3;\n\
                }\n\
                component main = Sum();\n";
    let (output, doc) =
        record_with_other_compiler(&default_compiler(), text, &text.replace("a + 3", "a + 4"));
    let error = stderr(&output);
    assert!(!output.status.success(), "{error}");
    assert!(
        error.contains("`main.out` (line 5): the recorder computed 3, Circom 4"),
        "{error}"
    );
    assert!(recorded_values(&doc, &[]).is_empty());
}

const INPUTS: &str = r#"{
    "a": [3, "-4", "340282366920938463463374607431768211456"],
    "b": ["5", 6, "0x7"],
    "d": 11
}"#;

#[test]
fn inputs_come_from_the_given_file() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("input.json");
    std::fs::write(&input, INPUTS).unwrap();
    assert_values_match_circom(
        &program("inputs_test.circom"),
        INPUTS,
        &["--input", input.to_str().unwrap()],
        &["main", "main.dot"],
    );
}

#[test]
fn a_recording_without_given_inputs_says_that_they_are_zero() {
    let dir = tempfile::tempdir().unwrap();
    let output = record(&program("inputs_test.circom"), dir.path(), &[]);
    assert!(!output.status.success(), "the circuit has no zero solution");
    let error = stderr(&output);
    assert!(error.contains("Assert Failed"), "{error}");
    assert!(
        error.contains("No --input file was given, so every input signal was 0"),
        "{error}"
    );
    let doc = decode(dir.path());
    let events = doc["events"].as_array().unwrap();
    assert!(
        events.iter().any(|e| e["kind"] == "io"
            && e["text"]
                .as_str()
                .is_some_and(|t| t.contains("every input signal was 0"))),
        "the recording must say it too"
    );
}

#[test]
fn a_wrong_input_file_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("input.json");
    std::fs::write(&input, r#"{"a": [1, 2, 3], "b": [1, 2, 3]}"#).unwrap();
    let out_dir = dir.path().join("out");
    let extra = ["--input", input.to_str().unwrap()];
    let output = record(&program("inputs_test.circom"), &out_dir, &extra);
    assert!(!output.status.success());
    let error = stderr(&output);
    assert!(error.contains("input signal `d` has no value"), "{error}");
}

/// Record a circuit given as text. The recording is `null` when none exists.
fn record_text(text: &str, input_json: Option<&str>) -> (Output, Json) {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("circuit.circom");
    std::fs::write(&source, text).unwrap();
    let input = dir.path().join("input.json");
    let mut extra = Vec::new();
    if let Some(json) = input_json {
        std::fs::write(&input, json).unwrap();
        extra.extend(["--input", input.to_str().unwrap()]);
    }
    let out_dir = dir.path().join("out");
    let output = record(&source, &out_dir, &extra);
    (output, decode(&out_dir))
}

/// The texts of the recording's messages.
fn messages(doc: &Json) -> Vec<&str> {
    let events = doc["events"].as_array().expect("events").iter();
    events
        .filter(|e| e["kind"] == "io")
        .filter_map(|e| e["text"].as_str())
        .collect()
}

/// The recorded values as `name=value`. A value that shows several times in a
/// row, as an argument and at the declaration, is listed once.
fn value_texts(doc: &Json, calls: &[&str]) -> Vec<String> {
    let mut values = recorded_values(doc, calls);
    values.dedup();
    let texts = values.iter();
    texts
        .map(|(name, value)| format!("{name}={value}"))
        .collect()
}

/// Circom 2.1.5 writes calculators that never run a main component without
/// inputs, so only the recorder can see that this constraint fails.
#[test]
fn a_failed_constraint_in_a_circuit_without_inputs_is_a_failure() {
    let text = "pragma circom 2.0.0;\n\
                template M() {\n\
                signal output o;\n\
                signal p;\n\
                p <-- 4;\n\
                o <== p * p;\n\
                p === 5;\n\
                }\n\
                component main = M();\n";
    let (output, doc) = record_text(text, None);
    let error = stderr(&output);
    assert!(!output.status.success(), "{error}");
    assert!(error.contains("line 7: lhs=4 != rhs=5"), "{error}");
    assert_eq!(value_texts(&doc, &["main"]), ["main.p=4", "main.o=16"]);
    let messages = messages(&doc);
    let failure = messages.last().expect("a message");
    assert!(failure.contains("Assert Failed"), "{messages:?}");
}

/// Reads `never`, which has no value: Circom takes it as 0, and the recorder
/// gives up there.
const UNASSIGNED_OUTPUT: &str = "pragma circom 2.0.0;\n\
    template A() {\n\
    signal input x;\n\
    signal output y;\n\
    signal output never;\n\
    y <== x + 3;\n\
    }\n\
    template M() {\n\
    signal input z;\n\
    signal output o;\n\
    signal output q;\n\
    component a = A();\n\
    a.x <== z;\n\
    o <== a.y;\n\
    q <== a.never;\n\
    o === z + 3;\n\
    }\n\
    component main = M();\n";

#[cfg(unix)]
#[test]
fn values_before_the_recorder_gives_up_are_checked() {
    let other = UNASSIGNED_OUTPUT
        .replace("x + 3", "x + 4")
        .replace("z + 3", "z + 4");
    let (output, doc) = record_with_other_compiler(&default_compiler(), UNASSIGNED_OUTPUT, &other);
    let error = stderr(&output);
    assert!(!output.status.success(), "{error}");
    assert!(
        error.contains("`main.a.y` (line 6): the recorder computed 3, Circom 4"),
        "{error}"
    );
    assert!(
        error.contains("circuit.circom:15: a signal is read before it has a value"),
        "{error}"
    );
    assert!(recorded_values(&doc, &[]).is_empty());
}

#[test]
fn circoms_failure_is_kept_when_the_recorder_gives_up() {
    let text = UNASSIGNED_OUTPUT.replace("o === z + 3", "o === 77");
    let (output, doc) = record_text(&text, Some(r#"{ "z": 3 }"#));
    let error = stderr(&output);
    assert!(!output.status.success(), "{error}");
    let messages = messages(&doc).join("\n");
    for text in [&error, &messages] {
        assert!(text.contains("Assert Failed"), "{text}");
        assert!(text.contains("Error in template M_1 line: 16"), "{text}");
        assert!(
            text.contains("a signal is read before it has a value"),
            "{text}"
        );
    }
    let values = value_texts(&doc, &["main", "main.a"]);
    assert!(values.contains(&"main.o=6".to_string()), "{values:?}");
}

#[test]
fn a_recording_says_when_its_inputs_were_zero() {
    let source = program("operator_edges_test.circom");
    let zero = "No --input file was given, so every input signal was 0";
    for given in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("input.json");
        std::fs::write(&input, r#"{ "z": 0 }"#).unwrap();
        let extra = ["--input", input.to_str().unwrap()];
        let output = record(&source, dir.path(), if given { &extra } else { &[] });
        assert!(output.status.success(), "{}", stderr(&output));
        let doc = decode(dir.path());
        let found = messages(&doc).iter().any(|m| m.contains(zero));
        assert_eq!(found, !given, "{:?}", messages(&doc));
    }
}

#[test]
fn a_recording_says_when_its_values_were_not_checked() {
    // Circom 2.1.5 does not run a main component without inputs, and a
    // calculator that divides by zero leaves no witness.
    let no_inputs = "pragma circom 2.0.0;\n\
                    template M() {\n\
                    signal output o;\n\
                    o <== 4;\n\
                    }\n\
                    component main = M();\n";
    let division = "pragma circom 2.0.0;\n\
                    template M() {\n\
                    signal input z;\n\
                    signal output o;\n\
                    o <-- 5 % z;\n\
                    }\n\
                    component main = M();\n";
    for (text, input) in [(no_inputs, None), (division, Some(r#"{ "z": 0 }"#))] {
        let (_, doc) = record_text(text, input);
        let messages = messages(&doc);
        assert!(
            messages.iter().any(|m| m.contains(UNCHECKED)),
            "{text}{messages:?}"
        );
    }
}

#[test]
fn a_failed_assertion_in_a_function_is_recorded() {
    let text = "pragma circom 2.0.0;\n\
                function low(x) {\n\
                assert(x < 3);\n\
                return x + 1;\n\
                }\n\
                function twice(x) {\n\
                return 2 * low(x);\n\
                }\n\
                template M() {\n\
                signal input a;\n\
                signal output p;\n\
                signal output o;\n\
                p <== a + 1;\n\
                o <-- CALL;\n\
                }\n\
                component main = M();\n";
    for call in ["low(a)", "twice(a)"] {
        let text = text.replace("CALL", call);
        let (output, doc) = record_text(&text, Some(r#"{ "a": 4 }"#));
        let error = stderr(&output);
        assert!(!output.status.success(), "{error}");
        assert!(error.contains("Error in function low_"), "{error}");
        assert!(!error.contains("another place"), "{error}");
        assert_eq!(value_texts(&doc, &["main"]), ["main.a=4", "main.p=5"]);
        let messages = messages(&doc);
        assert!(
            messages.contains(&"function low, line 3: the assertion does not hold"),
            "{messages:?}"
        );
        let steps = doc["events"].as_array().unwrap().iter();
        let last = steps.filter(|e| e["kind"] == "step").next_back().unwrap();
        assert_eq!(last["line"], 14, "the line of the call");
    }
}

#[test]
fn includes_are_read_as_circom_reads_them() {
    let dir = tempfile::tempdir().unwrap();
    for (name, add) in [("One", 1), ("Two", 2), ("Three", 3)] {
        let text = format!(
            "pragma circom 2.0.0;\ntemplate {name}() {{\nsignal input in;\n\
            signal output out;\nout <== in + {add};\n}}\n"
        );
        std::fs::write(dir.path().join(format!("{name}.circom")), text).unwrap();
    }
    let source = dir.path().join("main.circom");
    let text = "pragma circom 2.0.0;\n\
                /*\n\
                include \"missing.circom\";\n\
                */\n\
                // include \"missing.circom\";\n\
                include\t\"One.circom\";\n\
                include \"Two.circom\"; include /* no */ \"Three.circom\";\n\
                template M() {\n\
                signal input a;\n\
                signal output o;\n\
                component one = One();\n\
                component two = Two();\n\
                component three = Three();\n\
                one.in <== a;\n\
                two.in <== one.out;\n\
                three.in <== two.out;\n\
                o <== three.out;\n\
                log(\"include \", o);\n\
                }\n\
                component main = M();\n";
    std::fs::write(&source, text).unwrap();
    assert_values_match_circom(
        &source,
        r#"{ "a": 0 }"#,
        &[],
        &["main", "main.one", "main.two", "main.three"],
    );
}

/// `check` is declared first and fails last. The recording must hold what ran
/// in between.
#[test]
fn steps_before_a_failing_component_are_recorded() {
    let text = "pragma circom 2.0.0;\n\
                template Sq() {\n\
                signal input x;\n\
                signal output y;\n\
                y <== x * x;\n\
                }\n\
                template Check() {\n\
                signal input v;\n\
                v === 10;\n\
                }\n\
                template M() {\n\
                signal input z;\n\
                signal output o;\n\
                component check = Check();\n\
                component sq = Sq();\n\
                signal m;\n\
                m <== z + 1;\n\
                sq.x <== m;\n\
                o <== sq.y;\n\
                check.v <== o;\n\
                }\n\
                component main = M();\n";
    let (output, doc) = record_text(text, Some(r#"{ "z": 3 }"#));
    let error = stderr(&output);
    assert!(!output.status.success(), "{error}");
    let values = value_texts(&doc, &["main", "main.sq", "main.check"]);
    let expected = [
        "main.z=3",
        "main.sq.x=4",
        "main.sq.y=16",
        "main.m=4",
        "main.sq.x=4",
        "main.o=16",
        "main.check.v=16",
    ];
    assert_eq!(values, expected);
    assert!(messages(&doc).contains(&"line 9: lhs=16 != rhs=10"));
}

/// Circom strings have no escapes, so this one ends after the backslash.
#[test]
fn a_backslash_does_not_continue_a_string() {
    let text = "pragma circom 2.0.0;\n\
                template M() {\n\
                signal input z;\n\
                signal output o;\n\
                log(\"back\\\");\n\
                o <== z + 1;\n\
                log(\"end\");\n\
                }\n\
                component main = M();\n";
    let (output, doc) = record_text(text, Some(r#"{ "z": 3 }"#));
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(value_texts(&doc, &["main"]), ["main.z=3", "main.o=4"]);
}

/// All values of this circuit are 0, with a calculator that computed them and
/// with one that never ran.
const ALL_ZERO: &str = "pragma circom 2.0.0;\n\
    template M() {\n\
    signal output o;\n\
    o <== 0;\n\
    }\n\
    component main = M();\n";

#[test]
fn zeros_that_circom_computed_are_not_called_unchecked() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("circuit.circom");
    std::fs::write(&source, ALL_ZERO).unwrap();
    // Circom runs a main component without inputs since 2.1.6.
    for (compiler, unchecked) in [(default_compiler(), true), (compiler_2_2(), false)] {
        let out_dir = tempfile::tempdir().unwrap();
        let output = Command::new(env!("CARGO_BIN_EXE_codetracer-circom-recorder"))
            .arg("record")
            .arg(&source)
            .arg("--out-dir")
            .arg(out_dir.path())
            .env("CIRCOM_BIN", &compiler)
            .output()
            .expect("run the recorder");
        let error = stderr(&output);
        assert!(output.status.success(), "{error}");
        assert_eq!(error.contains(UNCHECKED), unchecked, "{compiler}: {error}");
        let doc = decode(out_dir.path());
        let messages = messages(&doc);
        let found = messages.iter().any(|m| m.contains(UNCHECKED));
        assert_eq!(found, unchecked, "{compiler}: {messages:?}");
        assert_eq!(value_texts(&doc, &["main"]), ["main.o=0"]);
    }
}

#[cfg(unix)]
#[test]
fn a_value_is_refused_where_circom_computed_only_zeros() {
    let text = ALL_ZERO.replace("o <== 0", "o <== 4");
    let (output, doc) = record_with_other_compiler(&compiler_2_2(), &text, ALL_ZERO);
    let error = stderr(&output);
    assert!(!output.status.success(), "{error}");
    assert!(
        error.contains("`main.o` (line 4): the recorder computed 4, Circom 0"),
        "{error}"
    );
    assert!(recorded_values(&doc, &[]).is_empty());
}

/// An input array of length 0 gives no input, so Circom 2.1.5 does not run
/// this circuit either.
#[test]
fn an_empty_input_array_counts_as_no_input() {
    let text = "pragma circom 2.0.0;\n\
                template M(n) {\n\
                signal input a[n];\n\
                signal output o;\n\
                o <== 4;\n\
                }\n\
                component main = M(0);\n";
    let (output, doc) = record_text(text, None);
    assert!(output.status.success(), "{}", stderr(&output));
    let messages = messages(&doc);
    assert_eq!(messages.len(), 1, "{messages:?}");
    assert!(messages[0].contains(UNCHECKED), "{messages:?}");
    assert_eq!(value_texts(&doc, &["main"]), ["main.o=4"]);
}

/// Circom removes comments before it reads strings, so this is one `log`.
#[test]
fn a_comment_between_two_strings_hides_the_code_in_it() {
    let text = "pragma circom 2.0.0;\n\
                template M() {\n\
                signal input z;\n\
                signal output o;\n\
                var v = 1;\n\
                log(\"/* a\"); v = 2; log(\"b */\");\n\
                o <== z + v;\n\
                }\n\
                component main = M();\n";
    let (output, doc) = record_text(text, Some(r#"{ "z": 3 }"#));
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        value_texts(&doc, &["main"]),
        ["main.z=3", "main.v=1", "main.o=4"]
    );
}
