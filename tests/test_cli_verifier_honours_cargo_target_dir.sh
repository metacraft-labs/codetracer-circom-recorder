#!/usr/bin/env bash
# `tests/verify-cli-convention-no-silent-skip.sh` must check the recorder that
# Cargo just built, wherever Cargo's configuration puts it, and must never
# consult a hard-coded `<checkout>/target/debug/` path.
#
# `CARGO_TARGET_DIR` (or `build.target-dir` in a Cargo config) moves the build
# output out of the checkout, as it does on some CI runners. A verifier that
# assumes `target/debug/` then either reports the binary missing (nothing is
# there) or, worse, checks a stale binary left there by an earlier local
# build instead of the one just compiled.
#
# The verifier is run from a shadow of this checkout: a scratch directory with
# a symlink per top-level entry of the checkout except `target`, beside a
# symlink to the sibling `codetracer-trace-format` tree (`Cargo.toml` reaches
# it by the relative path `../codetracer-trace-format`). The shadow's
# `tests/` resolves the verifier's REPO_ROOT to the shadow, so its
# `<checkout>/target` is the shadow's, which this script controls. Cargo
# writes to an absolute `CARGO_TARGET_DIR` outside the shadow: the caller's
# when it exports one (the runners where the defect shows), else a fresh
# empty scratch directory.
#
# Asserted:
#   1. with no `target/` in the checkout, the verifier exits 0 and leaves no
#      `target/` behind;
#   2. with a decoy executable at `<checkout>/target/debug/<recorder>` that
#      fails every assertion and records being run, the verifier still exits
#      0 and the decoy never runs.
#
#   bash tests/test_cli_verifier_honours_cargo_target_dir.sh
set -euo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
RECORDER="codetracer-circom-recorder"
fail() { echo "FAIL: $*" >&2; exit 1; }

SIBLING="${REPO}/../codetracer-trace-format"
[ -d "${SIBLING}" ] \
  || fail "the sibling codetracer-trace-format checkout is missing at ${SIBLING}"
SIBLING="$(cd "${SIBLING}" && pwd)"

SCRATCH="$(mktemp -d)"
trap 'rm -rf "${SCRATCH}"' EXIT

SHADOW="${SCRATCH}/${RECORDER}"
mkdir "${SHADOW}"
ln -s "${SIBLING}" "${SCRATCH}/codetracer-trace-format"
# build.rs of the Nim trace writer looks for the Nim sources beside the
# trace-format tree unless CODETRACER_TRACE_FORMAT_NIM_DIR says otherwise.
if [ -z "${CODETRACER_TRACE_FORMAT_NIM_DIR:-}" ] \
    && [ -d "${REPO}/../codetracer-trace-format-nim" ]; then
  ln -s "$(cd "${REPO}/../codetracer-trace-format-nim" && pwd)" \
    "${SCRATCH}/codetracer-trace-format-nim"
fi
shopt -s dotglob nullglob
for entry in "${REPO}"/*; do
  name="$(basename "${entry}")"
  case "${name}" in
    target | .git) continue ;;
  esac
  ln -s "${entry}" "${SHADOW}/${name}"
done
shopt -u dotglob nullglob

if [ -n "${CARGO_TARGET_DIR:-}" ]; then
  # A relative CARGO_TARGET_DIR is relative to the working directory.
  mkdir -p "${CARGO_TARGET_DIR}"
  TARGET_DIR="$(cd "${CARGO_TARGET_DIR}" && pwd)"
else
  TARGET_DIR="${SCRATCH}/cargo-target"
  mkdir "${TARGET_DIR}"
fi
case "${TARGET_DIR}/" in
  "${SHADOW}/"*) fail "CARGO_TARGET_DIR ${TARGET_DIR} lies inside the shadow checkout" ;;
esac
export CARGO_TARGET_DIR="${TARGET_DIR}"

run_verifier() {
  local log="$1"
  local status=0
  bash "${SHADOW}/tests/verify-cli-convention-no-silent-skip.sh" >"${log}" 2>&1 \
    || status=$?
  if [ "${status}" -ne 0 ]; then
    cat "${log}" >&2
    return "${status}"
  fi
}

# 1. Nothing in <checkout>/target: the verifier must pass and create nothing there.
run_verifier "${SCRATCH}/run1.log" \
  || fail "with CARGO_TARGET_DIR=${TARGET_DIR} the verifier exited non-zero (output above)"
[ ! -e "${SHADOW}/target" ] \
  || fail "the verifier created ${SHADOW}/target although CARGO_TARGET_DIR points elsewhere"
echo "ok: the verifier passes with CARGO_TARGET_DIR outside the checkout and writes no target/"

# 2. A stale binary in <checkout>/target/debug must not be what gets verified.
mkdir -p "${SHADOW}/target/debug"
MARKER="${SCRATCH}/decoy-ran"
cat >"${SHADOW}/target/debug/${RECORDER}" <<EOF
#!/usr/bin/env bash
touch '${MARKER}'
echo "stale decoy: --format CODETRACER_FORMAT"
EOF
chmod +x "${SHADOW}/target/debug/${RECORDER}"
run_verifier "${SCRATCH}/run2.log" \
  || fail "with a stale binary in target/debug the verifier exited non-zero (output above)"
[ ! -e "${MARKER}" ] \
  || fail "the verifier ran the stale binary in target/debug instead of Cargo's build"
echo "ok: the verifier ignores a stale binary in the checkout's target/debug"

echo "test_cli_verifier_honours_cargo_target_dir: all checks passed"
