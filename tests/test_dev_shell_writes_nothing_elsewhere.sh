#!/usr/bin/env bash
# What entering this repository's dev shell (`nix develop`) does to git hooks.
#
# Entered from ANOTHER git repository, it writes nothing there. The shell
# installs git hooks into `git rev-parse --show-toplevel` of the CURRENT
# DIRECTORY, so without a guard `nix develop /path/to/this-repo` run from a
# sibling checkout would plant this repository's hooks there: an untracked
# file that blocks that repository's pre-push gate, and foreign checks on its
# commits. flake.nix runs the hook only when the enclosing repository is this
# one. Asserted from a scratch git repository and from a subdirectory of it:
# no file or directory appears, no hook is installed and `core.hooksPath` is
# untouched.
#
# Entered from a copy of THIS repository, it runs
# `tools/install-canonical-hooks.py --dev-shell`. A copy holds this checkout's
# tracked files as they are on disk, committed with the dev shell's Git: its
# flake.nix makes it this repository, and its hook samples are that Git's.
# Two arms, each explicit:
#
# - Without an engine (`repro` taken off PATH, REPROBUILD_REPRO unset): the
#   pre-commit shim earlier dev shells installed, here under a Reprobuild
#   dispatcher, is moved to a backup with its bytes and mode; the dispatcher
#   `prek install` moved to `pre-push.legacy` is put back in its slot,
#   chaining the hook prek wrote; nothing else changes, and the shell says it
#   installed no hooks. Entered again, it writes nothing, and a look-alike of
#   the shim stays byte- and mode-identical.
# - With an engine (REPROBUILD_REPRO, else `repro` on PATH), which the test
#   requires: it fails without one unless DEV_SHELL_TEST_ALLOW_NO_ENGINE=1 is
#   set, which CI never sets. From a fresh copy (entered from a subdirectory,
#   with a relative REPROBUILD_REPRO), from one with the old shim in the
#   pre-commit slot, and from an installed one whose `pre-commit.repro-local`
#   is the old shim, the shell installs prek's hooks under the engine's
#   dispatchers, says so and never says it failed. Entered again, it writes
#   nothing. Two entries at once install once on a fresh copy, write nothing
#   on an installed one, and leave the dispatchers in both slots and no
#   `.legacy` file. Last, from a copy inside a Reprobuild workspace (a
#   directory holding `.repro/workspace-state.toml`) whose hooks the engine
#   has written, naming a directory of that workspace, the shell installs;
#   entered again, nothing in the workspace changes.
#
# Each of those entries, and each Git or prek command run on a copy, runs
# with CI, GIT_DIR, GIT_WORK_TREE, GIT_COMMON_DIR, GIT_CONFIG and every
# GIT_CONFIG_* variable unset, for that command only: with any of them
# inherited the shell leaves the hooks alone by design, and CI's Nix setup
# exports GIT_CONFIG_COUNT/KEY_n/VALUE_n. REPRO_WORKSPACE_CONFIG, which would
# name a workspace for every copy, is unset too.
#
# Last, entered from this checkout itself, with the environment the test was
# given, the shell leaves the committed `.pre-commit-config.yaml`
# byte-identical and every Reprobuild dispatcher in its slot.
#
#   bash tests/test_dev_shell_writes_nothing_elsewhere.sh
set -euo pipefail
REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SCRATCH="$(mktemp -d)"
trap 'rm -rf "$SCRATCH"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }
# fail with the end of the entry log $2.
fail_log() {
  { echo "FAIL: $1"; tail -n 20 "$2" | sed 's/^/  | /'; } >&2
  exit 1
}

# The installer's line when both installation passes ran.
INSTALLED_LINE='Canonical pinned commit and push hooks installed with preserved managed dispatchers'
NO_ENGINE='no Repro engine (REPROBUILD_REPRO, or repro on PATH), so no git hooks were installed'

engine="${REPROBUILD_REPRO:-}"
[ -n "$engine" ] || engine="$(type -P repro || true)"
case "$engine" in
  "" | /*) ;;
  *) engine="$PWD/$engine" ;;
esac
if [ -n "$engine" ]; then
  [ -f "$engine" ] && [ -x "$engine" ] || fail "the Repro engine $engine is not an executable file"
elif [ "${DEV_SHELL_TEST_ALLOW_NO_ENGINE:-}" != 1 ]; then
  fail "no Repro engine: set REPROBUILD_REPRO or put repro on PATH. The engine arm needs one; DEV_SHELL_TEST_ALLOW_NO_ENGINE=1 runs the rest without it."
fi

DROP=(-u CI -u REPROBUILD_REPRO -u REPRO_WORKSPACE_CONFIG)
for name in $(compgen -e); do
  case "$name" in
    GIT_DIR | GIT_WORK_TREE | GIT_COMMON_DIR | GIT_CONFIG | GIT_CONFIG_COUNT | GIT_CONFIG_PARAMETERS | GIT_CONFIG_KEY_* | GIT_CONFIG_VALUE_*)
      DROP+=(-u "$name")
      ;;
  esac
done
# Git on a copy or scratch repository, with DROP's variables unset.
git_clean() { env "${DROP[@]}" git "$@"; }
# Enter the dev shell from directory $1, logging to $2, with DROP's variables
# unset; NAME=value assignments for this entry may follow.
enter() {
  local dir="$1" log="$2"
  shift 2
  (cd "$dir" && exec env "${DROP[@]}" "$@" nix develop "$REPO" --no-write-lock-file -c true) >"$log" 2>&1
}

# File state, from Python for portability. `state entry PATH` prints kind,
# SHA-256 (or link target), mode and inode, or `absent`. `state tree DIR`
# prints that and the modification time for every entry under DIR. `state
# installed HOOKS ENGINE INSTALLER` prints every way HOOKS differs from what
# both installation passes produce, from the bodies the engine and prek
# generate, and fails if there is any; it compares the engine's bodies as the
# installer does (managed_body_matches), since those the engine writes into a
# workspace name a directory of it. `state names-workspace HOOKS INSTALLER
# WORKSPACE` prints the directory each managed body in HOOKS names for its
# refusal records, and fails unless each is one of WORKSPACE's.
cat >"$SCRATCH/state.py" <<'EOF'
import hashlib
import importlib.util
import os
import stat
import sys
from pathlib import Path


def describe(path, mtime=False):
    try:
        metadata = os.lstat(path)
    except FileNotFoundError:
        return "absent"
    if stat.S_ISLNK(metadata.st_mode):
        kind, content = "link", os.readlink(path)
    elif stat.S_ISREG(metadata.st_mode):
        kind, content = "file", hashlib.sha256(Path(path).read_bytes()).hexdigest()
    else:
        kind, content = ("directory" if stat.S_ISDIR(metadata.st_mode) else "other"), "-"
    fields = [kind, content, "%04o" % stat.S_IMODE(metadata.st_mode), str(metadata.st_ino)]
    if mtime:
        fields.append(str(metadata.st_mtime_ns))
    return " ".join(fields)


def load_installer(path):
    spec = importlib.util.spec_from_file_location("installer", path)
    installer = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(installer)
    return installer


command, *arguments = sys.argv[1:]
if command == "entry":
    print(describe(arguments[0]))
elif command == "tree":
    top = Path(arguments[0])
    for path in sorted(top.rglob("*")):
        print(path.relative_to(top), describe(path, mtime=True))
elif command == "installed":
    hooks, engine = Path(arguments[0]), Path(arguments[1])
    installer = load_installer(arguments[2])
    git, prek = installer.selected_tool("git"), installer.selected_tool("prek")
    expected = installer.selected_managed_bodies(engine, git)
    managed = set(expected)
    for kind in ("pre-commit", "pre-push"):
        expected[kind + ".repro-local"] = installer.canonical_body(prek, kind)
    wrong = []
    for name, body in sorted(expected.items()):
        found = describe(hooks / name).split()[:3]
        if name in managed:
            right = found[0::2] == ["file", "0755"] and installer.managed_body_matches((hooks / name).read_bytes(), body)
        else:
            right = found == ["file", hashlib.sha256(body).hexdigest(), "0755"]
        if not right:
            wrong.append(f"{name}: {' '.join(found)}")
    for path in sorted(hooks.iterdir()):
        if (path.name.startswith(("pre-commit", "pre-push")) and path.name not in expected
                and not path.name.endswith(".sample")):
            wrong.append(f"{path.name}: no hook the installation writes")
    print("\n".join(wrong))
    sys.exit(1 if wrong else 0)
elif command == "names-workspace":
    hooks, installer = Path(arguments[0]), load_installer(arguments[1])
    refusals = os.path.realpath(os.path.join(arguments[2], ".repro/build/reports/managed-hook-refusals"))
    wrong = False
    for kind in ("pre-commit", "pre-push"):
        body = (hooks / (kind + ".repro-managed")).read_bytes()
        lines = [line for line in body.split(b"\n") if line.startswith(installer.REFUSAL_RECORD_DIR_ASSIGNMENT)]
        value = installer.refusal_record_dir_value(lines[0]) if len(lines) == 1 else None
        print(f"{kind}.repro-managed: {lines}")
        wrong = wrong or not value or os.path.dirname(os.path.realpath(os.fsdecode(value))) != refusals
    sys.exit(1 if wrong else 0)
else:
    sys.exit(f"state.py: unknown command {command}")
EOF
state() { python3 -B "$SCRATCH/state.py" "$@"; }

# A copy of this repository at directory $1.
own_copy() {
  local copy="$1" path
  git_clean init -q "$copy"
  while IFS= read -r -d '' path; do
    if [ -e "$REPO/$path" ] || [ -L "$REPO/$path" ]; then
      mkdir -p "$copy/$(dirname "$path")"
      cp -P -p "$REPO/$path" "$copy/$path"
    fi
  done < <(git -C "$REPO" ls-files -z)
  mkdir -p "$SCRATCH/no-hooks"
  git_clean -C "$copy" add -A
  git_clean -C "$copy" -c user.name=t -c user.email=t@t -c commit.gpgsign=false \
    -c core.hooksPath="$SCRATCH/no-hooks" commit -q -m copy
  cmp -s "$REPO/flake.nix" "$copy/flake.nix" || fail "control: the copy's flake.nix differs from this checkout's"
}
hooks_of() { git_clean -C "$1" rev-parse --path-format=absolute --git-path hooks; }

# The shim earlier dev shells installed, as scripts/install-git-hooks.sh wrote
# it at 80b8376: bash's `printf %q` quoting of the pre-commit executable ($1)
# and the hooks directory ($2).
old_shim() {
  printf '%s\n' '#!/usr/bin/env bash' '# git-hooks: generated by scripts/install-git-hooks.sh'
  printf 'exec %q hook-impl --config %q --hook-type %q --hook-dir %q -- "$@"\n' \
    "$1" .pre-commit-config.yaml pre-commit "$2"
}
SHIM_EXECUTABLE=/nix/store/0123456789abcdfghijklmnpqrsvwxyz-pre-commit-4.3.0/bin/pre-commit
# Write stdin to hook file $1 with mode $2.
write_hook() { cat >"$1" && chmod "$2" "$1"; }
# The old shim at hook file $1, in state $2 before the entry, was moved to the
# backup that state names: the very file, same bytes, mode and inode. (An
# installation then writes prek's hook in its place.)
assert_retired() {
  local kind sha mode inode
  read -r kind sha mode inode <<<"$2"
  [ "$kind" = file ] || fail "control: $1 was no file before entry: $2"
  [ "$(state entry "$1")" != "$2" ] || fail "the old shim $1 was left in place"
  [ "$(state entry "$(dirname "$1")/retired-dev-shell-pre-commit-shim-$mode-$sha")" = "$2" ] \
    || fail "the old shim $1 is not kept as retired-dev-shell-pre-commit-shim-$mode-$sha with its bytes and mode"
}
# The entry logged in $2 installed the hooks of the copy $1 exactly, said so
# once and said nothing failed.
assert_installed() {
  local wrong
  [ "$(grep -cxF "$INSTALLED_LINE" "$2" || true)" = 1 ] || fail_log "$1: no installation reported" "$2"
  ! grep -qF -e 'installing the git hooks failed' -e 'left the git hooks as they were' -e Traceback "$2" \
    || fail_log "$1: installing reported a failure" "$2"
  wrong="$(state installed "$(hooks_of "$1")" "$engine" "$1/tools/install-canonical-hooks.py")" \
    || fail "$1: the hooks are not exactly what installing writes: $wrong"
}
# Entries at once: enter from $1 with logs $2 and $3; the rest as for enter.
enter_twice_at_once() {
  local dir="$1" first_log="$2" second_log="$3" first second
  shift 3
  enter "$dir" "$first_log" "$@" &
  first=$!
  enter "$dir" "$second_log" "$@" &
  second=$!
  wait "$first" || fail_log "the dev shell did not start from $dir" "$first_log"
  wait "$second" || fail_log "the dev shell did not start from $dir" "$second_log"
}

# --- From another repository ------------------------------------------------
FOREIGN="$SCRATCH/foreign"
git_clean init -q "$FOREIGN"
git_clean -C "$FOREIGN" -c user.name=t -c user.email=t@t -c commit.gpgsign=false commit -q --allow-empty -m init
mkdir -p "$FOREIGN/sub"
hooks_before="$(ls "$FOREIGN/.git/hooks")"
for dir in "$FOREIGN" "$FOREIGN/sub"; do
  # With the engine, if there is one: only the guard keeps the hooks out.
  enter "$dir" "$SCRATCH/foreign.log" ${engine:+"REPROBUILD_REPRO=$engine"} \
    || fail_log "the dev shell did not start from $dir" "$SCRATCH/foreign.log"
  [ -z "$(git_clean -C "$FOREIGN" status --porcelain --ignored)" ] \
    || fail "entered from $dir: files were written into the other repository: $(git_clean -C "$FOREIGN" status --porcelain --ignored | tr '\n' ' ')"
  # git status does not list empty directories.
  extra="$(cd "$FOREIGN" && find . -mindepth 1 -path ./.git -prune -o ! -path ./sub -print)"
  [ -z "$extra" ] || fail "entered from $dir: entries were created in the other repository: $(echo $extra)"
  [ "$(ls "$FOREIGN/.git/hooks")" = "$hooks_before" ] \
    || fail "entered from $dir: git hooks were installed into the other repository"
  [ -z "$(git_clean -C "$FOREIGN" config --local --get core.hooksPath || true)" ] \
    || fail "entered from $dir: the other repository's core.hooksPath was changed"
done

# --- A copy of this repository, without an engine ---------------------------
# PATH with no `repro` on it: each directory holding one is replaced by a
# scratch directory linking everything else in it.
no_engine_path=""
rest="$PATH:"
links=0
while [ -n "$rest" ]; do
  dir="${rest%%:*}"
  rest="${rest#*:}"
  if [ -n "$dir" ] && { [ -e "$dir/repro" ] || [ -L "$dir/repro" ]; }; then
    links=$((links + 1))
    mkdir "$SCRATCH/path-$links"
    for entry in "$dir"/* "$dir"/.[!.]*; do
      if { [ -e "$entry" ] || [ -L "$entry" ]; } && [ "${entry##*/}" != repro ]; then
        ln -s "$entry" "$SCRATCH/path-$links/"
      fi
    done
    dir="$SCRATCH/path-$links"
  fi
  no_engine_path="${no_engine_path:+$no_engine_path:}$dir"
done
[ -z "$(PATH="$no_engine_path" type -P repro || true)" ] || fail "control: repro is still on the no-engine PATH"

copy="$SCRATCH/no-engine"
own_copy "$copy"
hooks="$(hooks_of "$copy")"
for kind in pre-commit pre-push; do
  printf '#!/usr/bin/env sh\n# reprobuild hook dispatcher protocol=2\n# stand-in dispatcher, never run\nexit 0\n' \
    | write_hook "$hooks/$kind" 0755
  printf '#!/usr/bin/env sh\n# stand-in managed hook, never run\nexit 0\n' | write_hook "$hooks/$kind.repro-managed" 0755
done
old_shim "$SHIM_EXECUTABLE" "$hooks" | write_hook "$hooks/pre-commit.repro-local" 0755
# `prek install` moves the pre-push dispatcher to pre-push.legacy and takes
# its slot, as it would in a developer's checkout.
dispatcher="$(state entry "$hooks/pre-push")"
(cd "$copy" && env "${DROP[@]}" PREK_HOME="$SCRATCH/prek-home" prek install -t pre-push) >"$SCRATCH/prek.log" 2>&1 \
  || fail_log "control: prek install failed" "$SCRATCH/prek.log"
[ "$(state entry "$hooks/pre-push.legacy")" = "$dispatcher" ] && grep -q prek "$hooks/pre-push" \
  || fail "control: prek install did not move the pre-push dispatcher to pre-push.legacy"
before_hooks="$(cd "$hooks" && for name in pre-commit pre-commit.repro-managed pre-commit.repro-local \
  pre-push pre-push.repro-managed pre-push.legacy; do printf '%s ' "$name"; state entry "$name"; done)"
prek_hook="$(state entry "$hooks/pre-push")"
shim="$(state entry "$hooks/pre-commit.repro-local")"
log="$SCRATCH/no-engine.log"
enter "$copy" "$log" PATH="$no_engine_path" || fail_log "the dev shell did not start without an engine" "$log"
! grep -qF -e Traceback -e 'installing the git hooks failed' -e 'left the git hooks as they were' "$log" \
  || fail_log "without an engine: the entry reported a failure" "$log"
grep -qF "git-hooks: $NO_ENGINE" "$log" || fail_log "without an engine: the shell did not say why it installed no hooks" "$log"
assert_retired "$hooks/pre-commit.repro-local" "$shim"
grep -qF "git-hooks: moved $hooks/pre-commit.repro-local, the pre-commit shim earlier dev shells installed" "$log" \
  || fail_log "without an engine: the shell did not report moving the old shim" "$log"
[ "$(state entry "$hooks/pre-push")" = "$dispatcher" ] \
  && [ "$(state entry "$hooks/pre-push.repro-local")" = "$prek_hook" ] \
  && [ "$(state entry "$hooks/pre-push.legacy")" = absent ] \
  || fail "without an engine: the pre-push dispatcher was not put back, chaining prek's hook"
grep -qF "git-hooks: put the Reprobuild dispatcher $hooks/pre-push.legacy back in $hooks/pre-push, chaining $hooks/pre-push.repro-local." "$log" \
  || fail_log "without an engine: the shell did not report putting the dispatcher back" "$log"
for name in pre-commit pre-commit.repro-managed pre-push.repro-managed; do
  [ "$name $(state entry "$hooks/$name")" = "$(grep "^$name " <<<"$before_hooks")" ] \
    || fail "without an engine: $name changed"
done
read -r _ sha mode _ <<<"$shim"
[ "$(cd "$hooks" && LC_ALL=C ls -d pre-commit* pre-push* retired-* | grep -v '\.sample$' | tr '\n' ' ')" \
  = "pre-commit pre-commit.repro-managed pre-push pre-push.repro-local pre-push.repro-managed retired-dev-shell-pre-commit-shim-$mode-$sha " ] \
  || fail "without an engine: unexpected hooks: $(ls "$hooks" | tr '\n' ' ')"
# Entered again, with a look-alike of the shim in its place: nothing changes.
{ old_shim "$SHIM_EXECUTABLE" "$hooks"; echo 'exit 0'; } | write_hook "$hooks/pre-commit.repro-local" 0755
before="$(state tree "$copy")"
enter "$copy" "$log" PATH="$no_engine_path" || fail_log "the dev shell did not start without an engine" "$log"
[ "$(state tree "$copy")" = "$before" ] || fail_log "without an engine: entering again changed the copy" "$log"
[ "$(grep -c '^git-hooks: ' "$log" || true)" = 1 ] && grep -qF "git-hooks: $NO_ENGINE" "$log" \
  || fail_log "without an engine: entering again reported more than the missing engine" "$log"

# --- Copies of this repository, with an engine ------------------------------
if [ -n "$engine" ]; then
  # A fresh copy, entered from a subdirectory with a relative engine path.
  copy="$SCRATCH/engine-fresh"
  own_copy "$copy"
  hooks="$(hooks_of "$copy")"
  # Relative to the physical directory, which is where the kernel resolves `..`.
  relative="$(python3 -c 'import os, sys; print(os.path.relpath(sys.argv[1], os.path.realpath(sys.argv[2])))' \
    "$engine" "$copy/tests")"
  log="$SCRATCH/engine-fresh.log"
  enter "$copy/tests" "$log" "REPROBUILD_REPRO=$relative" || fail_log "the dev shell did not start from $copy/tests" "$log"
  assert_installed "$copy" "$log"
  # Entered again, and twice at once: nothing changes.
  before="$(state tree "$copy")"
  enter "$copy" "$log" "REPROBUILD_REPRO=$engine" || fail_log "the dev shell did not start from $copy" "$log"
  [ "$(state tree "$copy")" = "$before" ] || fail_log "$copy: entering again changed the copy" "$log"
  ! grep -q '^git-hooks: ' "$log" || fail_log "$copy: entering again reported on the hooks" "$log"
  enter_twice_at_once "$copy" "$log" "$SCRATCH/engine-fresh-2.log" "REPROBUILD_REPRO=$engine"
  [ "$(state tree "$copy")" = "$before" ] || fail "$copy: two entries at once changed the installed hooks"
  # The old shim under the engine's dispatcher, as pre-commit.repro-local.
  old_shim "$SHIM_EXECUTABLE" "$hooks" | write_hook "$hooks/pre-commit.repro-local" 0775
  shim="$(state entry "$hooks/pre-commit.repro-local")"
  enter "$copy" "$log" "REPROBUILD_REPRO=$engine" || fail_log "the dev shell did not start from $copy" "$log"
  assert_retired "$hooks/pre-commit.repro-local" "$shim"
  assert_installed "$copy" "$log"

  # The old shim in the pre-commit slot of a fresh copy.
  copy="$SCRATCH/engine-shim"
  own_copy "$copy"
  hooks="$(hooks_of "$copy")"
  old_shim "$SHIM_EXECUTABLE" "$hooks" | write_hook "$hooks/pre-commit" 0755
  shim="$(state entry "$hooks/pre-commit")"
  log="$SCRATCH/engine-shim.log"
  enter "$copy" "$log" "REPROBUILD_REPRO=$engine" || fail_log "the dev shell did not start from $copy" "$log"
  assert_retired "$hooks/pre-commit" "$shim"
  assert_installed "$copy" "$log"

  # A fresh copy entered twice at once: one entry installs.
  copy="$SCRATCH/engine-at-once"
  own_copy "$copy"
  log="$SCRATCH/engine-at-once.log"
  enter_twice_at_once "$copy" "$log" "$SCRATCH/engine-at-once-2.log" "REPROBUILD_REPRO=$engine"
  cat "$SCRATCH/engine-at-once-2.log" >>"$log"
  assert_installed "$copy" "$log"

  # A copy inside a Reprobuild workspace, whose hooks the engine has written.
  # The engine bakes a directory of the workspace into each managed body it
  # writes there, so those bodies differ from the ones the installer generates
  # outside it, and the installer used to refuse them and every entry
  # ("unknown or modified managed hook template").
  workspace="$SCRATCH/workspace"
  mkdir -p "$workspace/.repro"
  printf '# a scratch Reprobuild workspace\n' >"$workspace/.repro/workspace-state.toml"
  copy="$workspace/circom-recorder"
  own_copy "$copy"
  hooks="$(hooks_of "$copy")"
  log="$SCRATCH/engine-workspace.log"
  (cd "$copy" && env "${DROP[@]}" "$engine" hooks ensure --vcs .) >"$log" 2>&1 \
    || fail_log "control: the engine did not write the hooks of $copy" "$log"
  named="$(state names-workspace "$hooks" "$copy/tools/install-canonical-hooks.py" "$workspace")" \
    || fail "control: the engine's managed hooks in $copy name no directory of the workspace $workspace, so this arm does not test the hooks a workspace gets: $named"
  enter "$copy" "$log" "REPROBUILD_REPRO=$engine" || fail_log "the dev shell did not start from $copy" "$log"
  assert_installed "$copy" "$log"
  state names-workspace "$hooks" "$copy/tools/install-canonical-hooks.py" "$workspace" >/dev/null \
    || fail "$copy: the installed managed hooks name no directory of the workspace $workspace"
  # Entered again: nothing in the workspace changes.
  before="$(state tree "$workspace")"
  enter "$copy" "$log" "REPROBUILD_REPRO=$engine" || fail_log "the dev shell did not start from $copy" "$log"
  [ "$(state tree "$workspace")" = "$before" ] || fail_log "$copy: entering again changed the workspace" "$log"
  ! grep -q '^git-hooks: ' "$log" || fail_log "$copy: entering again reported on the hooks" "$log"
fi

# --- This checkout ----------------------------------------------------------
[ -f "$REPO/.pre-commit-config.yaml" ] && [ ! -L "$REPO/.pre-commit-config.yaml" ] \
  || fail "control: the committed .pre-commit-config.yaml is not a regular file"
git -C "$REPO" ls-files --error-unmatch .pre-commit-config.yaml >/dev/null \
  || fail "control: .pre-commit-config.yaml is not tracked"
config_before="$(git -C "$REPO" hash-object .pre-commit-config.yaml)"
hooks="$(git -C "$REPO" rev-parse --path-format=absolute --git-path hooks)"
dispatched=()
for hook in pre-commit pre-push; do
  if [ -f "$hooks/$hook" ] && grep -q 'reprobuild hook dispatcher protocol=2' "$hooks/$hook"; then
    dispatched+=("$hook")
  fi
done
log="$SCRATCH/checkout.log"
(cd "$REPO" && nix develop "$REPO" --no-write-lock-file -c true) >"$log" 2>&1 \
  || fail_log "the dev shell did not start from this checkout" "$log"
! grep -qF Traceback "$log" || fail_log "entered from this checkout, the installer crashed" "$log"
[ -f "$REPO/.pre-commit-config.yaml" ] && [ ! -L "$REPO/.pre-commit-config.yaml" ] \
  && [ "$(git -C "$REPO" hash-object .pre-commit-config.yaml)" = "$config_before" ] \
  || fail "control: the committed .pre-commit-config.yaml was replaced or changed"
# The pre-push dispatcher is the publication gate.
for hook in ${dispatched[@]+"${dispatched[@]}"}; do
  [ -f "$hooks/$hook" ] && [ ! -L "$hooks/$hook" ] && [ -x "$hooks/$hook" ] \
    && grep -q 'reprobuild hook dispatcher protocol=2' "$hooks/$hook" \
    || fail "control: the Reprobuild dispatcher in $hook was displaced"
  [ -f "$hooks/$hook.repro-managed" ] && [ ! -L "$hooks/$hook.repro-managed" ] \
    && [ -x "$hooks/$hook.repro-managed" ] \
    || fail "control: missing regular executable managed $hook.repro-managed"
  [ ! -e "$hooks/$hook.legacy" ] || fail "control: a displaced $hook.legacy was left behind"
done

if [ -n "$engine" ]; then
  echo "PASS: entered from another repository the dev shell writes nothing there; from this repository it retires the old shim, puts displaced dispatchers back and installs prek's hooks under the engine's dispatchers once, then writes nothing"
else
  echo "PASS (engine arm not run: DEV_SHELL_TEST_ALLOW_NO_ENGINE=1): entered from another repository the dev shell writes nothing there; from this repository without an engine it retires the old shim, puts displaced dispatchers back, says it installed no hooks, then writes nothing"
fi
