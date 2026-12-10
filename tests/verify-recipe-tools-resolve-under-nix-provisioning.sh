#!/usr/bin/env bash
# Every tool repro.nim names in `uses:` resolves under nix-mode tool
# provisioning, not only under the recipe's default path mode.
#
# CI selects REPRO_TOOL_PROVISIONING=nix on NixOS runners, which cannot run the
# generic-Linux tool tarballs. In that mode repro realizes each `uses:` tool
# from the package definition that was in scope when the recipe compiled. A
# tool whose definition repro.nim does not import is refused before any test
# runs:
#
#   tool-resolution failed: package "tar" requested by uses "tar" does not
#   declare provisioning: ... carries no realization of any kind
#
# Path mode takes every tool from PATH and never reads the definition, so a
# path-mode `repro test` cannot catch the gap.
#
# Plans the `test` collection with `repro test --tool-provisioning=nix
# --dry-run`: every `uses:` tool is resolved and realized, and no action runs.
# The check passes only when that planning succeeds. It needs `repro`
# ($REPROBUILD_REPRO, else PATH) and Nix; without either it fails rather than
# skips.
#
#   bash tests/verify-recipe-tools-resolve-under-nix-provisioning.sh
set -euo pipefail
REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
fail() { echo "FAIL: $*" >&2; exit 1; }

repro="${REPROBUILD_REPRO:-$(command -v repro || true)}"
[ -n "$repro" ] || fail "repro is required (set REPROBUILD_REPRO or put repro on PATH)"
command -v nix >/dev/null || fail "nix is required: nix-mode tool provisioning realizes tools with it"

log="$(mktemp)"
trap 'rm -f "$log"' EXIT

status=0
( cd "$REPO" && "$repro" test --tool-provisioning=nix --dry-run ) >"$log" 2>&1 || status=$?

if grep -E 'does not declare provisioning|carries no realization of any kind' "$log" >&2; then
  fail "a tool named in repro.nim's uses: has no definition in scope under nix-mode provisioning; import the stdlib module that defines it (repro_dsl_stdlib/packages/<tool>)"
fi
if [ "$status" -ne 0 ]; then
  tail -n 40 "$log" >&2
  fail "planning the test collection under --tool-provisioning=nix failed (exit $status)"
fi
echo "OK: every uses: tool resolves under nix-mode tool provisioning"
