## Reprobuild dev env + build recipe for codetracer-circom-recorder.
##
## Mirrors the dev shell declared in ``flake.nix`` (Linux/macOS) and
## the Windows DIY env declared in ``env.ps1``. ``repro build`` /
## ``repro test`` reproduce the same artefacts and the same test set
## that ``just build`` / ``just test`` produce today.
##
## Per ``codetracer-specs/Repo-Requirements.md`` §2.8 the recipe
## expresses build and test execution NATIVELY through typed-tool
## edges (`cargo.build`, `cargo.test`). It does NOT delegate to
## `shell(command = "bash scripts/...")` wrappers for the Rust build /
## test — delegation defeats the engine's incremental-build,
## action-cache, per-test invalidation, and the CI sharding the engine
## grows into per ``reprobuild-specs/CI-Sharding.md``. The THREE
## ``sh.shell`` edges below wrap the repo's shell verification scripts
## — the CLI-convention check, its target-directory regression test and
## the Cargo.lock-matches-trace-format check. None is a cargo target;
## all are POSIX-shell assertion harnesses that ``just test`` runs (see
## ``Justfile`` ``test-portable:``), so each is modelled as its own
## execute edge rather than dropped.
##
## On Windows the recipe drives real reprobuild tool provisioning via
## the tarball entries the ``uses:`` packages declare (cargo, rustc,
## nim, nimble, capnp). On Linux/macOS the Nix flake continues to
## supply the same toolchain. Either path produces byte-equivalent
## build outputs and the same test pass/fail set — CI cross-checks this
## through the side-by-side `ci.yml` (nix) + `ci-reprobuild.yml`
## (reprobuild) flow per Repo-Requirements §2.9.
##
## **This repo is a Rust CONSUMER of two sibling crates, but NOT a
## reprobuild ``uses: "<sibling>"`` consumer.** The recorder's
## ``Cargo.toml`` pulls in two crates from the sibling
## ``codetracer-trace-format`` repo via cargo ``path`` dependencies:
## ``codetracer_trace_types`` (``path =
## "../codetracer-trace-format/codetracer_trace_types"``) and
## ``codetracer_trace_writer_nim`` (``path =
## "../codetracer-trace-format/codetracer_trace_writer_nim"``). Both are
## resolved and compiled INSIDE cargo — out of reprobuild's reach — so
## they are NOT reprobuild library-threaded ``uses:`` consumptions (the
## SC-11 develop-mode src-threading applies only to reprobuild's own
## ``nim.c`` edges, and ``codetracer-trace-format`` is a Rust workspace,
## not a Nim-library sibling in the AVAILABLE set). This matches how the
## sibling recorders (evm, cairo, …) model the identical dependency:
## the toolchain floor for the Nim FFI that
## ``codetracer_trace_writer_nim``'s ``build.rs`` compiles at cargo
## build time (``nim`` + ``nimble`` + ``capnp`` + ``zstd``) is declared
## in ``uses:``, and cargo does the cross-crate wiring itself.
##
## **Per-test platform gating.** ``just test`` is ``cargo test
## --locked`` bracketed by the shell verification scripts (Cargo.lock
## against trace-format first, the CLI convention and its
## target-directory regression test last)
## — no test FILE in this repo carries a per-host gate. ``tests/test_tracer.rs``
## and ``tests/test_ctfs_audit.rs`` contain no ``#[cfg(target_os =
## …)]`` / ``#[ignore]`` selection (they compile ``.circom`` fixtures
## via the pinned ``circom`` compiler and assert on the produced CTFS
## bundle on every host cargo + circom support), so the single
## whole-workspace ``cargo.test`` execute edge below matches the repo's
## own ``just test`` one-for-one — there is no per-OS partition to
## model. The shell verify edges are
## POSIX-portable (``bash``) and are likewise unconditional.
##
## **Tool provisioning.** ``defaultToolProvisioning "path"`` matches the
## canonical Rust-recorder recipes: the nix dev shell puts ``cargo`` /
## ``rustc`` / ``nim`` / ``nimble`` / ``capnp`` / ``circom`` / ``zstd``
## on ``PATH`` (and ``PKG_CONFIG_PATH`` for libzstd + openssl), so the
## weak-local PATH resolver is the right default. Without it ``repro
## build`` refuses to run with "typed tool provisioning is required for
## uses declarations".
##
## Circom: tests compile .circom sources via the pinned circom 2.1.5.

import std/os
import repro_project_dsl
import tools/source_inputs
import repro_dsl_stdlib/foreign_env
import repro_dsl_stdlib/packages/sh
# The definitions of tools `uses:` names that the imports above do not define.
# Nix-mode tool provisioning (REPRO_TOOL_PROVISIONING=nix, which CI selects on
# NixOS runners) realizes a tool only from a definition in scope when the
# recipe compiles. Without `tar` it refuses before any test runs, with
# "carries no realization of any kind"; path mode never reads the definition,
# so only a nix-mode run shows the gap. `just` resolves without its import
# today, but not through anything this recipe imports, so it is imported
# explicitly too. tests/verify-recipe-tools-resolve-under-nix-provisioning.sh
# checks every `uses:` tool.
import repro_dsl_stdlib/packages/tar
import repro_dsl_stdlib/packages/just
import repro_dsl_stdlib/packages/node
import "../codetracer-trace-format-nim/build_writer_artifacts"

when not defined(windows):
  import circom_bus_sdk_tools

package codetracer_circom_recorder:
  defaultToolProvisioning "path"

  # CI clones these siblings beside the checkout (.github/sibling-repos, and
  # the `siblings:` lists in cross-repo-tests.yml and ci-windows-diy.yml), and
  # the clone actions resolve each one from the committed lock, so the lock
  # must pin them. No build edge declares them with `uses:`: they are pinned,
  # not used.
  pinned:
    "codetracer"
    "codetracer-trace-format"
    "codetracer-trace-format-nim"
    "codetracer-vscode-extension"
    "nix-blockchain-development"

  uses:
    # Rust toolchain — declared by version so the tarball-direct
    # provisioning entries in repro_dsl_stdlib/packages/cargo.nim /
    # rustc.nim resolve on Windows. On Linux/macOS the nix flake
    # supplies the same versions.
    "rustc >=1.85"
    "cargo >=1.85"
    # C compiler driver — rustc links through `cc`, and build scripts
    # (cc-rs, the Nim FFI) compile C. Declaring it puts its directory on
    # every cargo edge's PATH. Windows Cargo retains MSVC; the owning
    # ct-print constructor separately uses GCC on Windows. Declaring this
    # decoder compiler does not qualify native MSVC provisioning.
    when defined(linux) or defined(windows):
      "gcc"
    elif defined(macosx):
      "clang"

    # Nim toolchain — the sibling ``codetracer_trace_writer_nim`` crate's
    # build.rs compiles a Nim FFI static library at cargo build time via
    # ``nim c``; ``nimble`` resolves that FFI's nimble requirements.
    "nim >=2.2 <3.0"
    "nimble"

    # Cap'n Proto schema compiler used by the trace-format crates'
    # build.rs (``capnpc`` over the trace schema).
    "capnp"

    # libzstd headers + library, needed when linking the Nim FFI
    # static library into the cargo build (the FFI's C output
    # ``#include``s ``zstd.h`` and the CBOR+Zstd writer links libzstd).
    "zstd"
    # zstd.h + libzstd for the sibling ct-print edge
    # (``build_writer_artifacts.buildCtPrint`` compiles and links against
    # them; ``zstd`` is the CLI only). The ct-print edge needs both on every
    # host, so this is declared on Windows too: there reprobuild provisions
    # ``zstd-dev`` from a tarball whose prefix holds ``zstd.h`` and a static
    # ``libzstd.a``, which ct-print links with ``-lzstd``. The constructor
    # cannot provision a tool from inside ``build:`` and refuses a recipe
    # that omits any of ``CtPrintToolSelectors`` (the C compiler plus
    # ``zstd-dev``), on Windows as on POSIX.
    "zstd-dev"

    # pkg-config + OpenSSL — openssl-sys consults pkg-config to find
    # OpenSSL on Linux/macOS. The Windows build uses the rustls-tls
    # feature instead so neither is on the windows toolchain floor.
    when not defined(windows):
      "pkg-config"
      "openssl"

    # POSIX shell — drives the shell verification edges below, the
    # same ``bash tests/verify-cli-convention-no-silent-skip.sh``,
    # ``bash tests/test_cli_verifier_honours_cargo_target_dir.sh`` and
    # ``bash tests/verify-cargo-lock-matches-trace-format.sh`` steps
    # ``just test`` runs.
    "sh"
    "bash"
    "dirname"
    "grep"
    "git"
    # The rest of what ``verify-cargo-lock-matches-trace-format.sh`` runs:
    # it unpacks a ``git archive`` of the pinned trace-format revision
    # (``tar``), builds a scratch shadow workspace (``mktemp``, ``mkdir``,
    # ``cp``, ``ln``, ``basename``, ``rm``) and compares the re-resolved
    # lock with the committed one (``cmp``, ``diff``, ``head``, ``cat``).
    # Its edge's PATH is built from these declarations, and the script
    # refuses to run when one is missing.
    "tar"
    "mktemp"
    "mkdir"
    "cp"
    "ln"
    "basename"
    "rm"
    "cmp"
    "diff"
    "head"
    "cat"
    # ``test_cli_verifier_honours_cargo_target_dir.sh`` also marks its
    # planted stale binary executable and finds the stub's build by name.
    "chmod"
    "find"
    # just runs the Justfile recipes, which CI's cross-check steps call
    # through `dev-exec` (`repro exec`), so it must be declared here: the
    # activated environment's PATH is the runner's plus the declared tools,
    # and the Windows runner has no `just`.
    "just"
    # ``just test`` (and ``just lint``) start with ``python3 -m unittest``
    # over ``tests/test_canonical_hook_ownership.py``, so the cross-check
    # needs python3 in the activated environment. The flake dev shell
    # supplies it on Linux/macOS; on Windows reprobuild realizes it, although
    # the Windows cross-check runs ``just test-portable``, which leaves those
    # POSIX-only tests out (see the Justfile).
    "python3"

    # Language-specific compiler / runtime tool. ``circom`` compiles the
    # ``.circom`` test fixtures the integration tests record against; it
    # is provisioned by ensure-circom.ps1 on Windows.
    "circom"
    when not defined(windows):
      "circom-bus"
    # The witness tests run the calculator that ``circom`` generates, a
    # Node.js script, and compare its values with the recording.
    "node"
    # `choco pack` / `choco push` in .github/workflows/publish-chocolatey.yml.
    # Windows-guarded because Chocolatey is a Windows package manager with no
    # POSIX build, so an unguarded entry would fail to resolve on Linux/macOS.
    when defined(windows):
      "chocolatey"

  executable codetracerCircomRecorder:
    name: "codetracer-circom-recorder"

  devEnv:
    when not defined(windows):
      useFlakeDevShell()

    activity "default"

  build:
    # ---- Primary build edge (the `default` collection) ----------------
    #
    # Native cargo build for the recorder binary. Enrolled into the
    # conventional ``default`` collection per
    # reprobuild-specs/Build-Graph-Collections.md §"`default`"; this
    # makes ``repro build`` (no positional target) materialise this
    # edge's closure.
    #
    # ``locked = true`` because this repo DOES check in ``Cargo.lock``
    # (``git ls-files`` tracks it): the build must fail rather than
    # silently regenerate the lock if a member's ``Cargo.toml`` or a
    # sibling path-dep's resolution drifts from the pinned lock.
    #
    # The recorder has no ``build.rs`` of its own; the only inputs are
    # the manifest, the lock, and the ``src`` tree. The sibling
    # trace-format crates cargo pulls in via ``path`` deps are tracked
    # per-crate at action-end by cargo's own ``.d`` depfiles under
    # ``target/*/deps`` (the makeDepfile dependency policy the cargo
    # package declares).
    const binarySuffix = (when defined(windows): ".exe" else: "")
    const recorderBinary =
      "target/debug/codetracer-circom-recorder" & binarySuffix

    let recorderBuild = cargo.build(
      locked = true,
      release = false,
      actionId = "codetracer-circom-recorder.cargo-build",
      extraInputs = @[
        "Cargo.toml", "Cargo.lock",
        "src"
      ],
      extraOutputs = @[recorderBinary])
    discard collect("default", @[recorderBuild])

    # Preserve the original explicit `just build-release` shipping profile.
    let recorderReleaseBuild = cargo.build(
      locked = true,
      release = true,
      actionId = "codetracer-circom-recorder.cargo-build-release",
      extraInputs = @["Cargo.toml", "Cargo.lock", "src"],
      extraOutputs = @["target/release/codetracer-circom-recorder" & binarySuffix])
    discard collect("release", @[recorderReleaseBuild])

    # ---- Test-binary build + run edges (the `test` collection) -------
    #
    # Two-stage shape per Repo-Requirements.md §2.8: `cargo.test(noRun =
    # true)` builds every cargo test binary into
    # `target/debug/deps/<crate>-<hash>` (the engine tracks the deps
    # directory as the build edge's effect set because the hashed
    # filename floats with input content); `cargo.test(noRun = false)`
    # then runs the binaries in one cargo invocation. The execute edge
    # depends on the build edge so the engine only re-runs tests when
    # an input changed since the last successful execution.
    #
    # Per-test execute edges fall out automatically once the
    # ct-test-runner cargo adapter lands per
    # reprobuild-specs/Test-Edges-And-Parallel-Runner.milestones.org
    # §M4 — the whole-binary edge becomes a fan-out point without
    # changing this recipe.

    const nimRoot = "../codetracer-trace-format-nim"
    const traceRoot = "../codetracer-trace-format"
    let traceManifestInputs = @[traceRoot / "Cargo.toml", traceRoot / "Cargo.lock",
      nimRoot / "build_ffi.nims", nimRoot / "build_ffi_flags.nim",
      nimRoot / "config.nims", nimRoot / "nim.cfg",
      nimRoot / "codetracer_trace_format.nimble"]
    # Recognized-format Cargo depfiles do not record runtime fixture reads.
    # Enumerate every genuine file and register actual recursive membership.
    let completeTestSourceInputs = completeRegularSourceInputs(
      packageProjectRoot(currentOwningPackage()),
      @["src", "tests", "test-programs",
        traceRoot / "codetracer_trace_types", traceRoot / "codetracer_trace_writer_nim",
        traceRoot / "codetracer_trace_reader", traceRoot / "codetracer_ctfs",
        traceRoot / "codetracer_trace_format_capnp",
        traceRoot / "codetracer_trace_format_cbor_zstd",
        traceRoot / "codetracer_trace_writer", nimRoot / "src", nimRoot / "include"])
    let testsBuild = cargo.test(
      locked = true,
      noRun = true,
      actionId = "codetracer-circom-recorder.cargo-test-build",
      extraInputs = @[
        "Cargo.toml", "Cargo.lock",
        "src", "tests", "test-programs"
      ] & traceManifestInputs & completeTestSourceInputs,
      extraOutputs = @["target/debug/deps"])

    # The decoder edge runs after the test build: that build's
    # ``codetracer_trace_writer_nim`` ``build.rs`` is what installs the
    # sibling's nimble ``requires`` (``results``, ``stew``) into the nimble
    # path ``buildCtPrint``'s compile resolves them from (its doc comment
    # asks a recorder to pass that edge here).
    let decoderBuild = buildCtPrint(nimRoot, after = @[testsBuild.action])
    let decoderBinary = ctPrintPath(nimRoot)

    let testsRun = cargo.test(
      locked = true,
      actionId = "codetracer-circom-recorder.cargo-test-run",
      after = @[testsBuild.action, decoderBuild],
      extraInputs = @[
        "Cargo.toml", "Cargo.lock",
        "src", "tests", "test-programs",
        "target/debug/deps", decoderBinary
      ] & traceManifestInputs & completeTestSourceInputs)

    # ---- CLI-convention verification edge -----------------------------
    #
    # ``just test`` runs ``bash
    # tests/verify-cli-convention-no-silent-skip.sh`` after ``cargo
    # test``. The script asserts the recorder's ``--help`` / ``--version``
    # surface complies with ``Recorder-CLI-Conventions.md`` (no
    # ``--format`` leak, ``--out-dir`` / ``ct print`` present, the two
    # env-var fallbacks referenced in source). It is not a cargo target,
    # so it is modelled as its own ``sh.shell`` execute edge rather than
    # dropped — reproducing the repo's full ``just test`` set. The script
    # itself does ``cargo build --locked --quiet`` (a no-op once the
    # recorder is built), then runs the freshly-built debug binary through
    # ``cargo run --locked --quiet --bin codetracer-circom-recorder``, so
    # it follows whatever target directory Cargo is configured with;
    # ``after`` the cargo test-run edge preserves canonical
    # full-Cargo-before-CLI ordering.
    # Non-cacheable: the script inspects a runtime binary via
    # automatic monitoring and asserts on ``--help`` text, so it is
    # re-run every ``repro test`` pass (matching ``just test``).
    let cliVerify = shell(
      command = "bash tests/verify-cli-convention-no-silent-skip.sh",
      actionId = "codetracer-circom-recorder.verify-cli-convention",
      after = @[testsRun.action],
      extraInputs = @[
        "tests/verify-cli-convention-no-silent-skip.sh",
        "Cargo.toml", "Cargo.lock", "src"
      ] & traceManifestInputs & completeTestSourceInputs,
      cacheable = false)

    # ---- CLI-verifier target-directory regression edge -----------------
    #
    # ``just test`` (through ``test-portable``) runs ``bash
    # tests/test_cli_verifier_honours_cargo_target_dir.sh`` right after
    # the CLI-convention script. It copies that script, unchanged, into
    # scratch checkouts of a stub crate (no ``target/`` by construction)
    # and requires it to follow ``CARGO_TARGET_DIR`` and
    # ``build.target-dir``, to ignore a stale ``target/debug`` binary,
    # and to fail when the crate does not build. It builds only the stub,
    # never the recorder, so it has no ``after``. Non-cacheable, like
    # the script it checks (matching ``just test``).
    let cliTargetDirVerify = shell(
      command = "bash tests/test_cli_verifier_honours_cargo_target_dir.sh",
      actionId = "codetracer-circom-recorder.verify-cli-target-dir",
      extraInputs = @[
        "tests/test_cli_verifier_honours_cargo_target_dir.sh",
        "tests/verify-cli-convention-no-silent-skip.sh"
      ],
      cacheable = false)

    # ---- Cargo.lock vs trace-format verification edge ------------------
    #
    # ``just test`` runs ``bash
    # tests/verify-cargo-lock-matches-trace-format.sh`` FIRST, before
    # ``cargo test --locked``, so that a stale lock is reported with this
    # diagnosis rather than only cargo's "needs to be updated but
    # --locked was passed". ``Cargo.toml`` reaches three
    # ``codetracer-trace-format`` crates by sibling path, and cargo
    # writes those crates' own dependency edges into ``Cargo.lock``, so
    # the lock is valid for exactly one trace-format tree. The script re-resolves a scratch copy of the lock with
    # ``cargo update --workspace --offline`` against a ``git archive``
    # of the trace-format revision ``repro.lock`` pins and against the
    # sibling checkout on disk, and requires both results to be
    # byte-identical to the committed lock (it never writes the
    # committed lock). Like the CLI-convention script it is not a cargo
    # target, so it is its own ``sh.shell`` execute edge. It needs no
    # built binary, so it has no ``after``. Non-cacheable: its verdict
    # depends on the sibling checkout and on the cargo registry index
    # cache, both outside this repo, so it is re-run every ``repro
    # test`` pass (matching ``just test``).
    let cargoLockVerify = shell(
      command = "bash tests/verify-cargo-lock-matches-trace-format.sh",
      actionId = "codetracer-circom-recorder.verify-cargo-lock",
      extraInputs = @[
        "tests/verify-cargo-lock-matches-trace-format.sh",
        "Cargo.toml", "Cargo.lock", "repro.lock"
      ],
      cacheable = false)

    for action in [recorderBuild, recorderReleaseBuild, testsBuild.action, testsRun.action, cliVerify]:
      appendRegisteredActionToolIdentityRefs(action.id,
        ["cargo", "rustc", "nim", "nimble", "git", "capnp", "zstd"])
      when defined(linux):
        appendRegisteredActionToolIdentityRefs(action.id, ["gcc", "pkg-config", "openssl"])
      elif defined(macosx):
        appendRegisteredActionToolIdentityRefs(action.id, ["clang", "pkg-config", "openssl"])
    appendRegisteredActionToolIdentityRefs(testsRun.action.id, ["circom", "node"])
    when not defined(windows):
      appendRegisteredActionToolIdentityRefs(testsRun.action.id, ["circom-bus"])
    appendRegisteredActionToolIdentityRefs(cliVerify.id, ["sh", "bash", "dirname", "grep"])
    # The target-dir regression test builds only a dependency-free stub
    # crate: ``cargo`` and ``rustc``, the C compiler as rustc's linker,
    # and its script's own tools.
    appendRegisteredActionToolIdentityRefs(cliTargetDirVerify.id,
      ["cargo", "rustc", "sh", "bash", "dirname", "grep", "mktemp", "mkdir",
        "cp", "chmod", "find", "rm"])
    when defined(linux):
      appendRegisteredActionToolIdentityRefs(cliTargetDirVerify.id, ["gcc"])
    elif defined(macosx):
      appendRegisteredActionToolIdentityRefs(cliTargetDirVerify.id, ["clang"])
    appendRegisteredActionToolIdentityRefs(cargoLockVerify.id,
      ["sh", "bash", "dirname", "grep", "git", "cargo", "tar", "mktemp",
        "mkdir", "cp", "ln", "basename", "rm", "cmp", "diff", "head", "cat"])
    discard collect("test",
      @[testsRun.action, cliVerify, cliTargetDirVerify, cargoLockVerify])
