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

PortableConfigNativePython checks the committed config's interpreter request:
its source shape, and real Prek installing a hook environment under it in a
private repository, with and without a native Python on PATH.
"""
from __future__ import annotations
import importlib.util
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


class CommonHooksOwnership(unittest.TestCase):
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

    def test_committed_config_requests_system_python(self) -> None:
        text = CONFIG.read_text()
        request = top_level_block_mapping(text, "default_language_version")
        self.assertIsNotNone(
            request, "the committed config has no top-level default_language_version")
        self.assertEqual(
            request.get("python"), "system",
            f"default_language_version is {request}, not python: system")
        # Mutation arm: the committed text with that key deleted reads as no
        # request at all, so the assertions above cannot pass vacuously.
        deleted = re.sub(r"(?m)^default_language_version:.*\n(?:(?:[ \t]+.*)?\n)*", "", text)
        self.assertNotEqual(deleted, text)
        self.assertIsNone(top_level_block_mapping(deleted, "default_language_version"))
        # Control: another request is read as itself, comment and quotes aside.
        self.assertEqual(
            top_level_block_mapping(
                "default_language_version:\n  python: 'python3.12'  # pinned\n",
                "default_language_version"),
            {"python": "python3.12"})

    def install_probe_hook(self, native_python: str | None) -> tuple[subprocess.CompletedProcess, Path, Path]:
        """Run genuine `prek install --install-hooks` under the committed request.

        The private repository's config is the committed config's text up to
        its top-level `repos:` key, so Prek itself reads the committed
        `default_language_version`, followed by one local `language: python`
        hook. PATH holds only git, prek and uv, plus native_python as python3
        when given. The Prek, uv and XDG stores start empty, and every proxy
        variable names a closed local port, so a download can neither succeed
        nor reach the network. Returns Prek's result, its store and the PATH
        directory.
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
        config = committed[:repos.start()] + (
            "repos:\n"
            "  - repo: local\n"
            "    hooks:\n"
            "      - id: native-python-request\n"
            "        name: native python request\n"
            "        entry: python -c pass\n"
            "        language: python\n"
        )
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
            PATH=str(bindir), GIT_CONFIG_NOSYSTEM="1", GIT_CONFIG_GLOBAL=os.devnull,
            HTTP_PROXY=closed, HTTPS_PROXY=closed, ALL_PROXY=closed)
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
        self.assertNotIn(MANAGED_PYTHON_RETRY, log.read_text() if log.is_file() else "")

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
