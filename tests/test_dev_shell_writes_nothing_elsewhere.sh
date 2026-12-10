#!/usr/bin/env bash
# Entering this repository's dev shell from ANOTHER git repository writes
# nothing into that repository.
#
# The dev shell's hook installs git hooks (hooks under `.git/hooks`,
# `core.hooksPath`). Its installer aims them at
# `git rev-parse --show-toplevel` of the CURRENT DIRECTORY, so without a guard
# `nix develop /path/to/this-repo` run from a sibling checkout plants this
# repository's hooks there: an untracked file that blocks that repository's
# pre-push gate, and foreign checks on its commits. flake.nix runs the hook only
# when the enclosing repository is this one.
#
# Asserted, from a scratch git repository and from a subdirectory of it: no
# file or directory appears, no hook is
# installed and `core.hooksPath` is untouched. As the positive control, entered
# from inside this repository the shell leaves the committed, tracked
# `.pre-commit-config.yaml` byte-identical, and every Reprobuild hook
# dispatcher that held a slot before entry still holds it afterwards, with its
# `.repro-managed` body beside it. The shell installs the hooks through prek,
# with the installer `just install-hooks` runs, which needs a Repro engine
# (REPROBUILD_REPRO, else `repro` on PATH). With one, pre-commit and pre-push
# must each be the dispatcher, chaining prek's own hook as
# `<hook>.repro-local`. Without one the shell must leave every hook as it was
# and say why.
#
#   bash tests/test_dev_shell_writes_nothing_elsewhere.sh
set -euo pipefail
REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SCRATCH="$(mktemp -d)"
ENTRY_LOG="$(mktemp)"
trap 'rm -rf "$SCRATCH" "$ENTRY_LOG"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }

git -C "$SCRATCH" init -q
git -C "$SCRATCH" -c user.name=t -c user.email=t@t commit -q --allow-empty -m init
mkdir -p "$SCRATCH/sub"
hooks_before="$(ls "$SCRATCH/.git/hooks")"

for dir in "$SCRATCH" "$SCRATCH/sub"; do
  ( cd "$dir" && nix develop "$REPO" --no-write-lock-file -c true ) >/dev/null 2>&1 \
    || fail "the dev shell did not start from $dir"
  [ -z "$(git -C "$SCRATCH" status --porcelain --ignored)" ] \
    || fail "entered from $dir: files were written into the other repository: $(git -C "$SCRATCH" status --porcelain --ignored | tr '\n' ' ')"
  # git status does not list empty directories.
  extra="$(cd "$SCRATCH" && find . -mindepth 1 -path ./.git -prune -o ! -path ./sub -print)"
  [ -z "$extra" ] || fail "entered from $dir: entries were created in the other repository: $(echo $extra)"
  [ "$(ls "$SCRATCH/.git/hooks")" = "$hooks_before" ] \
    || fail "entered from $dir: git hooks were installed into the other repository"
  [ -z "$(git -C "$SCRATCH" config --local --get core.hooksPath || true)" ] \
    || fail "entered from $dir: the other repository's core.hooksPath was changed"
done

# Positive control: the guard must not stop the hook in this repository.
[ -f "$REPO/.pre-commit-config.yaml" ] && [ ! -L "$REPO/.pre-commit-config.yaml" ] \
  || fail "control: the committed .pre-commit-config.yaml is not a regular file"
git -C "$REPO" ls-files --error-unmatch .pre-commit-config.yaml >/dev/null \
  || fail "control: .pre-commit-config.yaml is not tracked"
config_before="$(git -C "$REPO" hash-object .pre-commit-config.yaml)"
hooks_dir="$(git -C "$REPO" rev-parse --path-format=absolute --git-path hooks)"
# Every pre-commit* and pre-push* entry, with the digest of its content.
hook_entries() {
  (
    cd "$hooks_dir" 2>/dev/null || exit 0
    for entry in pre-commit* pre-push*; do
      [ -e "$entry" ] || [ -L "$entry" ] || continue
      printf '%s %s\n' "$entry" "$(sha256sum <"$entry" 2>/dev/null || true)"
    done
  )
}
own_hooks_before="$(hook_entries)"
repro="${REPROBUILD_REPRO:-$(command -v repro || true)}"
dispatched=()
for hook in pre-commit pre-push; do
  if [ -f "$hooks_dir/$hook" ] && grep -q 'reprobuild hook dispatcher protocol=2' "$hooks_dir/$hook"; then
    dispatched+=("$hook")
  fi
done
( cd "$REPO" && nix develop "$REPO" --no-write-lock-file -c true ) >"$ENTRY_LOG" 2>&1 \
  || fail "the dev shell did not start from this repository: $(tail -n 5 "$ENTRY_LOG")"
[ -f "$REPO/.pre-commit-config.yaml" ] && [ ! -L "$REPO/.pre-commit-config.yaml" ] \
  && [ "$(git -C "$REPO" hash-object .pre-commit-config.yaml)" = "$config_before" ] \
  || fail "control: the committed .pre-commit-config.yaml was replaced or changed"
if [ -n "$repro" ]; then
  for hook in pre-commit pre-push; do
    [ -f "$hooks_dir/$hook" ] && [ ! -L "$hooks_dir/$hook" ] && [ -x "$hooks_dir/$hook" ] \
      && grep -q 'reprobuild hook dispatcher protocol=2' "$hooks_dir/$hook" \
      || fail "control: $hook is not the Reprobuild dispatcher: $(tail -n 5 "$ENTRY_LOG")"
    [ -f "$hooks_dir/$hook.repro-managed" ] && [ ! -L "$hooks_dir/$hook.repro-managed" ] \
      && [ -x "$hooks_dir/$hook.repro-managed" ] \
      || fail "control: missing regular executable managed $hook.repro-managed"
    local_hook="$hooks_dir/$hook.repro-local"
    [ -f "$local_hook" ] && [ ! -L "$local_hook" ] && [ -x "$local_hook" ] \
      && grep -qx '# File generated by prek: https://github.com/j178/prek' "$local_hook" \
      && grep -q -- "--hook-type=$hook " "$local_hook" \
      && grep -qx 'export PREK_NO_FAST_PATH=1' "$local_hook" \
      || fail "control: $hook.repro-local is not prek's own $hook hook: $(tail -n 5 "$ENTRY_LOG")"
  done
else
  grep -q 'no Repro engine' "$ENTRY_LOG" \
    || fail "control: without a Repro engine the shell did not say why it installed no hooks"
  [ "$(hook_entries)" = "$own_hooks_before" ] \
    || fail "control: without a Repro engine the shell changed the git hooks"
fi
# Entering the shell must leave Reprobuild's dispatchers in their slots: the
# pre-push one is the publication gate.
for hook in "${dispatched[@]}"; do
  [ -f "$hooks_dir/$hook" ] && [ ! -L "$hooks_dir/$hook" ] && [ -x "$hooks_dir/$hook" ] \
    && grep -q 'reprobuild hook dispatcher protocol=2' "$hooks_dir/$hook" \
    || fail "control: the Reprobuild dispatcher in $hook was displaced"
  [ -f "$hooks_dir/$hook.repro-managed" ] && [ ! -L "$hooks_dir/$hook.repro-managed" ] \
    && [ -x "$hooks_dir/$hook.repro-managed" ] \
    || fail "control: missing regular executable managed $hook.repro-managed"
  [ ! -e "$hooks_dir/$hook.legacy" ] \
    || fail "control: a displaced $hook.legacy was left behind"
done

if [ -n "$repro" ]; then
  echo "PASS: entered from another repository the dev shell writes nothing there; from this one it installs prek's hooks under the Reprobuild dispatchers"
else
  echo "PASS: entered from another repository the dev shell writes nothing there; from this one, with no Repro engine, it leaves the hooks as they were and says so"
fi
