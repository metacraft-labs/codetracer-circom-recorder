## codetracer-circom-recorder

A recorder for Circom zero-knowledge circuits that produces [CodeTracer](https://github.com/metacraft-labs/CodeTracer) traces.

> **Note:** This project is in early development. APIs and trace formats may change.
> We welcome contributions and discussion!

### Overview

`codetracer-circom-recorder` compiles Circom circuits, generates and
executes the witness (via WASM or C++ backend), and captures
signal-level execution traces in the canonical CodeTracer CTFS
multi-stream format. Signal values are recorded with their full
hierarchical paths so you can inspect every intermediate computation in
the circuit.

### Building

```bash
cargo build
```

Or enter the Nix dev shell first (provides the `circom` compiler):

```bash
nix develop
cargo build
```

### Usage

#### Record a Circom circuit

```bash
codetracer-circom-recorder record <file.circom> --out-dir <dir> [--input <input.json>] [--backend wasm|cpp]
```

Compiles the `.circom` source file, runs the generated witness
calculator, captures the execution trace, and writes a CTFS trace
bundle to `--out-dir`. The `--backend` flag selects the witness
generation strategy (WASM by default, or C++ for native compilation).

`--input` names a JSON file with the values of the circuit's input
signals, in the format that Circom's witness calculator and snarkjs
read: `{ "a": "3", "b": ["1", "2"] }`. Every input signal needs a value.
Without `--input` every input signal is 0, and a correct circuit can
fail its constraints; the recorder then says so.

The recorder always writes traces in the canonical CodeTracer CTFS
multi-stream format, a single `.ct` container. There is no
`--format` flag — see "Converting traces" below for human-readable
output.

A recording carries the text of the circuit and of every file it
includes in `<dir>/files/`, as the recorder read it, also when the
circuit fails a constraint. Each has its absolute path as its name there
(`files/home/me/main.circom`). So the recording shows the lines it was
made from after a file was changed, and on another computer. Keep
`files/` beside the `.ct` file, open the folder that holds both, and use
one `--out-dir` for each recording. Recordings made on Windows don't
carry the texts yet.

When Circom does not compile the circuit, the recording lists and
carries the main file only. It says which lines the errors are in and
which files are missing, but not what Circom printed; that is on the
terminal. Of a main file that was given through a link, it has the path and
not the text then. A file that is larger than 16 MB, or was changed while Circom
ran, is listed but not carried, and a warning names it. So is, on Unix, a
file with a `\` in its path, which CodeTracer takes for a separator.

#### Converting traces to JSON / text

The recorder is CTFS-only. To convert a recorded `.ct` bundle to a
human-readable form, use `ct print` from
[`codetracer-trace-format-nim`](https://github.com/metacraft-labs/codetracer-trace-format-nim):

```bash
ct-print --json <recording-dir>/<program>.ct
```

`ct-print` accepts `--json`, `--json-events`, `--summary`, and
`--follow` modes; see its `--help` for details. This conversion path
is the canonical way to produce textual oracles for golden-snapshot
tests, debugging, and interop with non-CodeTracer tools.

### Architecture

The recorder is structured around the following modules in `src/`:

| Module                | Purpose                                                               |
| --------------------- | --------------------------------------------------------------------- |
| `main.rs`             | CLI entry point (clap)                                                |
| `recorder.rs`         | Top-level recording orchestration                                     |
| `tracer.rs`           | Step-level trace capture during witness generation                    |
| `evaluator.rs`        | Circom parser and evaluator                                           |
| `field.rs`            | Arithmetic modulo the circuit's prime                                 |
| `inputs.rs`           | Input signal values from a JSON file                                  |
| `recording_files.rs`  | Source texts that a recording carries in `files/`                     |
| `source_map.rs`       | Mapping between witness computation steps and Circom source locations |
| `cpp_witness.rs`      | C++ witness generator integration                                     |
| `signal_hierarchy.rs` | Hierarchical signal path resolution (e.g. `main.a.b[0]`)              |
| `lib.rs`              | Public library API                                                    |

### Testing

```bash
cargo test
bash tests/verify-cli-convention-no-silent-skip.sh
```

Or via `just`:

```bash
just test
```

Test programs live in:

- `test-programs/circom/` -- Circom circuit examples

### Environment variables

The recorder respects the standard CodeTracer recorder env-var contract
defined in `Recorder-CLI-Conventions.md` §5:

| Variable                               | CLI equivalent | Description                                                                                                                |
| -------------------------------------- | -------------- | -------------------------------------------------------------------------------------------------------------------------- |
| `CODETRACER_CIRCOM_RECORDER_OUT_DIR`   | `--out-dir`    | Fallback output directory when `--out-dir` is omitted. The CLI flag always wins.                                           |
| `CODETRACER_CIRCOM_RECORDER_DISABLED`  | —              | Set to `1` or `true` to run the recorder in pass-through mode (no trace artefacts written).                                |
| `CODETRACER_CIRCOM_RECORDER_LOG_LEVEL` | —              | Recorder log verbosity (advisory; the Circom recorder currently logs to stderr unconditionally).                           |
| `CIRCOM_BIN`                           | —              | Path to the upstream `circom` compiler binary. Defaults to `circom` on `$PATH`. Use `nix develop` to get it automatically. |

### Contributing

We'd be very happy if the community finds this useful, and if anyone wants to:

- Use and test the Circom support or CodeTracer.
- Provide feedback and discuss alternative implementation ideas: in the issue tracker, or in our [discord](https://discord.gg/qSDCAFMP).
- Contribute code to enhance the Circom support of CodeTracer.
- Provide [sponsorship](https://opencollective.com/codetracer), so we can hire dedicated full-time maintainers for this project.

### Legal info

LICENSE: MIT

Copyright (c) 2025 Metacraft Labs Ltd
