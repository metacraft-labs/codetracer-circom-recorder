//! Tracer implementation for Circom circuits.
//!
//! Compiles a Circom source file using the `circom` compiler, runs the
//! generated WASM witness calculator via Wasmtime, extracts signal values
//! from the witness, and emits CodeTracer trace events.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use codetracer_trace_types::{
    EventLogKind, FunctionId, Line, TypeId, TypeKind, ValueRecord, NONE_VALUE,
};
use codetracer_trace_writer_nim::trace_writer::TraceWriter;
use codetracer_trace_writer_nim::NimTraceWriter;

use crate::line_counts::{line_counted_writer, source_line_count, LineCountedPaths};
use eyre::{eyre, Context, Result};
use num_bigint::BigUint;
use wasmtime::{Caller, Engine, Func, Linker, Module, Store, Val};

use crate::cpp_witness;
use crate::evaluator::{
    self as eval_mod, Bus as EBus, Component, EvalContext, EvalEvent, EvalEventKind, EvalResult,
    Function as EFunction, MainComponent, Stop, Template as ETemplate, Value,
};
use crate::field::Field;
use crate::includes::{self, SourceFile};
use crate::inputs::parse_inputs;
use crate::recording_files;
use crate::signal_hierarchy::SignalPath;

/// Convert a wasmtime error to an eyre error.
/// Wasmtime's Error type doesn't implement std::error::Error,
/// so we convert through its Display impl.
fn wasm_err(e: wasmtime::Error) -> eyre::Report {
    eyre!("{}", e)
}

/// Prefer the Circom calculator's own error text when a WASM callback
/// trapped; wasmtime's Display otherwise hides `Assert Failed`.
fn witness_trap_err(store: &Store<WitnessRuntime>, e: wasmtime::Error) -> eyre::Report {
    if store.data().error_code.is_some() && !store.data().error_text.is_empty() {
        eyre!("{}", store.data().error_text.trim_end())
    } else {
        wasm_err(e)
    }
}

// ---------------------------------------------------------------------------
// Circom witness calculator (real implementation via Wasmtime)
// ---------------------------------------------------------------------------

/// A signal entry parsed from the .sym file.
#[derive(Debug, Clone)]
struct SymbolEntry {
    /// Witness index for this signal.
    witness_index: usize,
    /// Signal name without the "main." prefix (e.g. "a", "out").
    name: String,
    /// Full qualified name (e.g. "main.a").
    full_name: String,
}

/// Parse a .sym file produced by `circom --sym`.
///
/// Format: `witness_index,constraint_index,component_index,signal_name`
fn parse_sym_file(sym_path: &Path) -> Result<Vec<SymbolEntry>> {
    let content = std::fs::read_to_string(sym_path)
        .with_context(|| format!("failed to read .sym file: {}", sym_path.display()))?;

    let mut entries = Vec::new();
    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let parts: Vec<&str> = line.splitn(4, ',').collect();
        if parts.len() < 4 {
            continue;
        }
        let witness_index: usize = parts[0]
            .parse()
            .with_context(|| format!("invalid witness index in .sym line: {line}"))?;
        let full_name = parts[3].to_string();
        // Strip "main." prefix for display.
        let name = full_name
            .strip_prefix("main.")
            .unwrap_or(&full_name)
            .to_string();
        entries.push(SymbolEntry {
            witness_index,
            name,
            full_name,
        });
    }
    Ok(entries)
}

/// Parse a signal name into a hierarchical `SignalPath`.
///
/// This handles:
/// - Simple signals: `"main.out"` -> `["main", "out"]`
/// - Sub-component signals: `"main.adder.out"` -> `["main", "adder", "out"]`
/// - Array signals: `"main.values[0]"` -> `["main", "values[0]"]`
/// - Combined: `"main.comp.arr[3]"` -> `["main", "comp", "arr[3]"]`
pub fn parse_signal_hierarchy(name: &str) -> SignalPath {
    SignalPath::parse(name)
}

/// FNV-1a hash (64-bit) matching Circom's JavaScript implementation.
///
/// Used to hash signal names for `setInputSignal(hMSB, hLSB, index)`.
fn fnv_hash(name: &str) -> u64 {
    let mut hash: u64 = 0xCBF2_9CE4_8422_2325;
    for byte in name.bytes() {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x0100_0000_01B3);
    }
    hash
}

/// Helper to call a WASM function that takes no args and returns one i32.
fn call_i32<T>(func: &Func, store: &mut Store<T>) -> Result<i32> {
    let mut results = [Val::I32(0)];
    func.call(store, &[], &mut results).map_err(wasm_err)?;
    match results[0] {
        Val::I32(v) => Ok(v),
        _ => Err(eyre!("expected i32 return value")),
    }
}

#[derive(Default)]
struct WitnessRuntime {
    log_buffer: String,
    logs: Vec<String>,
    error_code: Option<i32>,
    error_text: String,
}

const ZERO_INPUTS: &str = "No --input file was given, so every input signal was 0. \
                           A correct circuit can fail with these values.";

/// The `exceptionHandler` code of a failed `===` or `assert`.
const ASSERT_FAILED: i32 = 4;

/// Circom WASM `exceptionHandler` codes, matching the generated JS calculator.
fn wasm_exception_label(code: i32) -> &'static str {
    match code {
        1 => "Signal not found.\n",
        2 => "Too many signals set.\n",
        3 => "Signal already set.\n",
        4 => "Assert Failed.\n",
        5 => "Not enough memory.\n",
        6 => "Input signal array access exceeds the size.\n",
        _ => "Unknown error.\n",
    }
}

struct WitnessCalculation {
    /// Every signal value. After a failed assertion: the values computed
    /// before it, and 0 for the rest.
    witness: Vec<BigUint>,
    logs: Vec<String>,
    error: Option<String>,
    /// Whether the calculator ran the main component. Those that Circom wrote
    /// before 2.1.6 do not when it has no inputs, and report every value as 0.
    ran_main: bool,
}

fn take_witness_logs(store: Store<WitnessRuntime>) -> (Vec<String>, Option<i32>, String) {
    let mut runtime = store.into_data();
    if !runtime.log_buffer.is_empty() {
        runtime.logs.push(runtime.log_buffer);
    }
    (runtime.logs, runtime.error_code, runtime.error_text)
}

fn read_message_from_caller(caller: &mut Caller<'_, WitnessRuntime>) -> Option<String> {
    let get_message_char = caller
        .get_export("getMessageChar")
        .and_then(|export| export.into_func())?;

    let mut message = String::new();
    loop {
        let mut results = [Val::I32(0)];
        get_message_char
            .call(&mut *caller, &[], &mut results)
            .ok()?;
        let ch = results[0].unwrap_i32();
        if ch == 0 {
            break;
        }
        message.push(char::from_u32(ch as u32).unwrap_or(char::REPLACEMENT_CHARACTER));
    }
    Some(message)
}

fn shared_rw_memory_value_from_caller(caller: &mut Caller<'_, WitnessRuntime>) -> Option<BigUint> {
    let get_field_num_len32 = caller
        .get_export("getFieldNumLen32")
        .and_then(|export| export.into_func())?;
    let read_shared_rw_memory = caller
        .get_export("readSharedRWMemory")
        .and_then(|export| export.into_func())?;

    let mut n32_result = [Val::I32(0)];
    get_field_num_len32
        .call(&mut *caller, &[], &mut n32_result)
        .ok()?;
    let n32 = n32_result[0].unwrap_i32() as usize;

    let mut limbs = vec![0u32; n32];
    for (j, limb) in limbs.iter_mut().enumerate() {
        let mut results = [Val::I32(0)];
        read_shared_rw_memory
            .call(&mut *caller, &[Val::I32(j as i32)], &mut results)
            .ok()?;
        *limb = results[0].unwrap_i32() as u32;
    }

    Some(from_array32_le(&limbs))
}

fn append_log_part(runtime: &mut WitnessRuntime, part: &str) {
    if !runtime.log_buffer.is_empty() {
        runtime.log_buffer.push(' ');
    }
    runtime.log_buffer.push_str(part);
}

/// Run the circom WASM witness generator and return all witness values and
/// `log()` directive output captured through the generated runtime callbacks.
///
/// Circom `log()` is documented as witness-generation debug output:
/// https://docs.circom.io/circom-language/code-quality/debugging-operations/
///
/// This implements the same protocol as Circom's JavaScript witness_calculator:
/// 1. Load the WASM module via Wasmtime
/// 2. Call `init(0)` to initialize
/// 3. For each input signal, hash the name, write values to shared memory,
///    and call `setInputSignal(hMSB, hLSB, index)`
/// 4. Read back all witness values via `getWitness(i)` + `readSharedRWMemory(j)`
#[allow(clippy::needless_range_loop)]
fn calculate_witness(
    wasm_path: &Path,
    inputs: &HashMap<String, Vec<String>>,
) -> Result<WitnessCalculation> {
    let wasm_bytes = std::fs::read(wasm_path)
        .with_context(|| format!("failed to read WASM file: {}", wasm_path.display()))?;

    let engine = Engine::default();
    let module = Module::new(&engine, &wasm_bytes).map_err(wasm_err)?;

    let mut store = Store::new(&engine, WitnessRuntime::default());
    let mut linker = Linker::new(&engine);

    // Register runtime callbacks that the circom WASM module imports.
    linker
        .func_wrap(
            "runtime",
            "exceptionHandler",
            |mut caller: Caller<'_, WitnessRuntime>, code: i32| -> Result<(), wasmtime::Error> {
                let detail = caller.data().error_text.clone();
                let msg = format!("{}{}", wasm_exception_label(code), detail);
                {
                    let runtime = caller.data_mut();
                    runtime.error_code = Some(code);
                    runtime.error_text = msg.clone();
                }
                Err(wasmtime::Error::msg(msg))
            },
        )
        .map_err(wasm_err)?;
    linker
        .func_wrap(
            "runtime",
            "printErrorMessage",
            |mut caller: Caller<'_, WitnessRuntime>| {
                if let Some(message) = read_message_from_caller(&mut caller) {
                    let runtime = caller.data_mut();
                    runtime.error_text.push_str(&message);
                    runtime.error_text.push('\n');
                }
            },
        )
        .map_err(wasm_err)?;
    linker
        .func_wrap(
            "runtime",
            "writeBufferMessage",
            |mut caller: Caller<'_, WitnessRuntime>| {
                if let Some(message) = read_message_from_caller(&mut caller) {
                    if message == "\n" {
                        let runtime = caller.data_mut();
                        if !runtime.log_buffer.is_empty() {
                            runtime.logs.push(std::mem::take(&mut runtime.log_buffer));
                        }
                    } else {
                        append_log_part(caller.data_mut(), &message);
                    }
                }
            },
        )
        .map_err(wasm_err)?;
    linker
        .func_wrap(
            "runtime",
            "showSharedRWMemory",
            |mut caller: Caller<'_, WitnessRuntime>| {
                if let Some(value) = shared_rw_memory_value_from_caller(&mut caller) {
                    append_log_part(caller.data_mut(), &value.to_string());
                }
            },
        )
        .map_err(wasm_err)?;

    let instance = linker.instantiate(&mut store, &module).map_err(wasm_err)?;

    // Get exported functions.
    let mut get_fn = |name: &str| -> Result<Func> {
        instance
            .get_func(&mut store, name)
            .ok_or_else(|| eyre!("missing WASM export: {name}"))
    };

    let get_version = get_fn("getVersion")?;
    // Old calculators do not export these two.
    let get_minor_version = get_fn("getMinorVersion");
    let get_patch_version = get_fn("getPatchVersion");
    let get_field_num_len32 = get_fn("getFieldNumLen32")?;
    let get_witness_size = get_fn("getWitnessSize")?;
    let init = get_fn("init")?;
    let get_input_signal_size = get_fn("getInputSignalSize")?;
    let set_input_signal = get_fn("setInputSignal")?;
    let get_witness = get_fn("getWitness")?;
    let read_shared_rw_memory = get_fn("readSharedRWMemory")?;
    let write_shared_rw_memory = get_fn("writeSharedRWMemory")?;
    let get_input_size = get_fn("getInputSize")?;
    let get_raw_prime = get_fn("getRawPrime")?;

    // Query field parameters.
    let mut version = (call_i32(&get_version, &mut store)?, 0, 0);
    if let (Ok(minor), Ok(patch)) = (get_minor_version, get_patch_version) {
        version.1 = call_i32(&minor, &mut store)?;
        version.2 = call_i32(&patch, &mut store)?;
    }
    let n32 = call_i32(&get_field_num_len32, &mut store)? as usize;
    let witness_size = call_i32(&get_witness_size, &mut store)? as usize;
    let total_input_size = call_i32(&get_input_size, &mut store)? as usize;
    let ran_main = total_input_size > 0 || version >= (2, 1, 6);

    eprintln!(
        "WASM witness calculator: n32={}, witness_size={}, total_inputs={}",
        n32, witness_size, total_input_size
    );

    // Get the prime to normalize inputs.
    get_raw_prime
        .call(&mut store, &[], &mut [])
        .map_err(wasm_err)?;
    let mut prime_arr = vec![0u32; n32];
    for j in 0..n32 {
        let mut results = [Val::I32(0)];
        read_shared_rw_memory
            .call(&mut store, &[Val::I32(j as i32)], &mut results)
            .map_err(wasm_err)?;
        prime_arr[j] = results[0].unwrap_i32() as u32;
    }
    let prime = from_array32_le(&prime_arr);
    eprintln!("Circuit prime: {}", prime);
    if prime != *Field::default().prime() {
        // The evaluator computes modulo the bn128 prime.
        return Err(eyre!("unsupported circuit prime {prime}"));
    }

    let read_witness = |store: &mut Store<WitnessRuntime>| -> Result<Vec<BigUint>> {
        let mut witness = Vec::with_capacity(witness_size);
        for i in 0..witness_size {
            get_witness
                .call(&mut *store, &[Val::I32(i as i32)], &mut [])
                .map_err(wasm_err)?;
            let mut arr = vec![0u32; n32];
            for (j, limb) in arr.iter_mut().enumerate() {
                let mut results = [Val::I32(0)];
                read_shared_rw_memory
                    .call(&mut *store, &[Val::I32(j as i32)], &mut results)
                    .map_err(wasm_err)?;
                *limb = results[0].unwrap_i32() as u32;
            }
            witness.push(from_array32_le(&arr));
        }
        Ok(witness)
    };
    let failed = |mut store: Store<WitnessRuntime>, e: wasmtime::Error| {
        let is_assertion = store.data().error_code == Some(ASSERT_FAILED);
        let msg = format!("{}", witness_trap_err(&store, e));
        let witness = if is_assertion {
            read_witness(&mut store)?
        } else {
            Vec::new()
        };
        let (logs, _, _) = take_witness_logs(store);
        Ok(WitnessCalculation {
            witness,
            logs,
            error: Some(msg.trim_end().to_string()),
            ran_main: true,
        })
    };

    // Initialize the witness calculator.
    if let Err(e) = init.call(&mut store, &[Val::I32(0)], &mut []) {
        return failed(store, e);
    }

    // Set input signals.
    let mut input_counter = 0usize;
    for (signal_name, values) in inputs {
        let h = fnv_hash(signal_name);
        let h_msb = (h >> 32) as i32;
        let h_lsb = (h & 0xFFFF_FFFF) as i32;

        let mut results = [Val::I32(0)];
        get_input_signal_size
            .call(
                &mut store,
                &[Val::I32(h_msb), Val::I32(h_lsb)],
                &mut results,
            )
            .map_err(wasm_err)?;
        let signal_size_i32 = results[0].unwrap_i32();
        if signal_size_i32 < 0 {
            return Err(eyre!("Signal '{}' not found", signal_name));
        }
        let signal_size = signal_size_i32 as usize;

        if values.len() != signal_size {
            return Err(eyre!(
                "Signal '{}' expects {} values, got {}",
                signal_name,
                signal_size,
                values.len()
            ));
        }

        for (i, val_str) in values.iter().enumerate() {
            let val: BigUint = val_str.parse().with_context(|| {
                format!("invalid input value for signal '{signal_name}': {val_str}")
            })?;
            let val = val % &prime;
            let arr = to_array32_le(&val, n32);

            for j in 0..n32 {
                write_shared_rw_memory
                    .call(
                        &mut store,
                        &[Val::I32(j as i32), Val::I32(arr[j] as i32)],
                        &mut [],
                    )
                    .map_err(wasm_err)?;
            }

            if let Err(e) = set_input_signal.call(
                &mut store,
                &[Val::I32(h_msb), Val::I32(h_lsb), Val::I32(i as i32)],
                &mut [],
            ) {
                return failed(store, e);
            }
            input_counter += 1;
        }
    }

    if input_counter < total_input_size {
        return Err(eyre!(
            "Not all inputs set: {} out of {}",
            input_counter,
            total_input_size
        ));
    }

    let witness = read_witness(&mut store)?;
    let (logs, _, _) = take_witness_logs(store);
    Ok(WitnessCalculation {
        witness,
        logs,
        error: None,
        ran_main,
    })
}

/// Convert little-endian u32 limbs to BigUint.
///
/// The WASM shared memory stores field elements as u32 limbs in
/// little-endian order (limb 0 = least significant).
fn from_array32_le(arr: &[u32]) -> BigUint {
    let mut bytes = Vec::with_capacity(arr.len() * 4);
    for &limb in arr {
        bytes.extend_from_slice(&limb.to_le_bytes());
    }
    BigUint::from_bytes_le(&bytes)
}

/// Convert BigUint to little-endian u32 limbs of given size.
fn to_array32_le(val: &BigUint, size: usize) -> Vec<u32> {
    let bytes = val.to_bytes_le();
    let mut result = vec![0u32; size];
    for (i, chunk) in bytes.chunks(4).enumerate() {
        if i >= size {
            break;
        }
        let mut buf = [0u8; 4];
        buf[..chunk.len()].copy_from_slice(chunk);
        result[i] = u32::from_le_bytes(buf);
    }
    result
}

// ---------------------------------------------------------------------------
// Circom source parser helpers (kept for source-line mapping in trace events)
// ---------------------------------------------------------------------------

/// A parsed signal declaration.
#[derive(Debug, Clone)]
#[allow(dead_code)]
struct SignalDecl {
    /// Signal name (e.g. "a", "out").
    name: String,
    /// Signal kind: input, output, or intermediate.
    kind: SignalKind,
    /// 1-based line number where this declaration appears.
    line: u32,
}

/// Kind of a Circom signal.
#[derive(Debug, Clone, PartialEq)]
enum SignalKind {
    Input,
    Output,
    Intermediate,
}

/// A parsed signal assignment (`signal <== expression`).
#[derive(Debug, Clone)]
struct SignalAssignment {
    /// Target signal name.
    target: String,
    /// 1-based line number where this assignment appears.
    line: u32,
}

/// A parsed component instantiation (`component name = Template(...)`).
#[derive(Debug, Clone, PartialEq, Eq)]
struct ComponentInstance {
    /// Component instance name relative to `main` (e.g. `adder`).
    name: String,
    /// Template being instantiated (e.g. `Adder`).
    template_name: String,
    /// 1-based line number where the component is instantiated.
    line: u32,
    /// Name of the template body this component is declared inside, or
    /// `None` if it appears at file scope (i.e. `component main = ...`).
    /// Used to build the nesting tree so the recorder can emit
    /// `register_call` events in nesting order (root → leaf) rather than
    /// in raw source-line order.  Required to surface a 3-deep template
    /// chain (`NestedTemplate -> Middle -> Inner`) as three calls in
    /// nesting order — see
    /// `tests/test_tracer.rs::test_nested_template_test_three_deep_call_sequence`.
    parent_template: Option<String>,
}

/// A parsed template definition.
#[derive(Debug, Clone)]
struct TemplateDef {
    /// Template name.
    name: String,
    /// 1-based line number of the `template` keyword.
    line: u32,
    /// Names of `signal input` declarations inside this template, in source
    /// order.  Used as the formal-parameter list when staging `register_call`
    /// arguments through `writer.arg(name, value)` (audit checklist (c)).
    /// Circom templates do not have a conventional parameter list at the AST
    /// level for their *signal* inputs (only their generic `template T(N)`
    /// numeric parameters do, and those are compile-time); the recorder
    /// surfaces the input-signal names because they are the analogue users
    /// see in the calltrace pane (`adder.a`, `adder.b` etc.).
    input_signals: Vec<String>,
}

// ---------------------------------------------------------------------------
// The main tracer
// ---------------------------------------------------------------------------

/// The main tracer struct that captures Circom execution traces.
pub struct CircomTracer {
    writer: Box<NimTraceWriter>,
    /// Field element type id (registered once).
    field_type_id: Option<codetracer_trace_types::TypeId>,
    bool_type_id: Option<codetracer_trace_types::TypeId>,
    paths: LineCountedPaths,
    bus_type_ids: HashMap<String, TypeId>,
    out_dir: PathBuf,
    /// The texts for the `files/` folder.
    carried: Vec<recording_files::Text>,
}

impl CircomTracer {
    /// Trace a Circom circuit and write CodeTracer output files.
    ///
    /// 1. Compiles the .circom source using the `circom` CLI to produce
    ///    a WASM witness generator and a .sym symbol table.
    /// 2. Runs the WASM witness generator via Wasmtime to compute all signal values.
    /// 3. Maps signal names to witness values using the .sym file.
    /// 4. Emits Step, Call, Return, and Value trace events at the correct source lines.
    ///
    /// The output format is fixed to CTFS — see
    /// `Recorder-CLI-Conventions.md` §4 in `codetracer-specs`.  Use
    /// `ct print` (from `codetracer-trace-format-nim`) to convert the
    /// produced bundle to JSON or other text forms.
    pub fn trace_program(source_path: &Path, source_code: &str, out_dir: &Path) -> Result<()> {
        Self::trace_program_with_backend(source_path, source_code, out_dir, false, &[], None)
    }

    /// Trace using the C++ witness generator backend (faster for large circuits).
    pub fn trace_program_cpp(source_path: &Path, source_code: &str, out_dir: &Path) -> Result<()> {
        Self::trace_program_with_backend(source_path, source_code, out_dir, true, &[], None)
    }

    pub fn trace_program_with_libs(
        source_path: &Path,
        source_code: &str,
        out_dir: &Path,
        use_cpp: bool,
        libs: &[std::path::PathBuf],
        inputs: Option<&str>,
    ) -> Result<()> {
        Self::trace_program_with_backend(source_path, source_code, out_dir, use_cpp, libs, inputs)
    }

    fn trace_program_with_backend(
        source_path: &Path,
        source_code: &str,
        out_dir: &Path,
        use_cpp: bool,
        libs: &[std::path::PathBuf],
        inputs: Option<&str>,
    ) -> Result<()> {
        // CTFS-only.  Pre-2026-05-08 the recorder accepted a format
        // parameter (`TraceEventsFileFormat::{Json,Binary,Ctfs}`) and the
        // CLI exposed a `--format` flag.  The convention now mandates
        // CTFS exclusively.
        let source_files = includes::load_program(source_path, libs)?;
        let is_linked = is_behind_link(source_path);
        // Without links, as in the list: Circom looks for the includes beside
        // the path it is given.
        // The main file can be a link to a file in any folder. When Circom
        // accepts it, it is recorded as that file, text included: the user
        // named it.
        let source_path = source_files[0].path.as_path();

        // -- 1. Compile the Circom source --------------------------------------------------
        let compile_dir = tempfile::tempdir()
            .with_context(|| "failed to create temp dir for circom compilation")?;
        let compiled = compile_circuit(source_path, compile_dir.path(), use_cpp, libs);
        // Which files belong to a circuit that Circom did not compile is not
        // known: then the recording lists and carries the main file only.
        let (listed, left_out) = match &compiled {
            Ok(()) => (&source_files[..], &[][..]),
            Err(_) => source_files.split_at(1),
        };
        // Behind a link, a file that is no circuit can be any file.
        let without_text = compiled.is_err() && is_linked;
        let carried = if without_text {
            Vec::new()
        } else {
            recording_files::take(listed)
        };
        recording_files::remove_earlier(out_dir, &source_files)?;
        let mut tracer = Self::start_trace(source_path, source_code, out_dir, listed, carried)?;
        if let Err(failure) = compiled {
            let mut recorded = failure.for_recording(&source_files);
            if without_text {
                let warning = "The recording does not carry the main file's text: Circom did not \
                               compile it, and its path has a link.";
                eprintln!("Warning: {warning}");
                recorded.push_str(&format!("\n{warning}"));
            }
            if !left_out.is_empty() {
                let mut warning = "The recording has the main file only, and not:".to_string();
                for file in left_out {
                    warning.push_str(&format!("\n  {}", recording_files::shown(&file.path)));
                }
                eprintln!("Warning: {warning}");
                recorded.push_str(&format!("\n{warning}"));
            }
            tracer.finish_with_error("circom_compile_error", &recorded)?;
            return Err(eyre!(failure.message));
        }
        eprintln!("Circom compilation succeeded");

        // Find the generated files. The WASM goes into <stem>_js/<stem>.wasm.
        let stem = source_path
            .file_stem()
            .ok_or_else(|| eyre!("source path has no file stem"))?
            .to_string_lossy();
        let wasm_path = compile_dir
            .path()
            .join(format!("{stem}_js"))
            .join(format!("{stem}.wasm"));
        let sym_path = compile_dir.path().join(format!("{stem}.sym"));
        for (path, what) in [(&wasm_path, "WASM"), (&sym_path, ".sym")] {
            if !path.exists() {
                let msg = format!(
                    "circom did not produce expected {what} file: {}",
                    path.display()
                );
                tracer.finish_with_error("wasm_witness_error", &msg)?;
                return Err(eyre!(msg));
            }
        }

        // -- 2. Parse the .sym file -------------------------------------------------------
        let symbols = match parse_sym_file(&sym_path) {
            Ok(symbols) => symbols,
            Err(err) => {
                let msg = format!("failed to parse circom .sym witness map: {err}");
                tracer.finish_with_error("wasm_witness_error", &msg)?;
                return Err(eyre!(msg));
            }
        };
        eprintln!("Parsed {} symbols from .sym file", symbols.len());

        // -- 3. Parse the program and prepare the inputs ----------------------------------
        let program = match Program::parse(&source_files) {
            Ok(program) => program,
            Err(err) => {
                let msg = format!("{err}");
                tracer.finish_with_error("recorder_error", &msg)?;
                return Err(err);
            }
        };
        let main_inputs = match program.main_inputs(inputs) {
            Ok(inputs) => inputs,
            Err(err) => {
                let msg = format!("{err:#}");
                tracer.finish_with_error("input_error", &msg)?;
                return Err(eyre!(msg));
            }
        };
        // The calculators take an array or a bus as one flat list. An
        // empty one is left out: given only that, the C++ ones never start.
        let witness_inputs: HashMap<String, Vec<String>> = main_inputs
            .iter()
            .map(|(name, value)| {
                let leaves = eval_mod::value_leaves(name, value);
                let values = leaves.iter().map(|(_, v)| v.to_string()).collect();
                (name.clone(), values)
            })
            .filter(|(_, values): &(_, Vec<_>)| !values.is_empty())
            .collect();
        let zero_inputs = inputs.is_none() && !witness_inputs.is_empty();
        if zero_inputs {
            eprintln!("Warning: {ZERO_INPUTS}");
        }

        // -- 4. Run the witness generator -------------------------------------------------
        let calculation = if use_cpp {
            let binary = match cpp_witness::compile_cpp_witness(compile_dir.path(), &stem) {
                Ok(binary) => binary,
                Err(err) => {
                    let msg = format!("C++ witness generator compilation failed: {err}");
                    tracer.finish_with_error("cpp_witness_error", &msg)?;
                    return Err(eyre!(msg));
                }
            };
            let input_json = compile_dir.path().join("input.json");
            let wtns_path = compile_dir.path().join("witness.wtns");
            if let Err(err) = cpp_witness::write_input_json(&input_json, &witness_inputs) {
                let msg = format!("failed to write C++ witness input JSON: {err}");
                tracer.finish_with_error("cpp_witness_error", &msg)?;
                return Err(eyre!(msg));
            }
            cpp_witness::run_cpp_witness(&binary, &input_json, &wtns_path)
                .map(|witness| WitnessCalculation {
                    witness,
                    logs: Vec::new(),
                    error: None,
                    // The C++ calculators run it with and without inputs.
                    ran_main: true,
                })
                .map_err(|err| eyre!("C++ witness generator failed: {err}"))
        } else {
            calculate_witness(&wasm_path, &witness_inputs)
        };
        let mut calculation = calculation.unwrap_or_else(|err| WitnessCalculation {
            witness: Vec::new(),
            logs: Vec::new(),
            error: Some(format!("{err}")),
            ran_main: true,
        });
        eprintln!(
            "Computed witness with {} elements",
            calculation.witness.len()
        );
        if let (true, Some(error)) = (zero_inputs, &mut calculation.error) {
            error.push_str(&format!("\n{ZERO_INPUTS}"));
        }
        tracer.emit_circom_logs(&calculation.logs);
        if zero_inputs {
            tracer.emit_notice(ZERO_INPUTS);
        }

        // -- 5. Emit trace events --------------------------------------------------------
        let result = tracer.emit_source_trace(
            source_path,
            source_code,
            &program,
            &main_inputs,
            &symbols,
            &calculation,
        );
        match result {
            Ok(None) => {}
            Ok(Some(failure)) => calculation.error = Some(failure),
            Err(err) => {
                let msg = format!("{err}");
                tracer.finish_with_error("recorder_error", &msg)?;
                return Err(err);
            }
        }

        // Close the <toplevel> call that start() opened.
        TraceWriter::register_return(&mut *tracer.writer, NONE_VALUE);

        // -- 6. Finish writing -----------------------------------------------------------
        if let Some(msg) = &calculation.error {
            TraceWriter::register_special_event(
                &mut *tracer.writer,
                EventLogKind::Error,
                "witness_error",
                msg,
            );
        }
        tracer.finish_trace()?;

        if let Some(msg) = calculation.error {
            return Err(eyre!(msg));
        }
        Ok(())
    }

    fn start_trace(
        source_path: &Path,
        source_code: &str,
        out_dir: &Path,
        source_files: &[SourceFile],
        carried: Vec<recording_files::Text>,
    ) -> Result<Self> {
        // CTFS-only.  Pre-2026-05-08 this method accepted a
        // `TraceEventsFileFormat` parameter and switched the events
        // filename on it; now it pins to the canonical CTFS multi-stream
        // container.
        std::fs::create_dir_all(out_dir)
            .with_context(|| format!("cannot create output dir: {}", out_dir.display()))?;

        let events_path = out_dir.join("trace.bin");

        let program_str = source_path.to_string_lossy();
        let mut tracer = CircomTracer {
            writer: Box::new(line_counted_writer(&program_str, &events_path)?),
            field_type_id: None,
            bool_type_id: None,
            paths: LineCountedPaths::default(),
            bus_type_ids: HashMap::new(),
            out_dir: out_dir.to_path_buf(),
            carried,
        };

        // The recording names every source file of the circuit, not only the
        // entrypoint.
        if source_files.is_empty() {
            tracer
                .paths
                .register(&mut tracer.writer, source_path, source_code)?;
        } else {
            for file in source_files {
                tracer
                    .paths
                    .register(&mut tracer.writer, &file.path, &file.text)?;
            }
        }

        TraceWriter::start(&mut *tracer.writer, source_path, Line(1));

        // ``start`` opens the depth-0 ``<toplevel>`` frame itself, which is
        // what the comments throughout this recorder and the EVM recorder
        // already assumed.  The depth-tracking semantics documented in commit
        // 9f4bb20 are unchanged: the main template's steps remain at depth 0
        // inside that frame (its Call is intentionally skipped, see
        // ``emit_template_fns``), sub-components nest at depth 1+, and the
        // closing ``register_return`` in write_trace closes it back out.

        let field_type_id =
            TraceWriter::ensure_type_id(&mut *tracer.writer, TypeKind::Int, "field");
        tracer.field_type_id = Some(field_type_id);
        let bool_type_id = TraceWriter::ensure_type_id(&mut *tracer.writer, TypeKind::Bool, "bool");
        tracer.bool_type_id = Some(bool_type_id);

        Ok(tracer)
    }

    fn finish_trace(&mut self) -> Result<()> {
        recording_files::write(&self.out_dir, &self.carried);
        TraceWriter::finish_writing_trace_events(&mut *self.writer).map_err(|e| eyre!("{e}"))?;
        self.writer
            .write_meta_dat("codetracer-circom-recorder")
            .map_err(|e| eyre!("{e}"))?;
        self.writer.close().map_err(|e| eyre!("{e}"))?;
        Ok(())
    }

    fn finish_with_error(&mut self, metadata: &str, message: &str) -> Result<()> {
        TraceWriter::register_special_event(
            &mut *self.writer,
            EventLogKind::Error,
            metadata,
            message,
        );
        TraceWriter::register_return(&mut *self.writer, NONE_VALUE);
        self.finish_trace()
    }

    /// Say something about the recording as a whole, inside it.
    fn emit_notice(&mut self, text: &str) {
        TraceWriter::register_special_event(
            &mut *self.writer,
            EventLogKind::EvmEvent,
            "recorder_notice",
            text,
        );
    }

    fn emit_circom_logs(&mut self, logs: &[String]) {
        for message in logs {
            TraceWriter::register_special_event(
                &mut *self.writer,
                EventLogKind::EvmEvent,
                "circom_log",
                message,
            );
        }
    }

    /// Emit trace events by evaluating the parsed Circom source.
    ///
    /// The evaluator runs the whole circuit once and returns a list of events
    /// per component. This walks the events of the main component in source
    /// order and goes into a sub-component where it is instantiated. Signal
    /// names are local to their component, as in the source.
    ///
    /// Returns the failed constraint that stopped the circuit when Circom's
    /// calculator did not report it.
    fn emit_source_trace(
        &mut self,
        source_path: &Path,
        source_text: &str,
        program: &Program,
        main_inputs: &[(String, Value)],
        symbols: &[SymbolEntry],
        calculation: &WitnessCalculation,
    ) -> Result<Option<String>> {
        // Register function metadata for each template *defined* in the
        // program, including templates from included files.  The function
        // table is what `ct print` surfaces.
        let mut template_fns: HashMap<String, FunctionId> = HashMap::new();
        for name in &program.template_order {
            let template = &program.templates[name];
            let fn_id = TraceWriter::ensure_function_id(
                &mut *self.writer,
                &template.name,
                &template.file,
                Line(template.line as i64),
            );
            template_fns.insert(template.name.clone(), fn_id);
        }

        // Circom refuses a program without a main component, so there is
        // always one unless this parser misses it. The steps then come from
        // the witness and the source lines alone.
        let Some(main) = &program.main else {
            let values: HashMap<String, BigUint> = symbols
                .iter()
                .filter_map(|sym| {
                    let value = calculation.witness.get(sym.witness_index)?;
                    Some((sym.name.clone(), value.clone()))
                })
                .collect();
            self.emit_legacy_flat(
                source_path,
                &parse_signal_declarations(source_text),
                &parse_signal_assignments(source_text),
                &parse_template_definitions(source_text),
                &parse_component_instances(source_text),
                &values,
            )?;
            return Ok(None);
        };

        // Register a `TypeKind::Struct` for every declared bus type so
        // its `type_id` is stable and reusable across the trace.  The Nim
        // FFI's `ensure_type_id` only takes (kind, lang_type) and doesn't
        // propagate `TypeSpecificInfo::Struct { fields }` — the reader
        // reconstructs the shape from the
        // `ValueRecord::Struct { field_values, type_id }` payload.
        for bus_name in program.buses.keys() {
            let id = TraceWriter::ensure_type_id(&mut *self.writer, TypeKind::Struct, bus_name);
            self.bus_type_ids.insert(bus_name.clone(), id);
        }

        // Register every parsed `function` in the recorder's function
        // table so it surfaces alongside templates in `ct print`'s
        // `functions` array — this is the standard convention for
        // distinguishing compile-time numeric helpers from
        // signal-bearing templates.
        for f in program.functions.values() {
            TraceWriter::ensure_function_id(
                &mut *self.writer,
                &f.name,
                &f.file,
                Line(f.line as i64),
            );
        }

        // ------------------------------------------------------------
        // Step 1 — main component step (visible at file scope).
        // ------------------------------------------------------------
        TraceWriter::register_step(&mut *self.writer, &main.file, Line(main.line as i64));

        // Emit the `{public [...]}` annotation (if present on the
        // `component main` line) as a special event so debugger
        // consumers can render which main inputs are proof-visible.
        // The content is `public_signals=name1,name2,...` — the prefix
        // distinguishes this special event from `circom_log()` output
        // (which both use the EvmEvent kind, the only metadata channel
        // surfaced by `ct print --full`).
        let source_code = program.source_code.as_str();
        let public_inputs = find_main_public_signals(source_code);
        if !public_inputs.is_empty() {
            let content = format!("public_signals={}", public_inputs.join(","));
            TraceWriter::register_special_event(
                &mut *self.writer,
                EventLogKind::EvmEvent,
                "public_signals",
                &content,
            );
        }

        // Emit the `template custom NAME` set (Circom 2.0.6+
        // `pragma custom_templates;`) as a special event so debugger
        // consumers can flag custom-gate templates in the
        // function-table view.  Content is
        // `custom_templates=NAME1,NAME2,...` (comma-joined in
        // declaration order).
        let custom_templates = find_custom_templates(source_code);
        if !custom_templates.is_empty() {
            let content = format!("custom_templates={}", custom_templates.join(","));
            TraceWriter::register_special_event(
                &mut *self.writer,
                EventLogKind::EvmEvent,
                "custom_templates",
                &content,
            );
        }

        // Emit the per-signal `{tag}` / `{tag=value}` annotations
        // (Circom 2.1+) as a special event so debugger consumers can
        // render the type-tag metadata alongside the signal-kind
        // badge.  Content shape is
        // `signal_tags=name1:tag1,tag2;name2:tag3,...` — semicolons
        // separate per-signal records, the colon separates the
        // signal name from its comma-joined tag list.
        let signal_tags = find_signal_tags(source_code);
        if !signal_tags.is_empty() {
            let body = signal_tags
                .iter()
                .map(|(name, tags)| format!("{name}:{tags}"))
                .collect::<Vec<_>>()
                .join(";");
            let content = format!("signal_tags={body}");
            TraceWriter::register_special_event(
                &mut *self.writer,
                EventLogKind::EvmEvent,
                "signal_tags",
                &content,
            );
        }

        // Emit the `template parallel NAME` set (Circom 2.0+ parallel
        // modifier) as a special event so debugger consumers can flag
        // parallel-codegen templates alongside the regular ones in
        // the function-table view.  Content is
        // `parallel_templates=NAME1,NAME2,...` (comma-joined in
        // declaration order).
        let parallel_templates = find_parallel_templates(source_code);
        if !parallel_templates.is_empty() {
            let content = format!("parallel_templates={}", parallel_templates.join(","));
            TraceWriter::register_special_event(
                &mut *self.writer,
                EventLogKind::EvmEvent,
                "parallel_templates",
                &content,
            );
        }

        // Emit the per-file `pragma circom <version>;` headers as a
        // special event so debugger consumers can show which Circom
        // language version was assumed when each source file was
        // parsed.  Content shape is
        // `pragma_versions=file1:ver1;file2:ver2;...` — semicolons
        // separate per-file records, the colon separates the
        // basename from its declared version.  Files included from
        // the entrypoint are resolved relative to the entrypoint's
        // directory.
        //
        // The event is only emitted when the entrypoint references at
        // least one external file via `include` whose pragma also
        // surfaces — single-file fixtures (the common case) skip the
        // event entirely so the surface stays minimal.
        let pragma_versions = &program.pragma_versions;
        if pragma_versions.len() > 1 {
            let body = pragma_versions
                .iter()
                .map(|(name, ver)| format!("{}:{ver}", recording_files::shown(Path::new(name))))
                .collect::<Vec<_>>()
                .join(";");
            let content = format!("pragma_versions={body}");
            TraceWriter::register_special_event(
                &mut *self.writer,
                EventLogKind::EvmEvent,
                "pragma_versions",
                &content,
            );
        }

        // Emit the anonymous-component invocation set (Circom 2.1+
        // `expr <== Template(args)(in1, in2)` syntax) as a special
        // event so debugger consumers can render every inline-defined
        // sub-component in the function-table view alongside its
        // backing template.  Content shape is
        // `anonymous_components=__anon@LINE:Template;...` —
        // semicolons separate per-instance records, the colon
        // separates the recorder-assigned synthetic name from the
        // underlying template name.
        let anonymous_components = find_anonymous_components(source_code);
        if !anonymous_components.is_empty() {
            let body = anonymous_components
                .iter()
                .map(|(synthetic, tmpl)| format!("{synthetic}:{tmpl}"))
                .collect::<Vec<_>>()
                .join(";");
            let content = format!("anonymous_components={body}");
            TraceWriter::register_special_event(
                &mut *self.writer,
                EventLogKind::EvmEvent,
                "anonymous_components",
                &content,
            );
        }

        // ------------------------------------------------------------
        // Step 2 — evaluate the circuit and emit what it did.
        // ------------------------------------------------------------
        let field = Field::default();
        let mut context = program.context(&field);
        context.generic_args =
            eval_mod::evaluate_main_args(main, &context).map_err(|e| eyre!("{e}"))?;
        context.input_signals = main_inputs.iter().cloned().collect();
        let Some(template) = program.templates.get(&main.template) else {
            return Err(eyre!("template `{}` not found", main.template));
        };
        let mut result = eval_mod::evaluate_template(template, &context);

        // What Circom itself reported comes first in every message.
        let with_circoms = |message: &str| match &calculation.error {
            Some(text) if !message.starts_with(text.as_str()) => eyre!("{text}\n{message}"),
            _ => eyre!("{message}"),
        };
        let gave_up = match &result.stop {
            Some(Stop::Error(message)) => Some(message),
            _ => None,
        };
        if calculation.ran_main {
            // An assertion ends a circuit in the witness calculator and here,
            // or in neither. Without this, the recording could show steps
            // that the calculator never reached.
            if let Some(problem) = stop_mismatch(result.stop.as_ref(), calculation) {
                return Err(with_circoms(&problem));
            }
            if let Some(mut problem) = value_mismatch(&result, symbols, &calculation.witness) {
                if let Some(message) = gave_up {
                    problem.push_str(&format!("\nThe recorder also gave up: {message}"));
                }
                return Err(with_circoms(&problem));
            }
        }
        let unchecked = if !calculation.ran_main {
            Some("the main component has no inputs, and Circom's calculator did not run it")
        } else if calculation.witness.is_empty() {
            Some("Circom's calculator left none")
        } else {
            None
        };
        if let Some(reason) = unchecked {
            let notice =
                format!("The recorded values are not checked against a witness: {reason}.");
            eprintln!("Warning: {notice}");
            self.emit_notice(&notice);
        }

        if let Some(component) = result.components.first_mut() {
            component.events = std::mem::take(&mut result.events);
            self.emit_component(&result.components, 0, program, &template_fns);
        }
        match result.stop {
            Some(Stop::Error(message)) => Err(with_circoms(&message)),
            Some(Stop::Violation(v)) if calculation.error.is_none() => Ok(Some(format!(
                "Assert Failed.\nError in template {}: {}",
                v.template, v.text
            ))),
            _ => Ok(None),
        }
    }

    /// Emit the call of one component, its events, and its return.
    fn emit_component(
        &mut self,
        components: &[Component],
        id: usize,
        program: &Program,
        template_fns: &HashMap<String, FunctionId>,
    ) {
        let component = &components[id];
        let file = &program.templates[&component.template].file;
        for name in &component.inputs {
            let value = self.value_record(&component.signals[name]);
            let _ = TraceWriter::arg(&mut *self.writer, name, value);
        }
        TraceWriter::register_call(&mut *self.writer, template_fns[&component.template], vec![]);
        // The component in which the circuit stopped, if this one contains it.
        // Everything else here ran before, so its call comes last.
        let mut unfinished = None;
        for EvalEvent { line, kind } in &component.events {
            match kind {
                EvalEventKind::Step => self.step(file, *line),
                EvalEventKind::Variable {
                    name,
                    value,
                    is_bool,
                } => {
                    self.step(file, *line);
                    let record = if *is_bool {
                        ValueRecord::Bool {
                            b: Field::is_true(value),
                            type_id: self.bool_type_id.unwrap(),
                        }
                    } else {
                        number_record(value, self.field_type_id.unwrap())
                    };
                    TraceWriter::register_variable_with_full_value(&mut *self.writer, name, record);
                }
                EvalEventKind::ConstraintViolation { text } => {
                    TraceWriter::register_special_event(
                        &mut *self.writer,
                        EventLogKind::EvmEvent,
                        "constraint_violation",
                        text,
                    );
                }
                EvalEventKind::ComponentEnter { component: child } => {
                    self.step(file, *line);
                    // A component that never got its inputs, because the
                    // circuit stopped before, did not run.
                    let child = *child;
                    if components[child].finished {
                        self.emit_component(components, child, program, template_fns);
                    } else if components[child].started {
                        unfinished = Some(child);
                    }
                }
            }
        }
        if let Some(child) = unfinished {
            self.emit_component(components, child, program, template_fns);
        }
        TraceWriter::register_return(&mut *self.writer, NONE_VALUE);
    }

    fn step(&mut self, file: &Path, line: u32) {
        TraceWriter::register_step(&mut *self.writer, file, Line(line as i64));
    }

    /// A signal value for the recording: a number, a bus as a struct, or an
    /// array.
    fn value_record(&mut self, value: &Value) -> ValueRecord {
        let field_type_id = self.field_type_id.unwrap();
        match value {
            Value::Int(n) => number_record(n, field_type_id),
            Value::Bus { bus, fields } => ValueRecord::Struct {
                field_values: fields.iter().map(|(_, v)| self.value_record(v)).collect(),
                type_id: self.bus_type_ids.get(bus).copied().unwrap_or(field_type_id),
            },
            Value::Array(items) => ValueRecord::Sequence {
                elements: items.iter().map(|v| self.value_record(v)).collect(),
                is_slice: false,
                type_id: TraceWriter::ensure_type_id(&mut *self.writer, TypeKind::Array, "field[]"),
            },
            Value::Unset | Value::Tuple(_) | Value::EmptyComponent | Value::Component(_) => {
                NONE_VALUE
            }
        }
    }

    /// Legacy fallback flow used when the structured evaluator can't
    /// model the source program (e.g. no `component main`, or the
    /// main template body fails to parse).  This is the
    /// pre-2026-05-13 emit logic preserved so degenerate inputs still
    /// produce *some* trace.
    #[allow(clippy::too_many_arguments)]
    fn emit_legacy_flat(
        &mut self,
        source_path: &Path,
        signals: &[SignalDecl],
        assignments: &[SignalAssignment],
        templates: &[TemplateDef],
        component_instances: &[ComponentInstance],
        values: &HashMap<String, BigUint>,
    ) -> Result<()> {
        let field_type_id = self.field_type_id.unwrap();
        let mut template_fns: HashMap<String, FunctionId> = HashMap::new();
        let templates_by_name: HashMap<&str, &TemplateDef> = templates
            .iter()
            .map(|template| (template.name.as_str(), template))
            .collect();
        for template in templates {
            let fn_id = TraceWriter::ensure_function_id(
                &mut *self.writer,
                &template.name,
                source_path,
                Line(template.line as i64),
            );
            template_fns.insert(template.name.clone(), fn_id);
        }

        let ordered_components: Vec<&ComponentInstance> =
            order_components_by_nesting(component_instances);

        let mut emitted_component_calls = 0usize;
        for component in &ordered_components {
            let Some(template) = templates_by_name.get(component.template_name.as_str()) else {
                continue;
            };
            let Some(&fn_id) = template_fns.get(&component.template_name) else {
                continue;
            };

            TraceWriter::register_step(&mut *self.writer, source_path, Line(component.line as i64));
            let is_main = component.name == "main";
            for input_name in &template.input_signals {
                let lookup_key: String = if is_main {
                    input_name.clone()
                } else {
                    format!("{}.{}", component.name, input_name)
                };
                let value = values
                    .get(&lookup_key)
                    .map(|val| number_record(val, field_type_id))
                    .unwrap_or(NONE_VALUE);
                let _ = TraceWriter::arg(&mut *self.writer, input_name, value);
            }
            TraceWriter::register_call(&mut *self.writer, fn_id, vec![]);
            emitted_component_calls += 1;
        }

        for sig in signals {
            TraceWriter::register_step(&mut *self.writer, source_path, Line(sig.line as i64));
        }
        for assign in assignments {
            TraceWriter::register_step(&mut *self.writer, source_path, Line(assign.line as i64));
            if let Some(val) = values.get(&assign.target) {
                let value = number_record(val, field_type_id);
                TraceWriter::register_variable_with_full_value(
                    &mut *self.writer,
                    &assign.target,
                    value,
                );
            }
        }
        for _ in 0..emitted_component_calls {
            TraceWriter::register_return(&mut *self.writer, NONE_VALUE);
        }

        Ok(())
    }
}

/// The definitions of a program and its included files.
struct Program {
    /// Text of the entry file.
    source_code: String,
    pragma_versions: Vec<(String, String)>,
    templates: HashMap<String, ETemplate>,
    /// Template names in definition order.
    template_order: Vec<String>,
    functions: HashMap<String, EFunction>,
    buses: HashMap<String, EBus>,
    main: Option<MainComponent>,
}

impl Program {
    /// Parse every source file. A template or function that cannot be parsed
    /// keeps its error and raises it only when evaluation reaches it.
    fn parse(files: &[SourceFile]) -> Result<Self> {
        let mut program = Program {
            source_code: files.first().map(|f| f.text.clone()).unwrap_or_default(),
            pragma_versions: find_pragma_versions(files),
            templates: HashMap::new(),
            template_order: Vec::new(),
            functions: HashMap::new(),
            buses: HashMap::new(),
            main: None,
        };
        for file in files {
            let name = file.path.display().to_string();
            let (templates, functions, buses) =
                eval_mod::parse_program_in_file(&file.text, &name).map_err(|e| eyre!("{e}"))?;
            for t in templates {
                program.template_order.push(t.name.clone());
                program.templates.insert(t.name.clone(), t);
            }
            program
                .functions
                .extend(functions.into_iter().map(|f| (f.name.clone(), f)));
            program
                .buses
                .extend(buses.into_iter().map(|b| (b.name.clone(), b)));
            if program.main.is_none() {
                program.main =
                    eval_mod::parse_main_component(&file.text, &name).map_err(|e| eyre!("{e}"))?;
            }
        }
        Ok(program)
    }

    fn context<'a>(&'a self, field: &'a Field) -> EvalContext<'a> {
        EvalContext {
            templates: &self.templates,
            input_signals: HashMap::new(),
            generic_args: Vec::new(),
            functions: &self.functions,
            buses: &self.buses,
            field,
        }
    }

    /// The input signals of the main component with their values from `json`,
    /// or all 0 without it.
    fn main_inputs(&self, json: Option<&str>) -> Result<Vec<(String, Value)>> {
        let Some(main) = &self.main else {
            return Ok(Vec::new());
        };
        let Some(template) = self.templates.get(&main.template) else {
            return Err(eyre!("template `{}` not found", main.template));
        };
        let field = Field::default();
        let mut context = self.context(&field);
        context.generic_args =
            eval_mod::evaluate_main_args(main, &context).map_err(|e| eyre!("{e}"))?;
        let shapes = eval_mod::template_inputs(template, &context).map_err(|e| eyre!("{e}"))?;
        if let Some(json) = json {
            return parse_inputs(json, &shapes, &field);
        }
        Ok(shapes
            .into_iter()
            .map(|(name, shape)| (name, zeros(&shape)))
            .collect())
    }
}

/// A value of the same shape with 0 in every place.
fn zeros(shape: &Value) -> Value {
    match shape {
        Value::Array(items) => Value::Array(items.iter().map(zeros).collect()),
        Value::Bus { bus, fields } => Value::Bus {
            bus: bus.clone(),
            fields: fields.iter().map(|(n, v)| (n.clone(), zeros(v))).collect(),
        },
        _ => Value::Int(BigUint::ZERO),
    }
}

/// A field element for the recording. Values beyond `i64` become a `BigInt`
/// with every digit.
fn number_record(value: &BigUint, type_id: TypeId) -> ValueRecord {
    match i64::try_from(value) {
        Ok(i) => ValueRecord::Int { i, type_id },
        Err(_) => ValueRecord::BigInt {
            b: value.to_bytes_be(),
            negative: false,
            type_id,
        },
    }
}

/// Compile the circuit, with a source map when the compiler can write one.
fn compile_circuit(
    source_path: &Path,
    out_dir: &Path,
    use_cpp: bool,
    libs: &[std::path::PathBuf],
) -> Result<(), CompileFailure> {
    let circom_bin = std::env::var("CIRCOM_BIN").unwrap_or_else(|_| "circom".to_string());
    let run = |srcmap: bool| {
        let mut cmd = Command::new(&circom_bin);
        // --O0 keeps every signal in the witness.
        cmd.arg(source_path).args(["--wasm", "--sym", "--O0", "-o"]);
        cmd.arg(out_dir);
        for lib in libs {
            cmd.arg("-l").arg(lib);
        }
        if use_cpp {
            cmd.arg("--c");
        }
        if srcmap {
            cmd.arg("--srcmap");
        }
        cmd.output().map_err(|err| CompileFailure {
            message: format!("failed to run circom compiler ('{circom_bin}'): {err}"),
            output: None,
        })
    };
    let mut output = run(true)?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        if stderr.contains("srcmap") || stderr.contains("unrecognized") {
            eprintln!("Compiler doesn't support --srcmap, retrying without it");
            output = run(false)?;
        }
    }
    if output.status.success() {
        return Ok(());
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    Err(CompileFailure {
        message: format!("circom compilation failed:\nstdout: {stdout}\nstderr: {stderr}"),
        output: Some(format!("{stdout}\n{stderr}")),
    })
}

/// Why there is no compiled circuit.
struct CompileFailure {
    /// The whole message, for the terminal.
    message: String,
    /// What Circom printed, if it ran.
    output: Option<String>,
}

impl CompileFailure {
    /// The message for the recording. Circom quotes source lines; the
    /// recording names their places only.
    fn for_recording(&self, source_files: &[SourceFile]) -> String {
        let Some(output) = &self.output else {
            return self.message.clone();
        };
        let mut text = "circom compilation failed".to_string();
        for (path, line) in error_places(output, source_files) {
            text.push_str(&format!(
                "\n  {}, line {line}",
                recording_files::shown(path)
            ));
        }
        text
    }
}

/// Whether `path` or a folder on the way to it is a link.
fn is_behind_link(path: &Path) -> bool {
    std::path::absolute(path).is_ok_and(|path| path.ancestors().any(Path::is_symlink))
}

/// The places Circom's errors point to: `┌─ "<path>":<line>:<column>`, with
/// color codes between. Only files of `source_files` and lines they have.
fn error_places<'a>(output: &str, source_files: &'a [SourceFile]) -> Vec<(&'a Path, u64)> {
    let mut places = Vec::new();
    for line in output.lines() {
        // In a quoted source line, a bar comes first.
        let Some((before, place)) = line.split_once("┌─") else {
            continue;
        };
        if before.contains('│') {
            continue;
        }
        for file in source_files {
            // Circom prints each character of a name as Rust escapes it.
            let path = file.path.to_string_lossy();
            let escaped: String = path.chars().flat_map(char::escape_debug).collect();
            let name = format!("\"{escaped}\":");
            let Some((_, rest)) = place.split_once(&name) else {
                continue;
            };
            let digits = rest.split(':').next().unwrap_or_default();
            let Ok(line) = digits.parse::<u64>() else {
                continue;
            };
            let place = (file.path.as_path(), line);
            if (1..=source_line_count(&file.text)).contains(&line) && !places.contains(&place) {
                places.push(place);
            }
        }
    }
    places
}

/// Compare the evaluator's signal values with the witness, signal by signal.
/// Returns the first few differences.
fn value_mismatch(
    result: &EvalResult,
    symbols: &[SymbolEntry],
    witness: &[BigUint],
) -> Option<String> {
    if witness.is_empty() {
        // The C++ calculator leaves no witness after a failed assertion.
        return None;
    }
    let expected: HashMap<&str, &BigUint> = symbols
        .iter()
        .filter_map(|sym| Some((sym.full_name.as_str(), witness.get(sym.witness_index)?)))
        .collect();
    let mut problems = Vec::new();
    let mut assigned = HashSet::new();
    for signal in &result.assigned {
        assigned.insert(signal.name.as_str());
        match expected.get(signal.name.as_str()) {
            Some(value) if **value == signal.value => {}
            Some(value) => problems.push(format!(
                "`{}` (line {}): the recorder computed {}, Circom {value}",
                signal.name, signal.line, signal.value
            )),
            None => problems.push(format!(
                "`{}` (line {}): Circom has no such signal",
                signal.name, signal.line
            )),
        }
    }
    // The other direction: a signal Circom assigned and the recorder did not.
    // The compiler makes up the names of anonymous components, so signals
    // below an unknown component are skipped when there are any.
    let paths: HashSet<&str> = result
        .components
        .iter()
        .filter_map(|c| c.path.as_deref())
        .collect();
    let has_anonymous = result.components.iter().any(|c| c.path.is_none());
    let gave_up = matches!(result.stop, Some(Stop::Error(_)));
    for (name, value) in &expected {
        if gave_up {
            // The signals after that place are missing for a known reason.
            break;
        }
        let known = name
            .rsplit_once('.')
            .is_some_and(|(p, _)| paths.contains(p));
        if **value != BigUint::ZERO && !assigned.contains(name) && (known || !has_anonymous) {
            problems.push(format!(
                "`{name}`: Circom computed {value}, the recorder nothing"
            ));
        }
    }
    if problems.is_empty() {
        return None;
    }
    problems.sort();
    let more = problems.len().saturating_sub(5);
    problems.truncate(5);
    if more > 0 {
        problems.push(format!("and {more} more"));
    }
    Some(format!(
        "the recorder's signal values differ from Circom's witness, so none are recorded:\n{}",
        problems.join("\n")
    ))
}

/// Compare where the evaluator stopped with where the witness calculator did.
/// Returns what is wrong when they disagree.
fn stop_mismatch(stop: Option<&Stop>, calculation: &WitnessCalculation) -> Option<String> {
    match (stop, &calculation.error) {
        (Some(Stop::Violation(v)), Some(text)) => match parse_assert_stop(text) {
            Some((template, line)) if template != v.template || line != v.line => Some(format!(
                "{text}\nThe recorder stopped at another place: template {} line {}",
                v.template, v.line
            )),
            _ => None,
        },
        (Some(Stop::Violation(v)), None) => Some(format!(
            "the recorder found a failed constraint in template {} that Circom's witness \
             calculator does not report: {}",
            v.template, v.text
        )),
        (None, Some(text)) => Some(format!(
            "{text}\nThe recorder did not reach this failure, so the recording holds no steps"
        )),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Circom source parser helpers
// ---------------------------------------------------------------------------

/// Circom reports a failed assertion as `Error in template Name_0 line: N`, or
/// `Error in function name_0 line: N`, then the same for each caller.
fn parse_assert_stop(message: &str) -> Option<(String, u32)> {
    let after = |marker: &str| message.find(marker).map(|at| at + marker.len());
    let template = after("Error in template ");
    let start = match (after("Error in function "), template) {
        (Some(function), Some(template)) => function.min(template),
        (function, template) => function.or(template)?,
    };
    let rest = &message[start..];
    let line_marker = " line: ";
    let line_at = rest.find(line_marker)?;
    let instance = rest[..line_at].trim();
    let template = match instance.rsplit_once('_') {
        Some((name, suffix)) if suffix.chars().all(|c| c.is_ascii_digit()) => name,
        _ => instance,
    };
    let line = rest[line_at + line_marker.len()..]
        .split_whitespace()
        .next()?
        .parse()
        .ok()?;
    Some((template.to_string(), line))
}

/// Parse signal declarations from Circom source code.
fn parse_signal_declarations(source: &str) -> Vec<SignalDecl> {
    let mut signals = Vec::new();

    for (line_idx, line_text) in source.lines().enumerate() {
        let line_num = (line_idx + 1) as u32;
        let trimmed = line_text.trim();

        let after_signal = if let Some(rest) = trimmed.strip_prefix("signal ") {
            rest.trim()
        } else {
            continue;
        };

        let (kind, rest) = if let Some(rest) = after_signal.strip_prefix("input ") {
            (SignalKind::Input, rest.trim())
        } else if let Some(rest) = after_signal.strip_prefix("output ") {
            (SignalKind::Output, rest.trim())
        } else {
            (SignalKind::Intermediate, after_signal)
        };

        // Strip an optional Circom 2.1+ signal-tag block
        // `{tag}` / `{tag=value, other=expr}` between the kind keyword
        // and the signal name.  The tracer surfaces tag metadata
        // separately through `find_signal_tags`.
        let rest = if let Some(after_brace) = rest.strip_prefix('{') {
            if let Some(close) = after_brace.find('}') {
                after_brace[close + 1..].trim()
            } else {
                rest
            }
        } else {
            rest
        };

        let name = rest.trim_end_matches(';').trim().to_string();
        if !name.is_empty() {
            signals.push(SignalDecl {
                name,
                kind,
                line: line_num,
            });
        }
    }

    signals
}

/// Parse signal assignments from Circom source code.
fn parse_signal_assignments(source: &str) -> Vec<SignalAssignment> {
    let mut assignments = Vec::new();

    for (line_idx, line_text) in source.lines().enumerate() {
        let line_num = (line_idx + 1) as u32;
        let trimmed = line_text.trim();

        if let Some(arrow_pos) = trimmed.find("<==") {
            let target = trimmed[..arrow_pos].trim().to_string();
            if !target.is_empty() {
                assignments.push(SignalAssignment {
                    target,
                    line: line_num,
                });
            }
        }
    }

    assignments
}

/// Order component instances depth-first by template-nesting so each
/// parent precedes every component declared inside that parent's
/// template body.
///
/// The root is the file-scope `component main = TemplateX()` declaration
/// (`parent_template == None`); from there we walk every component whose
/// `parent_template` matches the parent's *template_name*, recursively.
/// Within a single template body, sub-components stay in source-line
/// order — which matches the convention of every other recorder in the
/// CodeTracer family that emits sibling calls in source-instantiation
/// order (`signal_hierarchy_test.circom` keeps `[Add5, Mul2]` because
/// they are declared in that order in `SignalHierarchy`'s body).
///
/// Components whose parent template is missing from the input slice
/// (defensive against malformed sources) are appended at the end in
/// source order so the recorder still surfaces them.
fn order_components_by_nesting(components: &[ComponentInstance]) -> Vec<&ComponentInstance> {
    let mut out: Vec<&ComponentInstance> = Vec::with_capacity(components.len());
    let mut emitted = vec![false; components.len()];

    // Locate the file-scope `main` component (parent_template == None).
    // There is at most one in a well-formed Circom program.
    let Some(main_idx) = components.iter().position(|c| c.parent_template.is_none()) else {
        // No `component main` line — fall back to source order so the
        // recorder still emits *something* sensible.
        return components.iter().collect();
    };

    // Depth-first walk starting at main.  At each node we visit every
    // component whose `parent_template` equals the current node's
    // *template_name* (i.e. the components declared inside the current
    // node's template body), in source-line order.
    fn dfs<'a>(
        idx: usize,
        components: &'a [ComponentInstance],
        emitted: &mut [bool],
        out: &mut Vec<&'a ComponentInstance>,
    ) {
        if emitted[idx] {
            return;
        }
        emitted[idx] = true;
        out.push(&components[idx]);
        let parent_template_name = components[idx].template_name.as_str();
        // Children are every component whose declaring template body is
        // `parent_template_name`.  Source-line order is preserved because
        // we scan `components` in input order (which `parse_component_instances`
        // builds in source-line order).
        for (child_idx, child) in components.iter().enumerate() {
            if emitted[child_idx] {
                continue;
            }
            if let Some(parent) = &child.parent_template {
                if parent == parent_template_name {
                    dfs(child_idx, components, emitted, out);
                }
            }
        }
    }

    dfs(main_idx, components, &mut emitted, &mut out);

    // Append any leftover components (orphans whose parent template is
    // missing or unreachable from `main`) in source order.
    for (i, c) in components.iter().enumerate() {
        if !emitted[i] {
            out.push(c);
        }
    }

    out
}

/// Parse component instantiations from Circom source code.
///
/// Tracks the *parent* template body each component is declared inside so
/// the recorder can later walk the resulting tree in nesting order.
/// Components declared at file scope (the `component main = ...` line)
/// receive `parent_template = None`.
fn parse_component_instances(source: &str) -> Vec<ComponentInstance> {
    let mut components = Vec::new();
    // The template body currently in scope (or `None` at file scope) and
    // the brace depth inside it.  Circom does not allow nested template
    // definitions, so a single-entry stack is sufficient.
    let mut current_template: Option<String> = None;
    let mut brace_depth: i32 = 0;

    for (line_idx, line_text) in source.lines().enumerate() {
        let line_num = (line_idx + 1) as u32;
        let trimmed = line_text.trim();

        // Detect a template-header line *before* updating brace depth so
        // the body's opening `{` on the same line is counted toward that
        // template.
        if current_template.is_none() {
            if let Some(after_template) = trimmed.strip_prefix("template ") {
                if let Some(paren_pos) = after_template.find('(') {
                    let name = after_template[..paren_pos].trim().to_string();
                    if !name.is_empty() {
                        current_template = Some(name);
                        brace_depth = 0;
                    }
                }
            }
        }

        // Detect a component instantiation on this line.  The recorded
        // parent is the template body we're currently inside (if any).
        //
        // The `component main` declaration may carry a
        // `{public [a, b, ...]}` annotation between the name and the
        // `=`; strip it out of the name so the recorder still sees
        // `main` rather than `main {public [...]}`.  The annotation
        // itself is parsed by `find_main_public_signals` and emitted
        // as a `public_signals` special event in `emit_source_trace`.
        if let Some(after_component) = trimmed.strip_prefix("component ") {
            if let Some(eq_pos) = after_component.find('=') {
                let raw_name = after_component[..eq_pos].trim();
                // Drop a trailing `{...}` annotation on the name.
                let name = if let Some(brace_pos) = raw_name.find('{') {
                    raw_name[..brace_pos].trim()
                } else {
                    raw_name
                };
                let after_eq = after_component[eq_pos + 1..].trim();
                if let Some(paren_pos) = after_eq.find('(') {
                    let template_name = after_eq[..paren_pos].trim();
                    if !name.is_empty() && !template_name.is_empty() {
                        components.push(ComponentInstance {
                            name: name.to_string(),
                            template_name: template_name.to_string(),
                            line: line_num,
                            parent_template: current_template.clone(),
                        });
                    }
                }
            }
        }

        // Update brace depth and pop the current template when its body
        // closes.
        if current_template.is_some() {
            for ch in trimmed.chars() {
                match ch {
                    '{' => brace_depth += 1,
                    '}' => {
                        brace_depth -= 1;
                        if brace_depth <= 0 {
                            current_template = None;
                            break;
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    components
}

/// Parse template definitions from Circom source code.
///
/// In addition to the template name and source line, this also captures the
/// list of `signal input` declarations inside each template body in source
/// order — these are surfaced as formal parameters when staging
/// `register_call` arguments (audit checklist (c) for the Circom recorder).
fn parse_template_definitions(source: &str) -> Vec<TemplateDef> {
    let mut templates = Vec::new();
    let mut current: Option<(TemplateDef, i32)> = None; // (template, brace_depth)

    for (line_idx, line_text) in source.lines().enumerate() {
        let line_num = (line_idx + 1) as u32;
        let trimmed = line_text.trim();

        // Detect template-definition headers.  We only treat the line as a
        // template start when there is no template currently in scope; nested
        // templates are not legal in Circom.
        if current.is_none() {
            if let Some(after_template) = trimmed.strip_prefix("template ") {
                // `template custom NAME(...)` (Circom 2.0.6+ pragma
                // custom_templates) and `template parallel NAME(...)`
                // (Circom 2.0+ parallel modifier) — drop either
                // modifier from the name lookup so the recorded
                // template name is `NAME`.  The flags themselves are
                // surfaced separately through `find_custom_templates`
                // and `find_parallel_templates`.
                let after_template = after_template
                    .strip_prefix("custom ")
                    .or_else(|| after_template.strip_prefix("parallel "))
                    .map(|s| s.trim_start())
                    .unwrap_or(after_template);
                if let Some(paren_pos) = after_template.find('(') {
                    let name = after_template[..paren_pos].trim().to_string();
                    if !name.is_empty() {
                        current = Some((
                            TemplateDef {
                                name,
                                line: line_num,
                                input_signals: Vec::new(),
                            },
                            0,
                        ));
                    }
                }
            }
        }

        // Inside the current template, scan for `signal input` declarations
        // and track brace depth so we know when the body ends.
        if let Some((tmpl, depth)) = current.as_mut() {
            if let Some(rest) = trimmed.strip_prefix("signal input ") {
                // Strip an optional Circom 2.1+ tag block
                // (`{bit}` / `{maxbit=8}` / etc.) between
                // `signal input` and the signal name.  The tag set
                // itself is surfaced through `find_signal_tags`.
                let rest = rest.trim();
                let rest = if let Some(after_brace) = rest.strip_prefix('{') {
                    if let Some(close) = after_brace.find('}') {
                        after_brace[close + 1..].trim()
                    } else {
                        rest
                    }
                } else {
                    rest
                };
                let name = rest.trim_end_matches(';').trim().to_string();
                if !name.is_empty() {
                    tmpl.input_signals.push(name);
                }
            }

            // Update brace depth.  We do this *after* the input-signal scan
            // so the `template Foo() {` header line itself counts as +1
            // and a closing `}` on its own line correctly drops depth to 0.
            for ch in trimmed.chars() {
                match ch {
                    '{' => *depth += 1,
                    '}' => {
                        *depth -= 1;
                        if *depth <= 0 {
                            // Body closed — emit the template and reset.
                            let (tmpl, _) = current.take().unwrap();
                            templates.push(tmpl);
                            break;
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    // If parsing ended mid-template (malformed source), still surface what we
    // collected so the recorder degrades gracefully.
    if let Some((tmpl, _)) = current {
        templates.push(tmpl);
    }

    templates
}

/// Find every `signal {tag}` / `signal {tag=value}` annotation in
/// the source.  Returns `(signal_name, tags_string)` pairs in source
/// order, where `tags_string` is the raw inner text of the `{ ... }`
/// block (with whitespace around commas normalised).
///
/// Closes the M12 deferred coverage gap for Circom 2.1+ signal
/// tags: the recorder surfaces the tag set per declaration so
/// debugger consumers can render the per-signal type-tag metadata
/// alongside the signal-kind (input / output / intermediate) badge.
fn find_signal_tags(source: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for line_text in source.lines() {
        let trimmed = line_text.trim();
        let after_signal = if let Some(rest) = trimmed.strip_prefix("signal ") {
            rest.trim()
        } else {
            continue;
        };
        // Strip the kind keyword if present.
        let rest = if let Some(rest) = after_signal.strip_prefix("input ") {
            rest.trim()
        } else if let Some(rest) = after_signal.strip_prefix("output ") {
            rest.trim()
        } else {
            after_signal
        };
        // Tag block must immediately follow.
        let Some(after_brace) = rest.strip_prefix('{') else {
            continue;
        };
        let Some(close) = after_brace.find('}') else {
            continue;
        };
        let tags = after_brace[..close]
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(",");
        let after_tag = after_brace[close + 1..].trim();
        let name = after_tag
            .split(|c: char| c == '[' || c == ';' || c.is_whitespace())
            .next()
            .unwrap_or("")
            .trim()
            .to_string();
        if !name.is_empty() && !tags.is_empty() {
            out.push((name, tags));
        }
    }
    out
}

/// Find every `template custom NAME(...)` declaration in the source
/// (Circom 2.0.6+ `pragma custom_templates;`).  Returns the names of
/// templates declared with the `custom` modifier, in source order.
///
/// Circom's `custom` template modifier opts a template into the
/// PLONK-custom-gate codegen path; the recorder surfaces the set
/// via a `custom_templates` special event so debugger consumers can
/// flag custom-gate templates in the function-table view.
fn find_custom_templates(source: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line_text in source.lines() {
        let trimmed = line_text.trim();
        let Some(after_template) = trimmed.strip_prefix("template ") else {
            continue;
        };
        let Some(after_custom) = after_template.strip_prefix("custom ") else {
            continue;
        };
        let after_custom = after_custom.trim_start();
        let Some(paren_pos) = after_custom.find('(') else {
            continue;
        };
        let name = after_custom[..paren_pos].trim();
        if !name.is_empty() {
            out.push(name.to_string());
        }
    }
    out
}

/// Find every `template parallel NAME(...)` declaration in the source
/// (Circom 2.0+ parallel modifier).  Returns the names of templates
/// declared with the `parallel` modifier, in source order.
///
/// Circom's `parallel` template modifier opts a template into the
/// parallel witness-calculator codegen path so the witness for each
/// instantiation can be computed independently of its siblings.  The
/// recorder surfaces the set via a `parallel_templates` special event
/// so debugger consumers can distinguish parallel from regular
/// templates in the function-table view.
fn find_parallel_templates(source: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line_text in source.lines() {
        let trimmed = line_text.trim();
        let Some(after_template) = trimmed.strip_prefix("template ") else {
            continue;
        };
        let Some(after_parallel) = after_template.strip_prefix("parallel ") else {
            continue;
        };
        let after_parallel = after_parallel.trim_start();
        let Some(paren_pos) = after_parallel.find('(') else {
            continue;
        };
        let name = after_parallel[..paren_pos].trim();
        if !name.is_empty() {
            out.push(name.to_string());
        }
    }
    out
}

/// Find every `pragma circom <version>;` header in the first file plus in
/// every other one it references by a top-level `include "<path>";`
/// directive (resolved relative to its directory).  Returns
/// `(short-path, version)` pairs in declaration order — entrypoint
/// first, then each include in source order.  `short-path` is the
/// file's basename so the surface is stable across machines (the
/// `--strip-paths` ct-print flag normalises absolute prefixes the
/// same way).  Files with no `pragma circom` line are skipped.
///
/// Closes the M12 deferred coverage gap for `pragma` headers: the
/// recorder surfaces the per-file pragma-version set via a dedicated
/// `pragma_versions` special event so debugger consumers can show
/// which Circom language version was assumed when each source file
/// was parsed.
fn find_pragma_versions(files: &[SourceFile]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let Some(entry) = files.first() else {
        return out;
    };
    let entry_name = entry
        .path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_default();
    if let Some(v) = parse_pragma_circom_version(&entry.text) {
        out.push((entry_name, v));
    }
    let parent = entry.path.parent();
    for inc in includes::find_includes(&entry.text) {
        let Some(dir) = parent else {
            continue;
        };
        let Ok(inc_path) = std::fs::canonicalize(dir.join(&inc)) else {
            continue;
        };
        let Some(file) = files.iter().find(|file| file.path == inc_path) else {
            continue;
        };
        if let Some(v) = parse_pragma_circom_version(&file.text) {
            let inc_name = std::path::Path::new(&inc)
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or(inc);
            out.push((inc_name, v));
        }
    }
    out
}

/// Extract `<version>` from the first `pragma circom <version>;`
/// header in `source`.  Returns `None` when no such header is
/// present (Circom defaults to its built-in version in that case).
fn parse_pragma_circom_version(source: &str) -> Option<String> {
    for line_text in source.lines() {
        let trimmed = line_text.trim();
        let Some(after_pragma) = trimmed.strip_prefix("pragma ") else {
            continue;
        };
        let Some(after_circom) = after_pragma.trim_start().strip_prefix("circom ") else {
            continue;
        };
        let v = after_circom
            .trim_start()
            .trim_end_matches(';')
            .trim()
            .to_string();
        if !v.is_empty() {
            return Some(v);
        }
    }
    None
}

/// Find every anonymous-component invocation in the source — Circom
/// 2.1+ allows inline-defined sub-components via the
/// `expr <== Template(args)(in1, in2)` syntax (or `<--` for the
/// unconstrained variant).  Returns `(synthetic_name, template_name)`
/// pairs in declaration order, where `synthetic_name` is the
/// recorder-assigned label `__anon@LINE` so the calltrace surface can
/// disambiguate multiple anonymous instantiations of the same template
/// on different source lines.
///
/// Closes the M12 deferred coverage gap for the anonymous-component
/// syntax: the recorder surfaces the per-instance synthetic name and
/// the underlying template name via a dedicated `anonymous_components`
/// special event so debugger consumers can render every anonymous
/// instantiation in the function-table view alongside its arguments.
fn find_anonymous_components(source: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (idx, line_text) in source.lines().enumerate() {
        let line_no = idx + 1;
        // Skip whole-line `//` comments — they're the most common
        // source of false positives (the fixture's own algorithm
        // explanation uses the `<== Template(args)(in1, in2)`
        // syntax in prose form).  Block comments are not handled
        // here; all M12 fixtures use `//` for documentation.
        let trimmed = line_text.trim_start();
        if trimmed.starts_with("//") {
            continue;
        }
        // Look for the canonical Circom 2.1+ anonymous-component shape:
        //   <op> <Identifier> ( ...args... ) ( ...inputs... )
        // where <op> is `<==` or `<--`.  We scan for either operator
        // token, then for the immediately-following `IDENT(...)(...)`
        // sequence.  The argument-list and input-list contents are
        // ignored for the surface — we only pin the per-line synthetic
        // label and the template name.
        //
        // Strip an inline `// ...` trailing comment so prose inside
        // a code-bearing line cannot trigger a false positive either.
        let scan = match line_text.find("//") {
            Some(comment_at) => &line_text[..comment_at],
            None => line_text,
        };
        for op in ["<==", "<--"] {
            let mut search_from = 0usize;
            while let Some(pos) = scan[search_from..].find(op) {
                let abs = search_from + pos + op.len();
                let rest = scan[abs..].trim_start();
                let ident_end = rest
                    .find(|c: char| !(c.is_alphanumeric() || c == '_'))
                    .unwrap_or(rest.len());
                if ident_end == 0 {
                    search_from = abs;
                    continue;
                }
                let ident = &rest[..ident_end];
                let after_ident = rest[ident_end..].trim_start();
                let Some(after_open) = after_ident.strip_prefix('(') else {
                    search_from = abs;
                    continue;
                };
                // Skip past the args list `(...)` honouring nested
                // parentheses so expressions like `(N+1)` inside the
                // arg list don't terminate prematurely.
                let mut depth = 1i32;
                let mut i = 0usize;
                let bytes = after_open.as_bytes();
                while i < bytes.len() {
                    match bytes[i] {
                        b'(' => depth += 1,
                        b')' => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                    i += 1;
                }
                if depth != 0 || i >= bytes.len() {
                    search_from = abs;
                    continue;
                }
                let after_args = after_open[i + 1..].trim_start();
                if after_args.starts_with('(') {
                    out.push((format!("__anon@{line_no}"), ident.to_string()));
                }
                search_from = abs;
            }
        }
    }
    out
}

/// Parse the optional `{public [a, b, ...]}` annotation on the
/// `component main` declaration line.  Returns the list of public
/// input-signal names in source order.  Returns an empty vector when
/// no annotation is present (default Circom behaviour: every main
/// input is private to the prover).
///
/// Closes the M12 deferred coverage gap for the `public` annotation:
/// the recorder surfaces this set via a `register_special_event`
/// (EvmEvent kind, metadata `public_signals`) at the start of the
/// main call frame so debugger consumers can render which inputs
/// are proof-visible.
fn find_main_public_signals(source: &str) -> Vec<String> {
    for line_text in source.lines() {
        let trimmed = line_text.trim();
        if !trimmed.starts_with("component main") {
            continue;
        }
        // Locate the `{public [...]}` block — it sits between
        // `component main` and the `=`.
        let Some(eq_pos) = trimmed.find('=') else {
            continue;
        };
        let header = &trimmed[..eq_pos];
        let Some(open_brace) = header.find('{') else {
            return Vec::new();
        };
        let Some(close_brace) = header[open_brace + 1..].find('}') else {
            return Vec::new();
        };
        let inner = &header[open_brace + 1..open_brace + 1 + close_brace];
        let inner = inner.trim();
        let Some(after_public) = inner.strip_prefix("public") else {
            return Vec::new();
        };
        let after_public = after_public.trim();
        let Some(open_bracket) = after_public.find('[') else {
            return Vec::new();
        };
        let Some(close_bracket) = after_public[open_bracket + 1..].find(']') else {
            return Vec::new();
        };
        let names = &after_public[open_bracket + 1..open_bracket + 1 + close_bracket];
        return names
            .split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::evaluator::AssignedSignal;

    #[test]
    fn only_places_in_the_circuits_own_files_are_read_from_circoms_errors() {
        let files =
            [("/p/a.circom", "1\n2\n3"), ("/p/b.circom", "1")].map(|(path, text)| SourceFile {
                path: path.into(),
                text: text.to_string(),
            });
        let output = "error[T1]: text \"/p/b.circom\":1:1\n\
             \x20 \x1b[34m┌─\x1b[0m \"/p/a.circom\":3:7\n\
             \x20 \x1b[34m│\x1b[0m\n\
             3 \x1b[34m│\x1b[0m ┌─ \"/p/b.circom\":1:1\n\
             \x20 ┌─ \"/p/a.circom\":3:1\n\
             \x20 ┌─ \"/p/a.circom\":4:1\n\
             \x20 ┌─ \"/p/b.circom\":0:1\n\
             \x20 ┌─ \"/p/b.circom\":word:1\n\
             \x20 ┌─ \"/p/c.circom\":1:1\n";
        let places = error_places(output, &files);
        assert_eq!(places, [(Path::new("/p/a.circom"), 3)]);
    }

    #[test]
    fn test_fnv_hash_consistency() {
        let h = fnv_hash("in");
        assert_ne!(h, 0, "FNV hash should be non-zero");
        assert_eq!(fnv_hash("in"), fnv_hash("in"));
        assert_ne!(fnv_hash("in"), fnv_hash("out"));
    }

    #[test]
    fn test_bigint_conversions() {
        let val = BigUint::from(42u64);
        let arr = to_array32_le(&val, 8);
        let roundtrip = from_array32_le(&arr);
        assert_eq!(val, roundtrip);

        let zero = BigUint::from(0u64);
        let arr = to_array32_le(&zero, 8);
        let roundtrip = from_array32_le(&arr);
        assert_eq!(zero, roundtrip);

        let large = BigUint::from(u64::MAX);
        let arr = to_array32_le(&large, 8);
        let roundtrip = from_array32_le(&arr);
        assert_eq!(large, roundtrip);
    }

    #[test]
    fn test_value_mismatch_names_the_signal() {
        let symbols = vec![
            SymbolEntry {
                witness_index: 1,
                name: "a".to_string(),
                full_name: "main.a".to_string(),
            },
            SymbolEntry {
                witness_index: 2,
                name: "b".to_string(),
                full_name: "main.b".to_string(),
            },
        ];
        let assigned = |name: &str, value: u8| AssignedSignal {
            name: name.to_string(),
            value: value.into(),
            line: 3,
        };
        let check = |assigned: Vec<AssignedSignal>| {
            let result = EvalResult {
                events: Vec::new(),
                outputs: HashMap::new(),
                components: Vec::new(),
                assigned,
                stop: None,
            };
            let witness = [1u8, 5, 6].map(BigUint::from);
            value_mismatch(&result, &symbols, &witness)
        };
        assert_eq!(
            check(vec![assigned("main.a", 5), assigned("main.b", 6)]),
            None
        );
        let wrong = check(vec![assigned("main.a", 5), assigned("main.b", 7)]).unwrap();
        assert!(
            wrong.contains("`main.b` (line 3): the recorder computed 7, Circom 6"),
            "{wrong}"
        );
        let missing = check(vec![assigned("main.a", 5)]).unwrap();
        assert!(
            missing.contains("`main.b`: Circom computed 6, the recorder nothing"),
            "{missing}"
        );
    }

    #[test]
    fn test_number_record_keeps_every_digit() {
        let type_id = TypeId(0);
        for n in [0u64, 42, i64::MAX as u64] {
            let expected = ValueRecord::Int {
                i: n as i64,
                type_id,
            };
            assert_eq!(number_record(&BigUint::from(n), type_id), expected);
        }
        for n in [
            BigUint::from(i64::MAX as u64) + 1u8,
            Field::default().neg(&1u8.into()),
        ] {
            let ValueRecord::BigInt { b, negative, .. } = number_record(&n, type_id) else {
                panic!("{n} needs a BigInt");
            };
            assert!(!negative);
            assert_eq!(BigUint::from_bytes_be(&b), n);
        }
    }

    #[test]
    fn test_parse_signal_declarations() {
        let source = r#"
template FlowTest() {
    signal input in;
    signal a;
    signal b;
    signal output out;
}
"#;
        let signals = parse_signal_declarations(source);
        assert_eq!(signals.len(), 4);
        assert_eq!(signals[0].name, "in");
        assert_eq!(signals[0].kind, SignalKind::Input);
        assert_eq!(signals[1].name, "a");
        assert_eq!(signals[1].kind, SignalKind::Intermediate);
        assert_eq!(signals[2].name, "b");
        assert_eq!(signals[2].kind, SignalKind::Intermediate);
        assert_eq!(signals[3].name, "out");
        assert_eq!(signals[3].kind, SignalKind::Output);
    }

    #[test]
    fn test_parse_signal_assignments() {
        let source = r#"
    a <== 10;
    b <== 32;
    sum_val <== a + b;
    doubled <== sum_val * 2;
    out <== doubled + a;
"#;
        let assignments = parse_signal_assignments(source);
        assert_eq!(assignments.len(), 5);
        assert_eq!(assignments[0].target, "a");
        assert_eq!(assignments[1].target, "b");
        assert_eq!(assignments[2].target, "sum_val");
        assert_eq!(assignments[3].target, "doubled");
        assert_eq!(assignments[4].target, "out");
    }

    #[test]
    fn test_parse_template_definitions() {
        let source = "template FlowTest() {\n}\n";
        let templates = parse_template_definitions(source);
        assert_eq!(templates.len(), 1);
        assert_eq!(templates[0].name, "FlowTest");
        assert_eq!(templates[0].line, 1);
        // Empty body — no `signal input` declarations.
        assert!(templates[0].input_signals.is_empty());
    }

    #[test]
    fn test_parse_template_definitions_collects_input_signals() {
        // The parser must surface each `signal input <name>;` declaration
        // inside a template body, in source order, so audit checklist (c)'s
        // `writer.arg(name, value)` staging path has data to emit.
        // This mirrors the structure of `component_test.circom` where
        // `Adder` has two input signals (`a`, `b`).
        let source = "template Adder() {\n\
                      \x20\x20\x20\x20signal input a;\n\
                      \x20\x20\x20\x20signal input b;\n\
                      \x20\x20\x20\x20signal output out;\n\
                      \x20\x20\x20\x20out <== a + b;\n\
                      }\n\
                      template Outer() {\n\
                      \x20\x20\x20\x20signal input x;\n\
                      \x20\x20\x20\x20signal output y;\n\
                      \x20\x20\x20\x20y <== x;\n\
                      }\n";
        let templates = parse_template_definitions(source);
        assert_eq!(templates.len(), 2);
        assert_eq!(templates[0].name, "Adder");
        assert_eq!(
            templates[0].input_signals,
            vec!["a".to_string(), "b".to_string()]
        );
        assert_eq!(templates[1].name, "Outer");
        assert_eq!(templates[1].input_signals, vec!["x".to_string()]);
    }

    #[test]
    fn test_parse_component_instances() {
        let source = "template ComponentTest() {\n\
                      \x20\x20\x20\x20component adder = Adder();\n\
                      }\n\
                      component main = ComponentTest();\n";
        let components = parse_component_instances(source);
        assert_eq!(
            components,
            vec![
                ComponentInstance {
                    name: "adder".to_string(),
                    template_name: "Adder".to_string(),
                    line: 2,
                    // `adder` is declared inside the `ComponentTest`
                    // template body, so its parent_template tracks that.
                    parent_template: Some("ComponentTest".to_string()),
                },
                ComponentInstance {
                    name: "main".to_string(),
                    template_name: "ComponentTest".to_string(),
                    line: 4,
                    // `component main = ...` is at file scope, so it has
                    // no parent template body — it's the root.
                    parent_template: None,
                },
            ]
        );
    }

    #[test]
    fn test_order_components_by_nesting_three_deep_chain() {
        // Mirror the nesting structure of nested_template_test.circom:
        // file scope:  component main = NestedTemplate()  (line 35)
        // NestedTemplate body: component middle = Middle()  (line 31)
        // Middle body:         component inner = Inner()    (line 24)
        //
        // The parser visits them in source-line order [inner, middle, main],
        // but `order_components_by_nesting` must reshape that into nesting
        // order [main (NestedTemplate), middle, inner] so the recorder
        // emits an N-deep template chain as N nested call_entry events.
        let inner = ComponentInstance {
            name: "inner".to_string(),
            template_name: "Inner".to_string(),
            line: 24,
            parent_template: Some("Middle".to_string()),
        };
        let middle = ComponentInstance {
            name: "middle".to_string(),
            template_name: "Middle".to_string(),
            line: 31,
            parent_template: Some("NestedTemplate".to_string()),
        };
        let main = ComponentInstance {
            name: "main".to_string(),
            template_name: "NestedTemplate".to_string(),
            line: 35,
            parent_template: None,
        };
        let components = vec![inner.clone(), middle.clone(), main.clone()];

        let ordered = order_components_by_nesting(&components);
        let names: Vec<&str> = ordered.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["main", "middle", "inner"]);
    }

    #[test]
    fn test_order_components_by_nesting_two_siblings() {
        // Mirror signal_hierarchy_test.circom: `main = SignalHierarchy()`
        // contains two siblings `add5` and `mul2`, in source order.  The
        // nesting-order traversal must preserve sibling source order so
        // recorders emit the calls in the order users see them in the
        // file (`[SignalHierarchy, add5, mul2]`).
        let add5 = ComponentInstance {
            name: "add5".to_string(),
            template_name: "Add5".to_string(),
            line: 33,
            parent_template: Some("SignalHierarchy".to_string()),
        };
        let mul2 = ComponentInstance {
            name: "mul2".to_string(),
            template_name: "Mul2".to_string(),
            line: 34,
            parent_template: Some("SignalHierarchy".to_string()),
        };
        let main = ComponentInstance {
            name: "main".to_string(),
            template_name: "SignalHierarchy".to_string(),
            line: 41,
            parent_template: None,
        };
        let components = vec![add5.clone(), mul2.clone(), main.clone()];

        let ordered = order_components_by_nesting(&components);
        let names: Vec<&str> = ordered.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["main", "add5", "mul2"]);
    }

    #[test]
    fn test_parse_sym_file() {
        let dir = tempfile::tempdir().unwrap();
        let sym_path = dir.path().join("test.sym");
        std::fs::write(&sym_path, "1,1,0,main.out\n2,-1,0,main.in\n3,-1,0,main.a\n").unwrap();

        let entries = parse_sym_file(&sym_path).unwrap();
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].witness_index, 1);
        assert_eq!(entries[0].name, "out");
        assert_eq!(entries[1].witness_index, 2);
        assert_eq!(entries[1].name, "in");
        assert_eq!(entries[2].witness_index, 3);
        assert_eq!(entries[2].name, "a");
    }

    #[test]
    fn test_parse_sym_file_with_sub_components() {
        let dir = tempfile::tempdir().unwrap();
        let sym_path = dir.path().join("test.sym");
        std::fs::write(
            &sym_path,
            "1,1,0,main.out\n2,-1,0,main.adder.a\n3,-1,0,main.adder.b\n4,2,0,main.adder.out\n",
        )
        .unwrap();

        let entries = parse_sym_file(&sym_path).unwrap();
        assert_eq!(entries.len(), 4);
        assert_eq!(entries[0].name, "out");
        assert_eq!(entries[0].full_name, "main.out");
        assert_eq!(entries[1].name, "adder.a");
        assert_eq!(entries[1].full_name, "main.adder.a");
        assert_eq!(entries[2].name, "adder.b");
        assert_eq!(entries[2].full_name, "main.adder.b");
        assert_eq!(entries[3].name, "adder.out");
        assert_eq!(entries[3].full_name, "main.adder.out");
    }

    #[test]
    fn test_parse_sym_file_with_arrays() {
        let dir = tempfile::tempdir().unwrap();
        let sym_path = dir.path().join("test.sym");
        std::fs::write(
            &sym_path,
            "1,-1,0,main.values[0]\n2,-1,0,main.values[1]\n3,-1,0,main.values[2]\n4,1,0,main.out\n",
        )
        .unwrap();

        let entries = parse_sym_file(&sym_path).unwrap();
        assert_eq!(entries.len(), 4);
        assert_eq!(entries[0].name, "values[0]");
        assert_eq!(entries[1].name, "values[1]");
        assert_eq!(entries[2].name, "values[2]");
        assert_eq!(entries[3].name, "out");
    }

    #[test]
    fn test_parse_signal_hierarchy_simple() {
        let path = parse_signal_hierarchy("main.out");
        assert_eq!(path.depth(), 2);
        assert_eq!(path.leaf_name(), "out");
    }

    #[test]
    fn test_parse_signal_hierarchy_sub_component() {
        let path = parse_signal_hierarchy("main.adder.out");
        assert_eq!(path.depth(), 3);
        assert_eq!(path.components[1].name, "adder");
        assert_eq!(path.leaf_name(), "out");
        let comp_path = path.component_path();
        assert_eq!(comp_path.len(), 1);
        assert_eq!(comp_path[0].name, "adder");
    }

    #[test]
    fn test_parse_signal_hierarchy_array() {
        let path = parse_signal_hierarchy("main.values[0]");
        assert_eq!(path.depth(), 2);
        assert_eq!(path.leaf_name(), "values");
        assert_eq!(path.leaf_index(), Some(0));
    }

    #[test]
    fn test_parse_signal_hierarchy_deep() {
        let path = parse_signal_hierarchy("main.component.sub_signal");
        assert_eq!(path.depth(), 3);
        assert_eq!(path.components[0].name, "main");
        assert_eq!(path.components[1].name, "component");
        assert_eq!(path.components[2].name, "sub_signal");
        assert_eq!(path.full_name(), "main.component.sub_signal");
    }

    #[test]
    fn test_build_hierarchy_from_sym_entries() {
        use crate::signal_hierarchy::build_hierarchy;

        let signals = vec![
            ("main.in".to_string(), 5),
            ("main.adder.a".to_string(), 10),
            ("main.adder.b".to_string(), 20),
            ("main.adder.out".to_string(), 30),
            ("main.out".to_string(), 30),
        ];
        let hierarchy = build_hierarchy(&signals);

        let main_sigs = hierarchy.get_signals_for_component(&["main"]);
        assert_eq!(main_sigs.len(), 2);

        let adder_sigs = hierarchy.get_signals_for_component(&["main", "adder"]);
        assert_eq!(adder_sigs.len(), 3);

        let children = hierarchy.get_child_components(&["main"]);
        assert!(children.contains(&"adder".to_string()));
    }

    #[test]
    fn test_build_hierarchy_with_arrays() {
        use crate::signal_hierarchy::build_hierarchy;

        let signals = vec![
            ("main.values[0]".to_string(), 100),
            ("main.values[1]".to_string(), 200),
            ("main.values[2]".to_string(), 300),
            ("main.out".to_string(), 600),
        ];
        let hierarchy = build_hierarchy(&signals);

        let arr = hierarchy.get_array_signals(&["main"], "values");
        assert_eq!(arr.len(), 3);
        assert_eq!(arr[0], (0, 100));
        assert_eq!(arr[1], (1, 200));
        assert_eq!(arr[2], (2, 300));
    }
}
