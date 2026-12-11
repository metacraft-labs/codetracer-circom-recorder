"""Exercise genuine Git registration and filesystem ownership, without mocks.

Each case owns a temporary primary/linked worktree populated with the actual
owning declaration bytes. It never changes the production checkout or a user
hook. Native installer/template/default-hook controls remain separate tests.

One fixture stands in for a different Git build: a two-line shell wrapper,
named `git` and placed first on PATH, that runs the real Git with
GIT_TEMPLATE_DIR set to a copy of the real templates whose pre-push.sample
shebang names another bash. It is justified because the defect it guards
against only appears with a Git distribution other than the one on the test
host (Nix rewrites sample shebangs per platform), and installing a second Git
is not possible here. It is not a mock: every command still runs the real Git,
and the wrapper sets the variable itself, so the installer's isolation of
GIT_TEMPLATE_DIR cannot strip it, just as it cannot strip a compiled-in path.

DevShellEntry runs the installer's --dev-shell mode, which every dev-shell
entry runs, on the same fixtures. Its cases without a Repro engine put
STAND_IN_DISPATCHER where the engine's dispatcher would be: a fixed body that
starts with the dispatcher header the installer recognises and is never run.
Its engine cases need a real engine and fail without one.
DevShellEntryInsideWorkspace reruns them with the fixtures inside a
Reprobuild workspace, where the managed bodies the engine writes name a
directory of the workspace; ManagedBodyComparison checks, on synthetic
bodies, the comparison that lets that one line differ.

PortableConfigNativePython checks the committed config's interpreter request:
that Prek itself accepts the file, its source shape, and real Prek installing
a hook environment under it in a private repository, with and without a
native Python on PATH, and without the request.
"""
from __future__ import annotations
import importlib.util
import fcntl
import hashlib
import os
import re
import shlex
import stat
from pathlib import Path
import shutil
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
SPEC = importlib.util.spec_from_file_location("owned_hook_installer", ROOT / "tools/install-canonical-hooks.py")
if SPEC is None or SPEC.loader is None:
    raise RuntimeError("missing actual owning installer module")
INSTALLER = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(INSTALLER)
CONFIG = ROOT / ".pre-commit-config.yaml"
# Prek 0.2.17's error when a `system` request finds no native interpreter, and
# its log line when a request that allows downloads retries with a managed
# CPython (src/languages/python/python.rs at the v0.2.17 tag).
NATIVE_ONLY_REFUSAL = "No suitable system Python version found and downloads are disabled"
MANAGED_PYTHON_RETRY = "Retrying venv creation with managed Python downloads"
# The committed request: its top-level key line and the indented or blank
# lines under it.
REQUEST_BLOCK = re.compile(r"(?m)^default_language_version:.*\n(?:(?:[ \t]+.*)?\n)*")


def top_level_block_mapping(text: str, key: str) -> dict[str, str] | None:
    """Return the `name: scalar` entries of the top-level block mapping `key`.

    The dev shell's python3 has no YAML library, so this reads only the shape
    the committed config uses: a top-level `key:` line followed by
    more-indented `name: scalar` lines. Anything else under that key (an
    inline value, a nested block, a repeated name) raises rather than being
    guessed at. Returns None when the document has no such top-level key.
    """
    entries: dict[str, str] | None = None
    inside = False
    indent = None
    for number, line in enumerate(text.splitlines(), 1):
        content = re.sub(r"(?:^|\s)#.*", "", line).rstrip()
        if not content:
            continue
        if not line[0].isspace():
            name, colon, rest = content.partition(":")
            inside = bool(colon) and name == key
            if inside:
                if entries is not None:
                    raise ValueError(f"line {number}: top-level {key!r} appears twice")
                if rest.strip():
                    raise ValueError(f"line {number}: {key!r} is not a block mapping")
                entries, indent = {}, None
            continue
        if not inside:
            continue
        stripped = content.lstrip()
        width = len(content) - len(stripped)
        indent = width if indent is None else indent
        name, colon, value = stripped.partition(":")
        value = value.strip()
        if (width != indent or not colon or not value or name in entries
                or not re.fullmatch(r"[A-Za-z_][A-Za-z0-9_-]*", name)):
            raise ValueError(f"line {number}: unsupported entry under {key!r}: {line!r}")
        if len(value) >= 2 and value[0] == value[-1] and value[0] in "\"'":
            value = value[1:-1]
        entries[name] = value
    return entries


class OwnedRepositoryFixture:
    """A primary and a registered linked worktree with the owning declarations.

    Mixed into each TestCase that needs the fixture, so a new case class reuses
    it without re-running the cases of another.
    """

    def setUp(self) -> None:
        # This suite also runs inside a real Git hook. Inherited repository,
        # index and command-configuration variables belong to that outer Git
        # transaction, not these private repositories. Restore them afterward;
        # individual negative controls explicitly inject their own Git settings.
        inherited_git = {key: value for key, value in os.environ.items() if key.startswith("GIT_")}
        for key in inherited_git:
            del os.environ[key]
        self.addCleanup(os.environ.update, inherited_git)
        self.temporary = tempfile.TemporaryDirectory(prefix="circom-hook-ownership-")
        self.addCleanup(self.temporary.cleanup)
        self.base = self.fixture_base(Path(self.temporary.name))
        # The private repositories must not read the developer's or runner's
        # global/system Git configuration either: a self-hosted runner with
        # commit.gpgsign=true and no usable key fails every fixture commit
        # ("gpg failed to sign the data"). Every Git process this suite starts,
        # directly or through the installer, Repro and Prek, inherits this
        # environment. An empty file (not /dev/null) keeps `git config
        # --global` reads well-defined. Negative controls that need a specific
        # global configuration still override GIT_CONFIG_GLOBAL per command.
        # Cleanups run last-in first-out, so these are removed before the
        # inherited GIT_* values above are restored.
        isolated_global = self.base / "isolated-global-gitconfig"
        isolated_global.write_bytes(b"")
        os.environ["GIT_CONFIG_GLOBAL"] = str(isolated_global)
        os.environ["GIT_CONFIG_NOSYSTEM"] = "1"
        self.addCleanup(os.environ.pop, "GIT_CONFIG_GLOBAL", None)
        self.addCleanup(os.environ.pop, "GIT_CONFIG_NOSYSTEM", None)
        self.primary = self.base / "primary"
        self.linked = self.base / "linked"
        self.primary.mkdir()
        self.git = shutil.which("git")
        if self.git is None:
            self.fail("missing declared native Git")
        self.command("init", "-q")
        self.command("config", "user.name", "Owned hook fixture")
        self.command("config", "user.email", "owned-hook-fixture@example.invalid")
        for name in INSTALLER.OWNING_DECLARATIONS:
            source = ROOT / name
            if source.is_symlink() or not source.is_file():
                self.fail(f"missing regular owning declaration: {name}")
            target = self.primary / name
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(source.read_bytes())
        self.command("add", "--", *INSTALLER.OWNING_DECLARATIONS)
        self.command("commit", "-q", "-m", "Own exact declaration fixture")
        self.command("worktree", "add", "--detach", str(self.linked), "HEAD")

    def fixture_base(self, temporary: Path) -> Path:
        """Directory, as the caller names it, that holds every fixture repo."""
        return temporary

    def command(self, *args: str) -> str:
        result = subprocess.run([self.git, *args], cwd=self.primary, text=True,
                                stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        self.assertEqual(result.returncode, 0, result.stdout)
        return result.stdout.strip()

    def inventory(self) -> dict[str, tuple[str, int, str]]:
        result = {}
        for path in sorted(self.primary.rglob("*")):
            mode = stat.S_IMODE(path.lstat().st_mode)
            if path.is_symlink():
                result[str(path.relative_to(self.primary))] = ("link", mode, os.readlink(path))
            elif path.is_file():
                result[str(path.relative_to(self.primary))] = ("file", mode, hashlib.sha256(path.read_bytes()).hexdigest())
            elif path.is_dir():
                result[str(path.relative_to(self.primary))] = ("directory", mode, "")
            else:
                self.fail(f"unexpected special fixture path: {path}")
        return result

    def assert_installer_refuses(self, expected: str, extra_env: dict[str, str] | None = None, bootstrap: bool = False) -> None:
        repro = os.environ.get("REPROBUILD_REPRO") or shutil.which("repro")
        if not repro:
            self.fail("missing declared matching native Repro for real installer refusal control")
        env = os.environ.copy()
        env["PYTHONDONTWRITEBYTECODE"] = "1"
        if extra_env:
            env.update(extra_env)
        before = self.inventory()
        result = subprocess.run(
            [os.sys.executable, str(self.primary / "tools/install-canonical-hooks.py"), "--repro", repro]
            + (["--bootstrap-managed"] if bootstrap else []),
            cwd=self.primary, env=env, capture_output=True, text=True,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(expected, result.stdout + result.stderr)
        self.assertEqual(self.inventory(), before, "refused installation changed owned filesystem bytes/types/modes")


class CommonHooksOwnership(OwnedRepositoryFixture, unittest.TestCase):
    def test_missing_managed_bootstrap_refuses_before_writes(self) -> None:
        self.assert_installer_refuses("must be established by ownership-checked caller bootstrap")

    def test_real_fresh_matching_bootstrap(self) -> None:
        repro = os.environ.get("REPROBUILD_REPRO") or shutil.which("repro")
        if not repro:
            self.fail("missing declared matching engine")
        env = os.environ.copy()
        env["PYTHONDONTWRITEBYTECODE"] = "1"
        source_before = {name: (self.primary / name).read_bytes() for name in INSTALLER.OWNING_DECLARATIONS}
        result = subprocess.run(
            [os.sys.executable, str(self.primary / "tools/install-canonical-hooks.py"),
                "--bootstrap-managed", "--repro", repro], cwd=self.primary,
            env=env, capture_output=True, text=True,
        )
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("Ownership-checked matching managed bootstrap complete", result.stdout)
        hooks = self.primary / ".git/hooks"
        expected_bodies = INSTALLER.selected_managed_bodies(Path(repro), self.git)
        self.assertEqual({p.name for p in hooks.glob("pre-push*")}, {"pre-push", "pre-push.repro-managed", "pre-push.sample"})
        for name, expected in expected_bodies.items():
            target = hooks / name
            self.assertFalse(target.is_symlink())
            self.assertEqual(stat.S_IMODE(target.stat().st_mode), 0o755)
            self.assertEqual(target.read_bytes(), expected)
        self.assertEqual({name: (self.primary / name).read_bytes() for name in INSTALLER.OWNING_DECLARATIONS}, source_before)

    def test_selected_engine_full_install_and_reinstall(self) -> None:
        # A genuine local system hook isolates chaining from upstream checker
        # downloads. Both registered worktrees retain the same declaration.
        config = "repos:\n- repo: local\n  hooks:\n  - id: smoke\n    name: smoke\n    entry: /bin/sh -c 'touch canonical-smoke-ran'\n    language: system\n    always_run: true\n    pass_filenames: false\n"
        for worktree in (self.primary, self.linked):
            (worktree / ".pre-commit-config.yaml").write_text(config)
        repro = os.environ.get("REPROBUILD_REPRO") or shutil.which("repro")
        self.assertIsNotNone(repro, "real Repro required")
        factory = self.base / "factory"
        subprocess.run([self.git, "init", "--quiet", str(factory)], check=True)
        subprocess.run([repro, "hooks", "ensure", "--vcs", str(factory)], check=True, capture_output=True)
        names = ("pre-commit", "pre-commit.repro-managed", "pre-push", "pre-push.repro-managed")
        expected = {name: (factory / ".git/hooks" / name).read_bytes() for name in names}
        command = [os.sys.executable, str(self.primary / "tools/install-canonical-hooks.py"), "--repro", repro]
        env = os.environ.copy()
        env["PYTHONDONTWRITEBYTECODE"] = "1"
        for args in (["--bootstrap-managed"], [], ["--bootstrap-managed"], []):
            result = subprocess.run(command + args, cwd=self.primary, env=env, capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            for name, body in expected.items():
                self.assertEqual((self.primary / ".git/hooks" / name).read_bytes(), body)
        for kind in ("pre-commit", "pre-push"):
            local = self.primary / ".git/hooks" / (kind + ".repro-local")
            self.assertEqual(local.read_bytes(), INSTALLER.canonical_body(INSTALLER.selected_tool("prek"), kind))
        self.command("add", ".pre-commit-config.yaml")
        result = subprocess.run([str(self.primary / ".git/hooks/pre-commit")], cwd=self.primary,
                                env=env, capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertTrue((self.primary / "canonical-smoke-ran").is_file())

    def test_group_writable_umask_installs_owner_only_writable_hooks(self) -> None:
        # Regression: some self-hosted CI runners run with
        # umask 002, under which Repro and Prek create 0775 hooks and the
        # installer used to refuse its own private generation ("selected Repro
        # generated invalid managed hook"). The installer must pin the umask
        # for the hooks it generates, so the outcome is the same 0755 shape
        # as under the common 022 default. Children inherit this test's umask.
        previous_umask = os.umask(0o002)
        self.addCleanup(os.umask, previous_umask)
        repro = os.environ.get("REPROBUILD_REPRO") or shutil.which("repro")
        self.assertIsNotNone(repro, "real Repro required")
        # In-process library use must succeed and must restore the caller's umask.
        bodies = INSTALLER.selected_managed_bodies(Path(repro), self.git)
        self.assertEqual(set(bodies), {"pre-commit", "pre-commit.repro-managed", "pre-push", "pre-push.repro-managed"})
        self.assertEqual(os.umask(0o002), 0o002, "selected_managed_bodies leaked its pinned umask")
        config = "repos:\n- repo: local\n  hooks:\n  - id: smoke\n    name: smoke\n    entry: /bin/sh -c 'touch canonical-smoke-ran'\n    language: system\n    always_run: true\n    pass_filenames: false\n"
        for worktree in (self.primary, self.linked):
            (worktree / ".pre-commit-config.yaml").write_text(config)
        command = [os.sys.executable, str(self.primary / "tools/install-canonical-hooks.py"), "--repro", repro]
        env = os.environ.copy()
        env["PYTHONDONTWRITEBYTECODE"] = "1"
        hooks = self.primary / ".git/hooks"
        # setUp ran `git init` under the suite's ambient umask; reproduce the
        # 0775 sample a repository created under umask 002 carries (Git copies
        # templates as 0777 & ~umask) so that pre-existing state is covered too.
        (hooks / "pre-push.sample").chmod(0o775)
        for args in (["--bootstrap-managed"], []):
            result = subprocess.run(command + args, cwd=self.primary, env=env, capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        for name, body in bodies.items():
            target = hooks / name
            self.assertFalse(target.is_symlink())
            self.assertEqual(target.read_bytes(), body, name)
            self.assertEqual(stat.S_IMODE(target.stat().st_mode), 0o755, name)
        for kind in ("pre-commit", "pre-push"):
            local = hooks / (kind + ".repro-local")
            self.assertEqual(local.read_bytes(), INSTALLER.canonical_body(INSTALLER.selected_tool("prek"), kind))
            self.assertEqual(stat.S_IMODE(local.stat().st_mode), 0o755, local.name)

    def test_unknown_hook_refuses_before_bootstrap_writes(self) -> None:
        hook = self.primary / ".git/hooks/pre-commit"
        hook.write_bytes(b"#!/bin/sh\necho genuinely unknown owned fixture\n")
        hook.chmod(0o755)
        self.assert_installer_refuses("unknown or modified owning local hook body", bootstrap=True)

    def test_modified_native_sample_body_and_mode_refuse_before_bootstrap(self) -> None:
        sample = self.primary / ".git/hooks/pre-push.sample"
        original = sample.read_bytes()
        original_mode = stat.S_IMODE(sample.stat().st_mode)
        # A non-executable or world-writable sample is no mode `git init`
        # produces under any umask (0777 & ~umask), so it was changed later.
        for mutation in ("body", "mode", "world-writable"):
            with self.subTest(mutation=mutation):
                try:
                    if mutation == "body":
                        sample.write_bytes(original + b"# genuinely modified sample\n")
                    elif mutation == "mode":
                        sample.chmod(0o644)
                    else:
                        sample.chmod(0o777)
                    self.assert_installer_refuses("modified pre-push hook body or mode", bootstrap=True)
                finally:
                    sample.write_bytes(original)
                    sample.chmod(original_mode)
                self.assertEqual(sample.read_bytes(), original)
                self.assertEqual(stat.S_IMODE(sample.stat().st_mode), original_mode)

    def test_selected_git_sample_is_the_one_git_init_installed(self) -> None:
        # The fixture repository was created by the same real Git, so its
        # sample is exactly what the installer derives from that Git.
        sample = (self.primary / ".git/hooks/pre-push.sample").read_bytes()
        self.assertEqual(INSTALLER.selected_git_pre_push_sample(self.git), sample)
        # An inherited template override must not change the reference: the
        # derivation reports the distribution's own sample, not the caller's.
        override = self.base / "inherited-template"
        (override / "hooks").mkdir(parents=True)
        (override / "hooks/pre-push.sample").write_bytes(b"#!/bin/sh\n# inherited override\n")
        os.environ["GIT_TEMPLATE_DIR"] = str(override)
        self.addCleanup(os.environ.pop, "GIT_TEMPLATE_DIR", None)
        self.assertEqual(INSTALLER.selected_git_pre_push_sample(self.git), sample)

    def other_git_build(self) -> tuple[Path, bytes]:
        """Create a `git` that installs a sample no known hash covers.

        Returns the directory to put first on PATH and that Git's sample body.
        See the module docstring for why a wrapper stands in for a real build.
        """
        stock = self.base / "stock-template-source"
        subprocess.run([self.git, "init", "--quiet", str(stock)], check=True)
        template = self.base / "other-git-templates"
        template.mkdir()
        for name in ("hooks", "info"):
            shutil.copytree(stock / ".git" / name, template / name, symlinks=True)
        shutil.copy2(stock / ".git/description", template / "description")
        sample = template / "hooks/pre-push.sample"
        mode = stat.S_IMODE(sample.stat().st_mode)
        _, rest = sample.read_bytes().split(b"\n", 1)
        sample.write_bytes(b"#!/opt/other-git-build/bin/bash\n" + rest)
        sample.chmod(mode)
        bindir = self.base / "other-git-build"
        bindir.mkdir()
        wrapper = bindir / "git"
        wrapper.write_text(
            "#!/bin/sh\nexport GIT_TEMPLATE_DIR=" + shlex.quote(str(template))
            + "\nexec " + shlex.quote(self.git) + ' "$@"\n'
        )
        wrapper.chmod(0o755)
        # Controls: this Git really creates the substituted sample, and that
        # body is outside the known list, so only the comparison with the
        # selected Git can qualify it.
        body = sample.read_bytes()
        created = self.base / "other-git-created"
        subprocess.run([str(wrapper), "init", "--quiet", str(created)], check=True)
        self.assertEqual((created / ".git/hooks/pre-push.sample").read_bytes(), body)
        self.assertEqual(INSTALLER.selected_git_pre_push_sample(str(wrapper)), body)
        self.assertNotIn(hashlib.sha256(body).hexdigest(), INSTALLER.KNOWN_GIT_PRE_PUSH_SAMPLE_BODIES)
        self.assertNotEqual(body, (self.primary / ".git/hooks/pre-push.sample").read_bytes())
        return bindir, body

    def test_sample_from_selected_git_outside_known_list_installs(self) -> None:
        # Regression: on macOS the development shell's Git installs a sample
        # whose shebang names a darwin bash, a body absent from the known
        # list, and the installer refused the repository that Git created.
        bindir, body = self.other_git_build()
        hooks = self.primary / ".git/hooks"
        sample = hooks / "pre-push.sample"
        mode = stat.S_IMODE(sample.stat().st_mode)
        sample.write_bytes(body)
        config = "repos:\n- repo: local\n  hooks:\n  - id: smoke\n    name: smoke\n    entry: /bin/sh -c 'touch canonical-smoke-ran'\n    language: system\n    always_run: true\n    pass_filenames: false\n"
        for worktree in (self.primary, self.linked):
            (worktree / ".pre-commit-config.yaml").write_text(config)
        repro = os.environ.get("REPROBUILD_REPRO") or shutil.which("repro")
        self.assertIsNotNone(repro, "real Repro required")
        env = os.environ.copy()
        env["PYTHONDONTWRITEBYTECODE"] = "1"
        env["PATH"] = str(bindir) + os.pathsep + env["PATH"]
        command = [os.sys.executable, str(self.primary / "tools/install-canonical-hooks.py"), "--repro", repro]
        for args in (["--bootstrap-managed"], []):
            result = subprocess.run(command + args, cwd=self.primary, env=env, capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(sample.read_bytes(), body)
        self.assertEqual(stat.S_IMODE(sample.stat().st_mode), mode)
        expected_local = INSTALLER.canonical_body(INSTALLER.selected_tool("prek"), "pre-push")
        self.assertEqual((hooks / "pre-push.repro-local").read_bytes(), expected_local)

    def test_sample_from_unselected_or_modified_git_template_refuses(self) -> None:
        bindir, body = self.other_git_build()
        sample = self.primary / ".git/hooks/pre-push.sample"
        selected = {"PATH": str(bindir) + os.pathsep + os.environ["PATH"]}
        for case, contents, env in (
            # The other build's sample, judged against the real Git: it is
            # neither what that Git installs nor a known body.
            ("unselected Git", body, None),
            # The selected Git's own sample, changed after creation.
            ("modified", body + b"# genuinely modified sample\n", selected),
        ):
            with self.subTest(case=case):
                sample.write_bytes(contents)
                self.assert_installer_refuses(
                    "modified pre-push hook body or mode: pre-push.sample", env, bootstrap=True)

    def test_unknown_managed_body_refuses_before_writes(self) -> None:
        hook = self.primary / ".git/hooks/pre-commit"
        hook.write_bytes(b"#!/usr/bin/env sh\n# reprobuild hook dispatcher protocol=2\n# deliberate modified fixture\n")
        hook.chmod(0o755)
        self.assert_installer_refuses("unknown or modified managed hook template")

    def engine_managed_body_lines(self) -> tuple[list[bytes], int]:
        """The engine's pre-commit.repro-managed lines, and where its refusal line is."""
        repro = os.environ.get("REPROBUILD_REPRO") or shutil.which("repro")
        if not repro:
            self.fail("missing declared matching engine")
        lines = INSTALLER.selected_managed_bodies(Path(repro), self.git)["pre-commit.repro-managed"].split(b"\n")
        at = [index for index, line in enumerate(lines) if line.startswith(INSTALLER.REFUSAL_RECORD_DIR_ASSIGNMENT)]
        self.assertEqual(len(at), 1, "control: the engine's managed body has no single refusal-record line")
        return lines, at[0]

    def test_managed_body_naming_another_workspace_directory_installs(self) -> None:
        # A managed body the engine wrote for another place, a workspace this
        # repository was in when the engine last wrote its hooks, is accepted:
        # it differs from the engine's body here only in the directory it names
        # (INSTALLER.REFUSAL_RECORD_DIR_ASSIGNMENT).
        lines, at = self.engine_managed_body_lines()
        repro = os.environ.get("REPROBUILD_REPRO") or shutil.which("repro")
        for worktree in (self.primary, self.linked):
            (worktree / ".pre-commit-config.yaml").write_text(SMOKE_CONFIG)
        subprocess.run([repro, "hooks", "ensure", "--vcs", str(self.primary)], check=True, capture_output=True)
        elsewhere = "/elsewhere/a workspace/.repro/build/reports/managed-hook-refusals/" + "0123456789abcdef" * 4
        lines[at] = INSTALLER.REFUSAL_RECORD_DIR_ASSIGNMENT + INSTALLER.repro_shell_word(elsewhere.encode())
        hook = self.primary / ".git/hooks/pre-commit.repro-managed"
        hook.write_bytes(b"\n".join(lines))
        hook.chmod(0o755)
        env = os.environ.copy()
        env["PYTHONDONTWRITEBYTECODE"] = "1"
        command = [os.sys.executable, str(self.primary / "tools/install-canonical-hooks.py"), "--repro", repro]
        for args in (["--bootstrap-managed"], []):
            result = subprocess.run(command + args, cwd=self.primary, env=env, capture_output=True, text=True,
                                    check=False)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        bodies = INSTALLER.selected_managed_bodies(Path(repro), self.git)
        for name, body in bodies.items():
            self.assertTrue(INSTALLER.managed_body_matches((self.primary / ".git/hooks" / name).read_bytes(), body), name)

    def test_managed_body_with_a_changed_refusal_line_refuses_before_writes(self) -> None:
        # The one line a managed body may differ in still has to be one the
        # engine writes, and nothing beside it may differ.
        lines, at = self.engine_managed_body_lines()
        directory = INSTALLER.REFUSAL_RECORD_DIR_ASSIGNMENT + b"/elsewhere/ws/.repro/build/reports/managed-hook-refusals/" + b"0" * 64
        for case, changed in (
            ("command substitution", lines[:at] + [INSTALLER.REFUSAL_RECORD_DIR_ASSIGNMENT + b"$(touch pwned)"] + lines[at + 1:]),
            ("directory and the next line", lines[:at] + [directory, b"touch pwned"] + lines[at + 2:]),
            ("directory and an added line", lines[:at] + [directory, b"touch pwned"] + lines[at + 1:]),
        ):
            with self.subTest(case=case):
                hook = self.primary / ".git/hooks/pre-commit.repro-managed"
                hook.write_bytes(b"\n".join(changed))
                hook.chmod(0o755)
                self.assert_installer_refuses(
                    "unknown or modified managed hook template: pre-commit.repro-managed", bootstrap=True)

    def test_broken_existing_and_local_links_refuse_before_writes(self) -> None:
        for name in ("pre-commit", "pre-commit.repro-local"):
            with self.subTest(name=name):
                hook = self.primary / ".git/hooks" / name
                hook.symlink_to(self.base / "genuinely-absent-hook")
                try:
                    self.assert_installer_refuses("symlink")
                finally:
                    hook.unlink()

    def test_external_effective_global_path_refuses_before_writes(self) -> None:
        external = self.base / "external-hooks"
        external.mkdir()
        config = self.base / "private-global-gitconfig"
        subprocess.run([self.git, "config", "--file", str(config), "core.hooksPath", str(external)], check=True)
        original_config = config.read_bytes()
        self.assert_installer_refuses(
            "nonowning or unqualified hooks directory",
            {"GIT_CONFIG_GLOBAL": str(config), "GIT_CONFIG_NOSYSTEM": "1"},
        )
        self.assertEqual(config.read_bytes(), original_config)
        self.assertEqual(list(external.iterdir()), [])

    def test_symlink_common_hooks_refuses_before_writes(self) -> None:
        hooks = self.primary / ".git/hooks"
        backup = self.primary / ".git/hooks-fixture-backup"
        hooks.rename(backup)
        external = self.base / "external-hooks"
        external.mkdir()
        hooks.symlink_to(external, target_is_directory=True)
        self.assert_installer_refuses("own hooks directory is symlink")
        self.assertEqual(list(external.iterdir()), [])

    def test_primary_and_registered_linked_worktree(self) -> None:
        # The common directory is returned symlink-resolved, as Git reports it.
        expected = self.primary.resolve(strict=True) / ".git"
        self.assertEqual(INSTALLER.owned_common_directory(self.git, self.primary), expected)
        self.assertEqual(INSTALLER.owned_common_directory(self.git, self.linked), expected)

    def test_different_config_refuses_without_changes(self) -> None:
        config = self.linked / ".pre-commit-config.yaml"
        original = config.read_bytes()
        config.write_bytes(original + b"\n# deliberately different owned fixture\n")
        before = self.command("config", "--local", "--list")
        with self.assertRaisesRegex(RuntimeError, "declaration differs"):
            INSTALLER.owned_common_directory(self.git, self.linked)
        self.assertEqual(self.command("config", "--local", "--list"), before)
        self.assertEqual(config.read_bytes(), original + b"\n# deliberately different owned fixture\n")

    def test_different_sdk_refuses(self) -> None:
        sdk = self.linked / "tools/circom-bus-sdk/default.nix"
        sdk.write_bytes(sdk.read_bytes() + b"\n# deliberately different SDK fixture\n")
        with self.assertRaisesRegex(RuntimeError, "declaration differs"):
            INSTALLER.owned_common_directory(self.git, self.linked)

    def test_unregistered_link_refuses(self) -> None:
        unregistered = self.base / "unregistered"
        unregistered.mkdir()
        (unregistered / ".git").write_bytes((self.linked / ".git").read_bytes())
        with self.assertRaisesRegex(RuntimeError, "not registered"):
            INSTALLER.owned_common_directory(self.git, unregistered)

    def test_symlinked_worktree_root_refuses(self) -> None:
        # Only ancestors are canonicalised: a root that is itself a symlink to
        # the registered primary is not that worktree.
        alias = self.base / "primary-alias"
        alias.symlink_to(self.primary, target_is_directory=True)
        with self.assertRaisesRegex(RuntimeError, "not registered"):
            INSTALLER.owned_common_directory(self.git, alias)

    def test_symlinked_hooks_argument_refuses_without_writes(self) -> None:
        # A hooks path that is a symlink to the genuine default hooks directory
        # must not be accepted as that directory.
        hooks = self.primary / ".git/hooks"
        hooks.mkdir(exist_ok=True)
        alias = self.base / "hooks-alias"
        alias.symlink_to(hooks, target_is_directory=True)
        original = self.inventory()
        with self.assertRaisesRegex(RuntimeError, "native default hooks differ"):
            INSTALLER.native_install_environment(os.environ.copy(), self.git, self.primary, alias)
        self.assertEqual(self.inventory(), original)

    def test_symlink_declaration_refuses(self) -> None:
        config = self.linked / ".pre-commit-config.yaml"
        config.unlink()
        config.symlink_to(self.primary / ".pre-commit-config.yaml")
        with self.assertRaisesRegex(RuntimeError, "not regular"):
            INSTALLER.owned_common_directory(self.git, self.linked)


    def test_configured_owner_native_generation_preserves_config(self) -> None:
        hooks = self.primary / ".git/hooks"
        self.command("config", "core.hooksPath", str(hooks))
        original = (self.primary / ".git/config").read_bytes()
        env = INSTALLER.native_install_environment(os.environ.copy(), self.git, self.primary, hooks)
        prek = shutil.which("prek")
        self.assertIsNotNone(prek, "missing declared native Prek")
        subprocess.run([prek, "install"], cwd=self.primary, env=env, check=True)
        generated = hooks / "pre-commit"
        self.assertEqual(generated.read_bytes(), INSTALLER.native_generated_body(prek))
        self.assertEqual(stat.S_IMODE(generated.stat().st_mode), 0o755)
        self.assertEqual((self.primary / ".git/config").read_bytes(), original)
        self.assertEqual(self.command("config", "--get", "core.hooksPath"), str(hooks))

    def test_ambiguous_command_configuration_refuses_without_writes(self) -> None:
        original = self.inventory()
        for key in ("GIT_CONFIG_COUNT", "GIT_CONFIG_PARAMETERS", "GIT_CONFIG_KEY_0", "GIT_CONFIG_VALUE_0"):
            env = os.environ.copy()
            env[key] = "1"
            with self.assertRaisesRegex(RuntimeError, "ambiguous inherited"):
                INSTALLER.native_install_environment(env, self.git, self.primary, self.primary / ".git/hooks")
            self.assertEqual(self.inventory(), original)

    def test_relative_hooks_path_is_located_from_a_linked_worktree(self) -> None:
        # Regression: with the relative core.hooksPath `.git/hooks` that
        # git-hooks.nix's installer once set, `git rev-parse
        # --path-format=absolute --git-path hooks` fails in a linked worktree
        # ("Not a directory"), so the installer's repair of that very setting
        # was never reached there.
        self.command("config", "--local", "core.hooksPath", ".git/hooks")
        failed = subprocess.run([self.git, "rev-parse", "--path-format=absolute", "--git-path", "hooks"],
                                cwd=self.linked, capture_output=True, text=True)
        self.assertNotEqual(failed.returncode, 0, "control: Git resolves the relative path in a linked worktree")
        original = self.inventory()
        location = INSTALLER.owned_hooks_location(self.git, self.linked)
        self.assertEqual(location.hooks, self.primary.resolve(strict=True) / ".git/hooks")
        self.assertTrue(location.relative_hooks_path)
        self.assertTrue(location.repair_registered_relative_path)
        primary = INSTALLER.owned_hooks_location(self.git, self.primary)
        self.assertEqual((primary.relative_hooks_path, primary.repair_registered_relative_path), (True, False))
        self.assertEqual(self.inventory(), original)

    def test_relative_hooks_path_is_repaired_by_bootstrap_from_a_linked_worktree(self) -> None:
        repro = os.environ.get("REPROBUILD_REPRO") or shutil.which("repro")
        if not repro:
            self.fail("missing declared matching engine")
        self.command("config", "--local", "core.hooksPath", ".git/hooks")
        env = os.environ.copy()
        env["PYTHONDONTWRITEBYTECODE"] = "1"
        result = subprocess.run(
            [os.sys.executable, str(self.linked / "tools/install-canonical-hooks.py"),
                "--bootstrap-managed", "--repro", repro],
            cwd=self.linked, env=env, capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        hooks = self.primary.resolve(strict=True) / ".git/hooks"
        self.assertEqual(self.command("config", "--local", "--get", "core.hooksPath"), str(hooks))
        effective = subprocess.run(
            [self.git, "rev-parse", "--path-format=absolute", "--git-path", "hooks"],
            cwd=self.linked, capture_output=True, text=True, check=True).stdout.strip()
        self.assertEqual(effective, str(hooks))
        self.assertTrue((hooks / "pre-push").is_file())

class SymlinkedTemporaryRootOwnership(CommonHooksOwnership):
    """Rerun every ownership case with the fixtures reached through a symlink.

    On macOS /var and /tmp are symlinks into /private, so a repository made
    under tempfile's default directory is named /var/folders/... by the caller
    but reported by Git as /private/var/folders/.... Comparing the two forms
    refused genuine owners there ("owning worktree is not registered",
    "native default hooks differ from verified owning hooks"). This class
    reproduces that shape on every host with a real symlink, so the whole
    suite also proves that an ancestor symlink does not change any verdict
    while the leaf symlink refusals above still hold.
    """

    def fixture_base(self, temporary: Path) -> Path:
        real = temporary / "real-root"
        real.mkdir()
        alias = temporary / "symlinked-root"
        alias.symlink_to(real, target_is_directory=True)
        # Control: the fixtures really are named through a symlinked ancestor.
        self.assertTrue(alias.is_symlink())
        self.assertNotEqual(alias.resolve(strict=True), alias)
        return alias


class ManagedBodyComparison(unittest.TestCase):
    """INSTALLER.managed_body_matches, on bodies of the shape Repro writes.

    A managed body Repro wrote into a repository may name a directory of that
    repository's workspace where the body generated in the installer's scratch
    repository names '' (INSTALLER.REFUSAL_RECORD_DIR_ASSIGNMENT). Only that
    one line may differ, and only between spellings Repro writes.
    """

    DIGEST = b"0123456789abcdef" * 4

    @staticmethod
    def body(word: bytes, tail: bytes = b"exit 0\n") -> bytes:
        return (b"#!/usr/bin/env sh\n# reprobuild managed pre-commit hook\nset -eu\n"
                + INSTALLER.REFUSAL_RECORD_DIR_ASSIGNMENT + word + b"\n"
                + b"REPRO_REFUSAL_RECORD_NAME=pre-commit-contract-refusal.json\n"
                + b"REPRO_INSTALLING_BUILD=/nix/store/0123-repro/bin/repro\n" + tail)

    def directory(self, workspace: bytes) -> bytes:
        return workspace + b"/.repro/build/reports/managed-hook-refusals/" + self.DIGEST

    def test_accepts_each_directory_repro_writes(self) -> None:
        scratch = self.body(b"''")
        for word in (
            b"''",
            self.directory(b"/home/dev/workspace"),
            self.directory(b""),
            self.directory(b"/srv/ws@2+x=y:z%_-.d"),
            b"'" + self.directory(b"/home/a developer/workspace") + b"'",
            b"'" + self.directory(b"/home/o'\"'\"'brien/workspace") + b"'",
            b"'" + self.directory(b"/home/a,b/workspace") + b"'",
            b"'" + self.directory(b"/home/caf\xc3\xa9/workspace") + b"'",
        ):
            with self.subTest(word=word):
                self.assertTrue(INSTALLER.managed_body_matches(self.body(word), scratch))
                # Either side may name the directory: a scratch repository
                # inside a workspace names one of its own.
                self.assertTrue(INSTALLER.managed_body_matches(scratch, self.body(word)))

    def test_refuses_any_other_spelling_or_value(self) -> None:
        scratch = self.body(b"''")
        for word in (
            b"",
            b"'",
            b"$(touch pwned)",
            b"`touch pwned`",
            b"'$(touch pwned)'",
            b'"' + self.directory(b"/home/dev/workspace") + b'"',
            # Quoted though every character is one Repro leaves bare.
            b"'" + self.directory(b"/home/dev/workspace") + b"'",
            # Bare though Repro quotes a space, a comma and a quote.
            self.directory(b"/home/a,b/workspace"),
            b"'" + self.directory(b"/home/o'brien/workspace") + b"'",
            self.directory(b"/home/dev/workspace") + b";touch pwned",
            b"'" + self.directory(b"/home/dev/workspace") + b";touch pwned'",
            b"'' # comment",
            b"'' ",
            self.directory(b"home/dev/workspace"),
            b"/home/dev/workspace/.repro/build/reports/" + self.DIGEST,
            b"/home/dev/workspace/.repro/build/reports/managed-hook-refusals/" + self.DIGEST.upper(),
            b"/home/dev/workspace/.repro/build/reports/managed-hook-refusals/" + self.DIGEST[:-1],
            b"/home/dev/workspace/.repro/build/reports/managed-hook-refusals/" + self.DIGEST + b"/x",
        ):
            with self.subTest(word=word):
                self.assertIsNone(INSTALLER.refusal_record_dir_value(INSTALLER.REFUSAL_RECORD_DIR_ASSIGNMENT + word))
                self.assertFalse(INSTALLER.managed_body_matches(self.body(word), scratch))

    def test_refuses_any_other_difference(self) -> None:
        scratch = self.body(b"''")
        directory = self.directory(b"/home/dev/workspace")
        line = INSTALLER.REFUSAL_RECORD_DIR_ASSIGNMENT + directory + b"\n"
        for case, body in (
            ("another line differs too", self.body(directory, b"exit 1\n")),
            ("a line is added", self.body(directory, b"exit 0\ntouch pwned\n")),
            ("the final newline is dropped", self.body(directory, b"exit 0")),
            ("the line is indented", scratch.replace(INSTALLER.REFUSAL_RECORD_DIR_ASSIGNMENT + b"''\n", b"  " + line)),
            ("the line is repeated", scratch.replace(INSTALLER.REFUSAL_RECORD_DIR_ASSIGNMENT + b"''\n", line + line)),
            ("the line is dropped", scratch.replace(INSTALLER.REFUSAL_RECORD_DIR_ASSIGNMENT + b"''\n", b"")),
            ("another assignment differs", scratch.replace(b"/nix/store/0123-repro", b"/nix/store/4567-repro")),
        ):
            with self.subTest(case=case):
                self.assertNotEqual(body, scratch, "control")
                self.assertFalse(INSTALLER.managed_body_matches(body, scratch))

    def test_without_a_single_refusal_line_only_identical_bodies_match(self) -> None:
        once = INSTALLER.REFUSAL_RECORD_DIR_ASSIGNMENT + b"''\n"
        named = INSTALLER.REFUSAL_RECORD_DIR_ASSIGNMENT + self.directory(b"/home/dev/workspace") + b"\n"
        # An engine from before the line: its bodies match only themselves.
        without = self.body(b"''").replace(once, b"")
        self.assertTrue(INSTALLER.managed_body_matches(without, without))
        self.assertFalse(INSTALLER.managed_body_matches(self.body(b"''").replace(once, named), without))
        # A body with the line twice: which one names the directory is unclear.
        twice = self.body(b"''").replace(once, once + once)
        changed = self.body(b"''").replace(once, named + once)
        self.assertEqual(len(changed.split(b"\n")), len(twice.split(b"\n")), "control")
        self.assertFalse(INSTALLER.managed_body_matches(changed, twice))

    def test_reads_the_value_repro_wrote(self) -> None:
        for word, value in (
            (b"''", b""),
            (self.directory(b"/w"), self.directory(b"/w")),
            (b"'" + self.directory(b"/a b") + b"'", self.directory(b"/a b")),
            (b"'" + self.directory(b"/o'\"'\"'b") + b"'", self.directory(b"/o'b")),
        ):
            with self.subTest(word=word):
                self.assertEqual(INSTALLER.refusal_record_dir_value(INSTALLER.REFUSAL_RECORD_DIR_ASSIGNMENT + word), value)
                self.assertEqual(INSTALLER.repro_shell_word(value), word)
        self.assertIsNone(INSTALLER.refusal_record_dir_value(b"REPRO_REFUSAL_RECORD_NAME=x"))


# A dispatcher for the cases that run without a Repro engine. The dev-shell
# entry recognises one by INSTALLER.DISPATCHER_HEADER; the engine cases use the
# engine's own.
STAND_IN_DISPATCHER = INSTALLER.DISPATCHER_HEADER + b"# stand-in dispatcher, never run\nexit 0\n"
SHIM_EXECUTABLE = "/nix/store/0123456789abcdfghijklmnpqrsvwxyz-pre-commit-4.3.0/bin/pre-commit"
# A network-free config: a local system hook, so installation builds nothing.
SMOKE_CONFIG = "repos:\n- repo: local\n  hooks:\n  - id: smoke\n    name: smoke\n    entry: /bin/sh -c 'touch canonical-smoke-ran'\n    language: system\n    always_run: true\n    pass_filenames: false\n"
INSTALLED_LINE = "Canonical pinned commit and push hooks installed with preserved managed dispatchers"


def old_shim(executable: str, hooks: str, hook_type: str = "pre-commit") -> bytes:
    """The shim scripts/install-git-hooks.sh wrote, by its own statements.

    Its lines 76-82 at commit 80b8376, run by bash, as that script ran them:
    the body is bash's `printf %q` output, not a Python rendering of it.
    """
    script = (
        "marker='# git-hooks: generated by scripts/install-git-hooks.sh'\n"
        "printf '%s\\n' '#!/usr/bin/env bash' \"$marker\"\n"
        "printf 'exec %q hook-impl --config %q --hook-type %q --hook-dir %q -- \"$@\"\\n' "
        "\"$1\" .pre-commit-config.yaml \"$3\" \"$2\"\n"
    )
    return subprocess.run(
        ["bash", "-c", script, "old-shim", executable, hooks, hook_type],
        capture_output=True, check=True).stdout


class DevShellEntry(OwnedRepositoryFixture, unittest.TestCase):
    """`install-canonical-hooks.py --dev-shell`, which every dev-shell entry runs.

    It must write nothing when nothing needs changing, never act alongside
    another installation, and change only exactly known files, keeping each
    one it removes as a backup with the same bytes and mode. The cases without
    an engine use STAND_IN_DISPATCHER; the engine cases need a real Repro
    engine (REPROBUILD_REPRO, else `repro` on PATH) and fail without one.
    """

    def setUp(self) -> None:
        super().setUp()
        self.hooks = self.primary / ".git/hooks"
        # As the earlier script computed it: Git's absolute, symlink-resolved
        # path, which is also how the installer names the hooks it reports on.
        self.git_hooks = self.command("rev-parse", "--path-format=absolute", "--git-path", "hooks")
        self.named = Path(self.git_hooks)
        self.lock = self.primary / ".git" / INSTALLER.INSTALL_LOCK

    def engine(self) -> str:
        repro = os.environ.get("REPROBUILD_REPRO") or shutil.which("repro")
        if not repro:
            self.fail("missing declared matching engine")
        return repro

    def enter(
        self, repro: str | None = None, env: dict[str, str] | None = None, worktree: Path | None = None,
    ) -> subprocess.CompletedProcess:
        worktree = worktree or self.primary
        environment = {
            key: value for key, value in os.environ.items() if key not in ("CI", "REPROBUILD_REPRO")}
        environment["PYTHONDONTWRITEBYTECODE"] = "1"
        environment.update(env or {})
        return subprocess.run(
            [os.sys.executable, str(worktree / "tools/install-canonical-hooks.py"), "--dev-shell"]
            + (["--repro", repro] if repro else []),
            cwd=worktree, env=environment, capture_output=True, text=True)

    def plant(self, name: str, body: bytes, mode: int = 0o755) -> Path:
        path = self.hooks / name
        path.write_bytes(body)
        path.chmod(mode)
        return path

    def assert_file(self, path: Path, body: bytes, mode: int) -> None:
        self.assertFalse(path.is_symlink(), path)
        self.assertTrue(path.is_file(), path)
        self.assertEqual((path.read_bytes(), stat.S_IMODE(path.stat().st_mode)), (body, mode), path)

    def backup_of(self, prefix: str, body: bytes, mode: int) -> Path:
        return self.hooks / f"{prefix}{mode:04o}-{hashlib.sha256(body).hexdigest()}"

    def snapshot(self) -> dict[str, tuple]:
        """Every entry of both worktrees, Git metadata included, with inode and mtime."""
        state = {}
        for top in (self.primary, self.linked):
            for path in sorted(top.rglob("*")):
                metadata = path.lstat()
                if stat.S_ISLNK(metadata.st_mode):
                    content = os.readlink(path)
                elif stat.S_ISREG(metadata.st_mode):
                    content = hashlib.sha256(path.read_bytes()).hexdigest()
                else:
                    content = ""
                state[str(path)] = (stat.S_IFMT(metadata.st_mode), stat.S_IMODE(metadata.st_mode),
                                    metadata.st_ino, metadata.st_mtime_ns, content)
        return state

    def lines(self, result: subprocess.CompletedProcess) -> list[str]:
        self.assertNotIn("Traceback", result.stdout + result.stderr)
        return (result.stdout + result.stderr).splitlines()

    def assert_managed_body(self, path: Path, body: bytes) -> None:
        """path holds body, one of selected_managed_bodies, as the engine writes it here.

        Outside a workspace that is the very same bytes; see DevShellEntryInsideWorkspace.
        """
        self.assert_file(path, body, 0o755)

    def assert_installed(self, repro: str) -> None:
        bodies = INSTALLER.selected_managed_bodies(Path(repro), self.git)
        prek = INSTALLER.selected_tool("prek")
        for name, body in bodies.items():
            self.assert_managed_body(self.hooks / name, body)
        for kind in ("pre-commit", "pre-push"):
            bodies[kind + ".repro-local"] = INSTALLER.canonical_body(prek, kind)
            self.assert_file(self.hooks / (kind + ".repro-local"), bodies[kind + ".repro-local"], 0o755)
        names = {path.name for path in self.hooks.iterdir() if path.name.startswith(("pre-commit", "pre-push"))}
        self.assertEqual(names - {"pre-commit.sample", "pre-push.sample"}, set(bodies))

    # --- the pre-commit shim earlier dev shells installed ---------------------

    def test_old_shim_body_is_the_one_bash_printf_writes(self) -> None:
        # Control for the fixture: bash's %q puts a backslash before a space.
        self.assertEqual(
            old_shim(SHIM_EXECUTABLE, "/home/a developer/repo/.git/hooks"),
            b"#!/usr/bin/env bash\n# git-hooks: generated by scripts/install-git-hooks.sh\n"
            b"exec " + SHIM_EXECUTABLE.encode() + b" hook-impl --config .pre-commit-config.yaml"
            b" --hook-type pre-commit --hook-dir /home/a\\ developer/repo/.git/hooks -- \"$@\"\n")

    def test_old_shim_is_moved_to_a_backup_with_its_bytes_and_mode(self) -> None:
        shim = old_shim(SHIM_EXECUTABLE, self.git_hooks)
        for name, mode, dispatcher in (
            ("pre-commit", 0o755, False), ("pre-commit", 0o775, False), ("pre-commit.repro-local", 0o755, True),
        ):
            with self.subTest(name=name, mode=oct(mode)):
                if dispatcher:
                    self.plant("pre-commit", STAND_IN_DISPATCHER)
                self.plant(name, shim, mode)
                backup = self.backup_of(INSTALLER.OLD_SHIM_BACKUP, shim, mode)
                before = self.inventory()
                result = self.enter()
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                output = self.lines(result)
                self.assertIn(
                    f"git-hooks: moved {self.named / name}, the pre-commit shim earlier dev shells "
                    f"installed, which would fail every commit, to {backup.name}.", output)
                self.assertIn("no Repro engine", output[-1])
                self.assertFalse(os.path.lexists(self.hooks / name))
                self.assert_file(backup, shim, mode)
                expected = dict(before)
                moved = expected.pop(str((self.hooks / name).relative_to(self.primary)))
                expected[str(backup.relative_to(self.primary))] = moved
                expected.setdefault(str(self.lock.relative_to(self.primary)),
                                    ("file", 0o644, hashlib.sha256(b"").hexdigest()))
                self.assertEqual(self.inventory(), expected)
                if dispatcher:
                    # The dispatcher in the slot is not the shim and stays.
                    self.assert_file(self.hooks / "pre-commit", STAND_IN_DISPATCHER, 0o755)
                    (self.hooks / "pre-commit").unlink()
                backup.unlink()

    def test_identical_backup_present_removes_the_shim(self) -> None:
        shim = old_shim(SHIM_EXECUTABLE, self.git_hooks)
        backup = self.backup_of(INSTALLER.OLD_SHIM_BACKUP, shim, 0o755)
        backup.write_bytes(shim)
        backup.chmod(0o755)
        self.plant("pre-commit", shim)
        result = self.enter()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn(f"{backup.name} already holds it.", result.stdout)
        self.assertFalse(os.path.lexists(self.hooks / "pre-commit"))
        self.assert_file(backup, shim, 0o755)

    def test_backup_name_held_by_a_different_file_changes_nothing(self) -> None:
        shim = old_shim(SHIM_EXECUTABLE, self.git_hooks)
        backup = self.backup_of(INSTALLER.OLD_SHIM_BACKUP, shim, 0o755)
        backup.write_bytes(b"#!/bin/sh\n# something else under that name\n")
        backup.chmod(0o755)
        self.plant("pre-commit", shim)
        self.lock.touch()
        before = self.inventory()
        result = self.enter()
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        output = self.lines(result)
        self.assertEqual(len(output), 1, output)
        self.assertIn("already holds a different file", output[0])
        self.assertEqual(self.inventory(), before)

    def test_shim_lookalikes_are_left_byte_and_mode_identical(self) -> None:
        shim = old_shim(SHIM_EXECUTABLE, self.git_hooks)
        first, marker, command, _ = shim.split(b"\n")
        target = self.base / "shim-elsewhere"
        target.write_bytes(shim)
        target.chmod(0o755)
        cases = {
            "no marker": b"\n".join((first, b"# my own hook", command, b"")),
            "marker plus a line": shim + b"echo one more line\n",
            "marker inside a line": b"\n".join((first, b"# copied: " + marker, command, b"")),
            "no final newline": shim[:-1],
            "mode 0644": shim,
            "mode 0700": shim,
            "another hook directory": old_shim(SHIM_EXECUTABLE, str(self.base / "other-hooks")),
            "relative executable": old_shim("pre-commit", self.git_hooks),
            "not bin/pre-commit": old_shim("/nix/store/x-pre-commit-4.3.0/bin/prek", self.git_hooks),
            "pre-push hook type": old_shim(SHIM_EXECUTABLE, self.git_hooks, "pre-push"),
            "control-character quoting": old_shim(SHIM_EXECUTABLE, self.git_hooks + "\t"),
            "symlink to the shim": None,
        }
        for case, body in cases.items():
            for name in OLD_SHIM_NAMES:
                with self.subTest(case=case, name=name):
                    path = self.hooks / name
                    if body is None:
                        path.symlink_to(target)
                    else:
                        self.plant(name, body, {"mode 0644": 0o644, "mode 0700": 0o700}.get(case, 0o755))
                    before = self.inventory()
                    result = self.enter()
                    self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                    self.assertNotIn("shim", result.stdout)
                    after = self.inventory()
                    after.pop(str(self.lock.relative_to(self.primary)), None)
                    self.assertEqual(after, before)
                    self.assert_file(target, shim, 0o755)
                    path.unlink()

    def test_redirected_or_shared_hooks_are_left_alone(self) -> None:
        external = self.base / "shared-hooks"
        external.mkdir()
        external_shim = old_shim(SHIM_EXECUTABLE, str(external.resolve()))
        (external / "pre-commit").write_bytes(external_shim)
        (external / "pre-commit").chmod(0o755)
        tracked = self.primary / ".githooks"
        tracked.mkdir()
        tracked_shim = old_shim(SHIM_EXECUTABLE, str(tracked.resolve()))
        (tracked / "pre-commit").write_bytes(tracked_shim)
        (tracked / "pre-commit").chmod(0o755)
        own_shim = old_shim(SHIM_EXECUTABLE, self.git_hooks)
        self.plant("pre-commit", own_shim)
        global_config = self.base / "global-gitconfig"
        subprocess.run(
            [self.git, "config", "--file", str(global_config), "core.hooksPath", str(external)], check=True)
        for case in (
            "global core.hooksPath", "local core.hooksPath outside", "tracked in-repo core.hooksPath",
            "symlinked hooks directory",
        ):
            with self.subTest(case=case):
                env = None
                if case == "global core.hooksPath":
                    env = {"GIT_CONFIG_GLOBAL": str(global_config)}
                elif case == "local core.hooksPath outside":
                    self.command("config", "--local", "core.hooksPath", str(external))
                elif case == "tracked in-repo core.hooksPath":
                    self.command("config", "--local", "core.hooksPath", ".githooks")
                else:
                    self.hooks.rename(self.base / "hooks-aside")
                    self.hooks.symlink_to(external, target_is_directory=True)
                before = self.inventory()
                result = self.enter(env=env)
                self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                output = self.lines(result)
                self.assertEqual(len(output), 1, output)
                self.assertTrue(output[0].startswith("git-hooks: left the git hooks as they were: "), output)
                self.assertEqual(self.inventory(), before)
                self.assert_file(external / "pre-commit", external_shim, 0o755)
                self.assert_file(tracked / "pre-commit", tracked_shim, 0o755)
                if case == "symlinked hooks directory":
                    self.hooks.unlink()
                    (self.base / "hooks-aside").rename(self.hooks)
                elif case != "global core.hooksPath":
                    self.command("config", "--local", "--unset", "core.hooksPath")
                self.assert_file(self.hooks / "pre-commit", own_shim, 0o755)
        self.assertEqual(sorted(path.name for path in external.iterdir()), ["pre-commit"])

    def test_inherited_redirection_or_ci_changes_nothing(self) -> None:
        self.plant("pre-commit", old_shim(SHIM_EXECUTABLE, self.git_hooks))
        before = self.inventory()
        for env, named in (
            ({"CI": "true"}, "CI is set"),
            ({"GIT_DIR": str(self.primary / ".git")}, "GIT_DIR is set"),
            ({"GIT_WORK_TREE": str(self.primary)}, "GIT_WORK_TREE is set"),
            ({"GIT_COMMON_DIR": str(self.primary / ".git")}, "GIT_COMMON_DIR is set"),
            ({"GIT_CONFIG_PARAMETERS": "'core.hookspath'='/elsewhere'"}, "GIT_CONFIG_PARAMETERS is set"),
            # How a CI job's credential arrives (setup-nix).
            (
                {"GIT_CONFIG_COUNT": "1", "GIT_CONFIG_KEY_0": "http.extraheader", "GIT_CONFIG_VALUE_0": "x"},
                "GIT_CONFIG_COUNT, GIT_CONFIG_KEY_0, GIT_CONFIG_VALUE_0 are set",
            ),
        ):
            with self.subTest(env=sorted(env)):
                result = self.enter(env=env)
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                output = self.lines(result)
                self.assertEqual(len(output), 1, output)
                self.assertTrue(output[0].startswith("git-hooks: " + named + ", so the dev shell leaves"), output)
                self.assertEqual(self.inventory(), before)
        # Control: the same entry without them retires the shim.
        self.assertEqual(self.enter(env={"CI": "false"}).returncode, 0)
        self.assertFalse(os.path.lexists(self.hooks / "pre-commit"))

    # --- serialisation and repeated entries -----------------------------------

    def test_entry_while_another_holds_the_lock_changes_nothing(self) -> None:
        shim = old_shim(SHIM_EXECUTABLE, self.git_hooks)
        self.plant("pre-commit", shim)
        descriptor = os.open(self.lock, os.O_RDWR | os.O_CREAT, 0o644)
        try:
            fcntl.flock(descriptor, fcntl.LOCK_EX)
            before = self.snapshot()
            result = self.enter()
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            output = self.lines(result)
            self.assertEqual(output, [
                "git-hooks: another process is installing this repository's git hooks, "
                "so this shell left them to it."])
            self.assertEqual(self.snapshot(), before)
        finally:
            os.close(descriptor)
        result = self.enter()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertFalse(os.path.lexists(self.hooks / "pre-commit"))

    def test_second_entry_without_engine_writes_nothing(self) -> None:
        self.plant("pre-commit", old_shim(SHIM_EXECUTABLE, self.git_hooks))
        self.assertEqual(self.enter().returncode, 0)
        before = self.snapshot()
        result = self.enter()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(len(self.lines(result)), 1)
        self.assertIn("no Repro engine", result.stdout)
        self.assertEqual(self.snapshot(), before)

    def test_relative_hooks_path_is_repaired_before_the_shim_is_retired(self) -> None:
        self.command("config", "--local", "core.hooksPath", ".git/hooks")
        self.plant("pre-commit", old_shim(SHIM_EXECUTABLE, self.git_hooks))
        result = self.enter(worktree=self.linked)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        output = self.lines(result)
        self.assertTrue(output[0].startswith("git-hooks: set core.hooksPath to "), output)
        self.assertTrue(output[1].startswith("git-hooks: moved "), output)
        self.assertEqual(self.command("config", "--local", "--get", "core.hooksPath"), self.git_hooks)
        effective = subprocess.run(
            [self.git, "rev-parse", "--path-format=absolute", "--git-path", "hooks"],
            cwd=self.linked, capture_output=True, text=True, check=True).stdout.strip()
        self.assertEqual(effective, self.git_hooks)
        self.assertFalse(os.path.lexists(self.hooks / "pre-commit"))

    # --- dispatchers moved aside to <hook>.legacy -----------------------------

    def test_dispatchers_prek_install_moved_aside_are_put_back(self) -> None:
        prek = INSTALLER.selected_tool("prek")
        for existing_local in (False, True):
            with self.subTest(existing_local=existing_local):
                for kind in ("pre-commit", "pre-push"):
                    self.plant(kind, STAND_IN_DISPATCHER)
                    if existing_local:
                        self.plant(kind + ".repro-local", INSTALLER.canonical_body(prek, kind))
                # The real displacement: prek moves each hook it finds aside.
                subprocess.run(
                    [prek, "install", "--hook-type", "pre-commit", "--hook-type", "pre-push"],
                    cwd=self.primary, check=True, capture_output=True)
                for kind in ("pre-commit", "pre-push"):
                    self.assert_file(self.hooks / (kind + ".legacy"), STAND_IN_DISPATCHER, 0o755)
                    self.assert_file(self.hooks / kind, INSTALLER.native_generated_body(prek, kind), 0o755)
                result = self.enter()
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                output = self.lines(result)
                for kind in ("pre-commit", "pre-push"):
                    native = INSTALLER.native_generated_body(prek, kind)
                    self.assertTrue(any(line.startswith(
                        f"git-hooks: put the Reprobuild dispatcher {self.named / (kind + '.legacy')} back in "
                        f"{self.named / kind}, chaining {self.named / (kind + '.repro-local')}") for line in output),
                        output)
                    self.assert_file(self.hooks / kind, STAND_IN_DISPATCHER, 0o755)
                    self.assertFalse(os.path.lexists(self.hooks / (kind + ".legacy")))
                    if existing_local:
                        self.assert_file(
                            self.hooks / (kind + ".repro-local"), INSTALLER.canonical_body(prek, kind), 0o755)
                        backup = self.backup_of(f"retired-{kind}-displacing-hook-", native, 0o755)
                        self.assert_file(backup, native, 0o755)
                        backup.unlink()
                    else:
                        self.assert_file(self.hooks / (kind + ".repro-local"), native, 0o755)
                    for suffix in ("", ".repro-local"):
                        (self.hooks / (kind + suffix)).unlink()

    def test_dispatcher_copy_in_legacy_is_moved_to_a_backup(self) -> None:
        self.plant("pre-push", STAND_IN_DISPATCHER)
        self.plant("pre-push.legacy", STAND_IN_DISPATCHER)
        result = self.enter()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        backup = self.backup_of("retired-pre-push.legacy-", STAND_IN_DISPATCHER, 0o755)
        self.assertIn(
            f"git-hooks: moved {self.named / 'pre-push.legacy'}, a dispatcher "
            f"{self.named / 'pre-push'} already holds, to {backup.name}.", self.lines(result))
        self.assert_file(backup, STAND_IN_DISPATCHER, 0o755)
        self.assert_file(self.hooks / "pre-push", STAND_IN_DISPATCHER, 0o755)
        self.assertFalse(os.path.lexists(self.hooks / "pre-push.legacy"))

    def test_strays_are_named_with_a_remedy_that_works(self) -> None:
        own = b"#!/bin/sh\necho a hook of my own\n"
        # (entry planted, slot planted behind it, the entry the remedy moves out)
        for name, slot, remedy in (
            ("pre-push.legacy", None, "pre-push.legacy"),
            ("pre-commit.orig", None, "pre-commit.orig"),
            # A dispatcher in .legacy behind a slot nothing here installs.
            ("pre-commit.legacy", own, "pre-commit"),
        ):
            with self.subTest(name=name):
                self.plant(name, own if slot is None else STAND_IN_DISPATCHER)
                if slot is not None:
                    self.plant("pre-commit", slot)
                self.lock.touch()
                before = self.inventory()
                result = self.enter()
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                output = self.lines(result)
                named = [line for line in output if line.startswith(f"git-hooks: {self.named / name} ")]
                self.assertEqual(len(named), 1, output)
                moved = "it" if remedy == name else str(self.named / remedy)
                self.assertIn(f"move {moved} out of {self.named}", named[0])
                self.assertEqual(self.inventory(), before)
                # The remedy as given: move it out of the hooks directory, and
                # put a displaced dispatcher back in its slot.
                (self.hooks / remedy).rename(self.base / ("kept-" + remedy))
                if slot is not None:
                    (self.hooks / name).rename(self.hooks / remedy)
                result = self.enter()
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertEqual([line for line in self.lines(result) if line.startswith("git-hooks: /")], [])
                if slot is not None:
                    (self.hooks / remedy).unlink()

    # --- with a Repro engine ---------------------------------------------------

    def use_smoke_config(self) -> None:
        for worktree in (self.primary, self.linked):
            (worktree / ".pre-commit-config.yaml").write_text(SMOKE_CONFIG)

    def test_entry_installs_once_and_a_second_entry_writes_nothing(self) -> None:
        repro = self.engine()
        self.use_smoke_config()
        result = self.enter(repro)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn(INSTALLED_LINE, result.stdout)
        self.assertNotIn("failed", result.stdout + result.stderr)
        self.assert_installed(repro)
        before = self.snapshot()
        result = self.enter(repro)
        self.assertEqual((result.returncode, result.stdout, result.stderr), (0, "", ""))
        self.assertEqual(self.snapshot(), before)
        # The installed hook runs the committed rules.
        self.command("add", ".pre-commit-config.yaml")
        hook = subprocess.run([str(self.hooks / "pre-commit")], cwd=self.primary, capture_output=True, text=True)
        self.assertEqual(hook.returncode, 0, hook.stdout + hook.stderr)
        self.assertTrue((self.primary / "canonical-smoke-ran").is_file())

    def test_simultaneous_entries_install_once_and_leave_dispatchers_in_place(self) -> None:
        repro = self.engine()
        self.use_smoke_config()

        def together() -> list[subprocess.CompletedProcess]:
            environment = {key: value for key, value in os.environ.items() if key != "CI"}
            environment["PYTHONDONTWRITEBYTECODE"] = "1"
            argv = [os.sys.executable, str(self.primary / "tools/install-canonical-hooks.py"), "--dev-shell",
                    "--repro", repro]
            entries = [subprocess.Popen(argv, cwd=self.primary, env=environment, text=True,
                                        stdout=subprocess.PIPE, stderr=subprocess.STDOUT) for _ in range(2)]
            return [subprocess.CompletedProcess(argv, entry.wait(), entry.stdout.read(), "") for entry in entries]

        for attempt in range(3):
            with self.subTest(attempt=attempt):
                for path in self.hooks.iterdir():
                    if path.name.startswith(("pre-commit", "pre-push")) and not path.name.endswith(".sample"):
                        path.unlink()
                results = together()
                for result in results:
                    self.assertEqual(result.returncode, 0, result.stdout)
                    self.assertNotIn("failed", result.stdout)
                    self.assertNotIn("Traceback", result.stdout)
                self.assertEqual(
                    sum(result.stdout.count(INSTALLED_LINE) for result in results), 1,
                    [result.stdout for result in results])
                self.assert_installed(repro)
        before = self.snapshot()
        for result in together():
            self.assertEqual((result.returncode, result.stdout), (0, ""))
        self.assertEqual(self.snapshot(), before)
        for kind in ("pre-commit", "pre-push"):
            self.assertTrue((self.hooks / kind).read_bytes().startswith(INSTALLER.DISPATCHER_HEADER))
            self.assertFalse(os.path.lexists(self.hooks / (kind + ".legacy")))

    def test_entry_retires_the_shim_then_installs(self) -> None:
        repro = self.engine()
        self.use_smoke_config()
        shim = old_shim(SHIM_EXECUTABLE, self.git_hooks)
        for name in OLD_SHIM_NAMES:
            with self.subTest(name=name):
                if name == "pre-commit.repro-local":
                    # The shim under the engine's own dispatchers.
                    subprocess.run(
                        [repro, "hooks", "ensure", "--vcs", str(self.primary)], check=True, capture_output=True)
                self.plant(name, shim)
                result = self.enter(repro)
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertIn("the pre-commit shim earlier dev shells installed", result.stdout)
                self.assertIn(INSTALLED_LINE, result.stdout)
                backup = self.backup_of(INSTALLER.OLD_SHIM_BACKUP, shim, 0o755)
                self.assert_file(backup, shim, 0o755)
                backup.unlink()
                self.assert_installed(repro)
                for path in self.hooks.iterdir():
                    if path.name.startswith(("pre-commit", "pre-push")) and not path.name.endswith(".sample"):
                        path.unlink()

    def test_plain_installation_waits_for_the_lock(self) -> None:
        repro = self.engine()
        environment = os.environ.copy()
        environment["PYTHONDONTWRITEBYTECODE"] = "1"
        descriptor = os.open(self.lock, os.O_RDWR | os.O_CREAT, 0o644)
        try:
            fcntl.flock(descriptor, fcntl.LOCK_EX)
            before = self.inventory()
            waiting = subprocess.Popen(
                [os.sys.executable, str(self.primary / "tools/install-canonical-hooks.py"),
                    "--bootstrap-managed", "--repro", repro],
                cwd=self.primary, env=environment, text=True, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
            with self.assertRaises(subprocess.TimeoutExpired):
                waiting.wait(timeout=3)
            self.assertEqual(self.inventory(), before)
        finally:
            os.close(descriptor)
        self.assertEqual(waiting.wait(timeout=300), 0, waiting.stdout.read())
        self.assertTrue((self.hooks / "pre-push").read_bytes().startswith(INSTALLER.DISPATCHER_HEADER))


OLD_SHIM_NAMES = INSTALLER.OLD_SHIM_SLOTS


class DevShellEntryUnderSymlinkedSpacedRoot(DevShellEntry):
    """Rerun every dev-shell case with a space in the path, through a symlink.

    The shim's hook directory is then quoted by `printf %q`, and the paths the
    caller and Git name differ as they do under macOS's /var.
    """

    def fixture_base(self, temporary: Path) -> Path:
        real = temporary / "real root"
        real.mkdir()
        alias = temporary / "symlinked root"
        alias.symlink_to(real, target_is_directory=True)
        self.assertTrue(alias.is_symlink())
        return alias


class DevShellEntryInsideWorkspace(DevShellEntry):
    """Rerun every dev-shell case with the fixtures inside a Reprobuild workspace.

    The fixtures commit no repro.lock, so they are no workspace of their own;
    here they lie in a directory holding `.repro/workspace-state.toml`, the
    state file of an initialized workspace, as a developer's checkout lies in
    theirs. The engine then bakes a directory of that workspace into every
    managed body it writes into them (INSTALLER.REFUSAL_RECORD_DIR_ASSIGNMENT),
    so those bodies differ from the ones the installer generates in its scratch
    repository, outside the workspace, in that one line. The installer used to
    refuse them, and every entry, with "unknown or modified managed hook
    template". The engine cases also check that each managed body names this
    workspace, so that they test the bodies a workspace gets.
    """

    def setUp(self) -> None:
        # The engine's own way to name a workspace would name another one.
        configured = os.environ.pop("REPRO_WORKSPACE_CONFIG", None)
        if configured is not None:
            self.addCleanup(os.environ.__setitem__, "REPRO_WORKSPACE_CONFIG", configured)
        super().setUp()

    def fixture_base(self, temporary: Path) -> Path:
        self.workspace = temporary / "workspace"
        (self.workspace / ".repro").mkdir(parents=True)
        (self.workspace / ".repro/workspace-state.toml").write_text("# a scratch Reprobuild workspace\n")
        return self.workspace

    def assert_managed_body(self, path: Path, body: bytes) -> None:
        self.assertFalse(path.is_symlink(), path)
        self.assertTrue(path.is_file(), path)
        self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o755, path)
        found = path.read_bytes()
        self.assertTrue(INSTALLER.managed_body_matches(found, body), path)
        if path.name.endswith(".repro-managed"):
            lines = [line for line in found.split(b"\n") if line.startswith(INSTALLER.REFUSAL_RECORD_DIR_ASSIGNMENT)]
            value = INSTALLER.refusal_record_dir_value(lines[0]) if len(lines) == 1 else None
            refusals = self.workspace / ".repro/build/reports/managed-hook-refusals"
            self.assertTrue(
                value and os.path.dirname(os.path.realpath(os.fsdecode(value))) == os.path.realpath(refusals),
                f"control: {path} names no directory of the workspace {self.workspace}, so this case does not "
                f"test the bodies a workspace gets: {lines}")

    def test_plain_passes_install_and_reinstall(self) -> None:
        # Both passes run directly, twice: the second bootstrap finds the
        # bodies the engine wrote here and must accept them.
        repro = self.engine()
        self.use_smoke_config()
        environment = os.environ.copy()
        environment["PYTHONDONTWRITEBYTECODE"] = "1"
        command = [os.sys.executable, str(self.primary / "tools/install-canonical-hooks.py"), "--repro", repro]
        for args in (["--bootstrap-managed"], [], ["--bootstrap-managed"], []):
            with self.subTest(args=args):
                result = subprocess.run(command + args, cwd=self.primary, env=environment, capture_output=True,
                                        text=True, check=False)
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assert_installed(repro)


class PortableConfigNativePython(unittest.TestCase):
    """The committed config asks Prek for the native Python, never a download.

    Prek 0.2.17 reads `language_version: system` as a request only an
    installed interpreter can satisfy, one that disallows downloads
    (src/languages/version.rs at the v0.2.17 tag). When no native interpreter
    can build a hook environment it then fails, before the retry with a
    managed CPython download that every other request, the default included,
    goes on to make (src/languages/python/python.rs). The dev shell's python3
    is the interpreter the hooks are qualified with, and a downloaded
    generic-linux CPython does not run on NixOS, so the request belongs in
    the committed config itself.
    """

    def prek_environment(self, base: Path, path: str) -> dict[str, str]:
        """This environment, with Prek, uv and XDG stores that are new directories under base.

        Git, uv, Prek and Python settings are dropped, and every proxy
        variable names a closed local port, so a download can neither succeed
        nor reach the network.
        """
        env = {
            key: value for key, value in os.environ.items()
            if not key.startswith(("GIT_", "UV_", "PREK_", "PYTHON", "VIRTUAL_ENV", "CONDA_"))
            and key.lower() not in ("http_proxy", "https_proxy", "all_proxy", "no_proxy")
        }
        for name in (
            "HOME", "PREK_HOME", "UV_CACHE_DIR", "UV_PYTHON_INSTALL_DIR",
            "XDG_DATA_HOME", "XDG_CACHE_HOME", "XDG_CONFIG_HOME",
        ):
            store = base / name.lower()
            store.mkdir()
            env[name] = str(store)
        closed = "http://127.0.0.1:9"
        env.update(
            PATH=path, GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull,
            HTTP_PROXY=closed, HTTPS_PROXY=closed, ALL_PROXY=closed)
        return env

    def validate(self, text: str) -> subprocess.CompletedProcess:
        """Genuine `prek validate-config` on a private copy of text."""
        prek = shutil.which("prek")
        if prek is None:
            self.fail("missing declared native tools: ['prek']")
        temporary = tempfile.TemporaryDirectory(prefix="circom-validate-config-")
        self.addCleanup(temporary.cleanup)
        base = Path(temporary.name)
        config = base / ".pre-commit-config.yaml"
        config.write_text(text)
        return subprocess.run(
            [prek, "validate-config", str(config)], cwd=base,
            env=self.prek_environment(base, os.environ.get("PATH", os.defpath)),
            capture_output=True, text=True, timeout=120)

    def test_committed_config_requests_system_python(self) -> None:
        text = CONFIG.read_text()
        # Prek itself loads the committed file. The line reader below would
        # also accept shapes Prek refuses (see the next test), so it only
        # reads a file Prek has accepted.
        validation = self.validate(text)
        self.assertEqual(validation.returncode, 0, validation.stdout + validation.stderr)
        request = top_level_block_mapping(text, "default_language_version")
        self.assertIsNotNone(
            request, "the committed config has no top-level default_language_version")
        self.assertEqual(
            request.get("python"), "system",
            f"default_language_version is {request}, not python: system")
        # No committed hook asks for another interpreter of its own, which
        # would take precedence over the request.
        self.assertEqual(
            re.findall(r"(?m)^[ \t]+(?:-[ \t]+)?[\"']?language_version[\"']?[ \t]*:.*$", text), [])
        # Mutation arm: the committed text with that key deleted reads as no
        # request at all, so the assertions above cannot pass vacuously.
        deleted = REQUEST_BLOCK.sub("", text)
        self.assertNotEqual(deleted, text)
        self.assertIsNone(top_level_block_mapping(deleted, "default_language_version"))
        # Control: another request is read as itself, comment and quotes aside.
        self.assertEqual(
            top_level_block_mapping(
                "default_language_version:\n  python: 'python3.12'  # pinned\n",
                "default_language_version"),
            {"python": "python3.12"})

    def test_prek_refuses_request_shapes_the_line_reader_accepts(self) -> None:
        # Why the test above runs validate-config first: the line reader
        # reads each of these as the request, and Prek loads none of them.
        request = "default_language_version:\n  python: system\n"
        for name, text in {
            "tab-indented": request.replace("  ", "\t") + "repos: []\n",
            "in a second document": "repos: []\n---\n" + request,
            "followed by a quoted copy of the key":
                request + "'default_language_version':\n  python: python3\nrepos: []\n",
        }.items():
            with self.subTest(name):
                self.assertEqual(
                    top_level_block_mapping(text, "default_language_version"), {"python": "system"})
                result = self.validate(text)
                self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        # Control: the same request in one well-formed document is accepted.
        result = self.validate(request + "repos: []\n")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def test_request_reader_refuses_shapes_it_does_not_read(self) -> None:
        for name, text in {
            "inline mapping": "default_language_version: {python: system}\n",
            "nested block": "default_language_version:\n  python:\n    version: system\n",
            "repeated name": "default_language_version:\n  python: system\n  python: python3\n",
            "key twice":
                "default_language_version:\n  python: system\nrepos: []\n"
                "default_language_version:\n  python: python3\n",
            "deeper entry": "default_language_version:\n  python: system\n    node: system\n",
            "shallower entry": "default_language_version:\n    python: system\n  node: system\n",
            "list item": "default_language_version:\n  - python: system\n",
            "entry without a colon": "default_language_version:\n  python system\n",
        }.items():
            with self.subTest(name), self.assertRaises(ValueError):
                top_level_block_mapping(text, "default_language_version")

    def install_probe_hook(
        self, native_python: str | None, request: bool = True,
    ) -> tuple[subprocess.CompletedProcess, Path, Path]:
        """Run genuine `prek install --install-hooks` under the committed request.

        The private repository's config is the committed config's text up to
        its top-level `repos:` key, so Prek itself reads the committed
        `default_language_version`, followed by one local `language: python`
        hook. With request False the request block is deleted from that text.
        PATH holds only git, prek and uv, plus native_python as python3 when
        given, and the stores and proxies are prek_environment's. Returns
        Prek's result, its store and the PATH directory.
        """
        tools = {name: shutil.which(name) for name in ("git", "prek", "uv")}
        missing = sorted(name for name, path in tools.items() if path is None)
        if missing:
            self.fail(f"missing declared native tools: {missing}")
        temporary = tempfile.TemporaryDirectory(prefix="circom-native-python-")
        self.addCleanup(temporary.cleanup)
        base = Path(temporary.name)
        bindir = base / "bin"
        bindir.mkdir()
        for name, path in tools.items():
            (bindir / name).symlink_to(path)
        if native_python is not None:
            (bindir / "python3").symlink_to(native_python)
        else:
            for name in ("python3", "python"):
                self.assertIsNone(
                    shutil.which(name, path=str(bindir)), f"control: {name} is on the private PATH")
        committed = CONFIG.read_text()
        repos = re.search(r"(?m)^repos:[ \t]*(?:#.*)?$", committed)
        self.assertIsNotNone(repos, "the committed config has no top-level repos key")
        header = committed[:repos.start()]
        if not request:
            header = REQUEST_BLOCK.sub("", header)
        # The private config carries exactly the request under test.
        self.assertEqual(
            top_level_block_mapping(header, "default_language_version"),
            {"python": "system"} if request else None)
        config = header + (
            "repos:\n"
            "  - repo: local\n"
            "    hooks:\n"
            "      - id: native-python-request\n"
            "        name: native python request\n"
            "        entry: python -c pass\n"
            "        language: python\n"
        )
        env = self.prek_environment(base, str(bindir))
        repo = base / "repo"
        subprocess.run([tools["git"], "init", "--quiet", str(repo)], env=env, check=True)
        (repo / ".pre-commit-config.yaml").write_text(config)
        result = subprocess.run([tools["prek"], "install", "--install-hooks"], cwd=repo, env=env,
                                capture_output=True, text=True, timeout=300)
        return result, Path(env["PREK_HOME"]), bindir

    def test_prek_refuses_managed_python_without_native_python(self) -> None:
        result, store, _ = self.install_probe_hook(None)
        output = result.stdout + result.stderr
        self.assertNotEqual(result.returncode, 0, output)
        self.assertIn(NATIVE_ONLY_REFUSAL, output)
        # Refused before any download was tried: Prek made no interpreter
        # store and its own log records no managed retry.
        self.assertFalse(
            (store / "tools/python").exists(),
            sorted(str(path) for path in (store / "tools").rglob("*")))
        log = store / "prek.log"
        self.assertTrue(log.is_file(), sorted(str(path) for path in store.rglob("*")))
        self.assertNotIn(MANAGED_PYTHON_RETRY, log.read_text())

    def test_prek_retries_with_managed_python_without_the_request(self) -> None:
        # Negative arm for the refusal above: the same header with the request
        # deleted. Prek then goes on to a managed CPython download, which the
        # closed proxy fails, instead of refusing.
        result, store, _ = self.install_probe_hook(None, request=False)
        output = result.stdout + result.stderr
        self.assertNotEqual(result.returncode, 0, output)
        self.assertNotIn(NATIVE_ONLY_REFUSAL, output)
        log = store / "prek.log"
        self.assertTrue(log.is_file(), sorted(str(path) for path in store.rglob("*")))
        self.assertIn(MANAGED_PYTHON_RETRY, log.read_text())
        self.assertTrue((store / "tools/python").is_dir())

    def test_prek_builds_hook_environment_on_native_python(self) -> None:
        # Positive control for the refusal above: the same request, with the
        # dev shell's python3 on PATH, installs without any download.
        native = shutil.which("python3")
        if native is None:
            self.fail("missing declared native python3")
        result, store, bindir = self.install_probe_hook(native)
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertFalse((store / "tools/python").exists())
        environments = sorted(store.glob("hooks/python-*/pyvenv.cfg"))
        self.assertEqual(len(environments), 1, environments)
        settings = dict(line.split(" = ", 1) for line in environments[0].read_text().splitlines()
                        if " = " in line)
        version = subprocess.run(
            [native, "-c", "import platform; print(platform.python_version())"],
            capture_output=True, text=True, check=True).stdout.strip()
        self.assertEqual((settings.get("home"), settings.get("version_info")), (str(bindir), version))

if __name__ == "__main__":
    unittest.main()
