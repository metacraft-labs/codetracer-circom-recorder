{
  description = "CodeTracer Circom Recorder";

  inputs = {
    mcl-blockchain.url = "github:metacraft-labs/nix-blockchain-development";
    circom-bus-source = {
      url = "github:metacraft-labs/circom/4a6c82e8fdeb18523cad60f816f578bcb8629878";
      flake = false;
    };
    nixpkgs.follows = "mcl-blockchain/nixpkgs";
    flake-utils.follows = "mcl-blockchain/flake-utils";
    git-hooks = {
      url = "github:cachix/git-hooks.nix";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    {
      self,
      nixpkgs,
      flake-utils,
      mcl-blockchain,
      circom-bus-source,
      git-hooks,
      ...
    }:
    flake-utils.lib.eachDefaultSystem (
      system:
      let
        pkgs = import nixpkgs { inherit system; };
        # The flake's hook set, run by `nix flake check` and CI's shared lint
        # workflow. The commit-time hook runs the committed
        # .pre-commit-config.yaml instead (installGitHooks below).
        preCommit = git-hooks.lib.${system}.run {
          src = ./.;
          hooks = {
            check-added-large-files.enable = true;
            check-merge-conflicts.enable = true;
            # `just lint` (cargo fmt + clippy) is not a hook yet: clippy needs
            # the ../codetracer-trace-format sibling, which repro.lock does not
            # pin, so a CI hook run could not resolve it.
          };
        };
        busCompiler = import ./tools/circom-bus-sdk/package.nix {
          inherit pkgs;
          source = circom-bus-source;
          rustPlatform = mcl-blockchain.legacyPackages.${system}.rustPlatformStable;
          craneLib = mcl-blockchain.legacyPackages.${system}.craneLib-fenix-stable;
        };
        # The git hooks run the committed `.pre-commit-config.yaml` with the
        # flake's prek: the flake provides the tools, the committed config
        # provides the rules. They are installed as `just install-hooks`
        # installs them (tools/install-canonical-hooks.py): prek's own
        # pre-commit and pre-push hooks, chained under the Reprobuild
        # dispatchers of the Repro engine REPROBUILD_REPRO names, else of the
        # `repro` on PATH. pre-commit cannot run that config: it requests the
        # system Python (see the config's header).
        #
        # The hooks never stop the shell from starting. Without an engine
        # nothing is written; when the installer refuses, the shell says so
        # and starts anyway. `_own_repo_root` is set by `ownRepoOnly`.
        installGitHooks = ''
          _ct_repro="''${REPROBUILD_REPRO:-$(command -v repro || true)}"
          if [ -z "$_ct_repro" ]; then
            echo "git-hooks: no Repro engine (REPROBUILD_REPRO, or repro on PATH), so no git hooks were installed; install them with 'just install-hooks /path/to/repro'." >&2
          elif ! (
            cd "$_own_repo_root" &&
              ${pkgs.python3}/bin/python3 tools/install-canonical-hooks.py --repro "$_ct_repro" --bootstrap-managed &&
              ${pkgs.python3}/bin/python3 tools/install-canonical-hooks.py --repro "$_ct_repro"
          ); then
            echo "git-hooks: installing the git hooks failed (see above); fix that, then re-enter the shell or run 'just install-hooks $_ct_repro'." >&2
          fi
          unset _ct_repro
        '';
        # The hooks are installed into
        # `git rev-parse --show-toplevel` of the directory the shell is entered
        # from, so `nix develop /path/to/this-repo` run inside another checkout
        # would plant this repository's hooks there. `ownRepoOnly` runs a snippet
        # only when that toplevel is this repository, recognised by a `flake.nix`
        # identical to the one this shell was evaluated from; anything it cannot
        # establish counts as another repository, so it fails safe.
        # tests/test_dev_shell_writes_nothing_elsewhere.sh
        ownRepoOnly = script: ''
          _own_repo_root="$(${pkgs.git}/bin/git rev-parse --show-toplevel 2>/dev/null || true)"
          if [ -n "$_own_repo_root" ] && [ -f "$_own_repo_root/flake.nix" ] \
            && [ "$(${pkgs.coreutils}/bin/sha256sum "$_own_repo_root/flake.nix" | ${pkgs.coreutils}/bin/cut -d' ' -f1)" \
              = "${builtins.hashFile "sha256" ./flake.nix}" ]; then
          ${script}
          # A clone where git-hooks.nix's own installer once ran keeps its RELATIVE
          # core.hooksPath `.git/hooks`, in the config every worktree shares. A linked
          # worktree cannot resolve it (there `.git` is a file), so git silently runs
          # no hooks there. Point it at the common hooks directory instead.
          if [ "$(${pkgs.git}/bin/git config --local --get core.hooksPath 2>/dev/null)" = .git/hooks ]; then
            ${pkgs.git}/bin/git config --local core.hooksPath "$(${pkgs.git}/bin/git rev-parse --path-format=absolute --git-common-dir)/hooks"
          fi
          # `pre-commit install` (and git-hooks.nix's installer, where it once ran)
          # moves each Reprobuild hook dispatcher aside to `<hook>.legacy` and puts
          # its shim in the slot, so the managed hook (for pre-push, the publication
          # gate) runs only by accident. Put the dispatcher back and chain the shim as
          # `<hook>.repro-local`, which the dispatcher runs: the layout
          # `repro hooks ensure --vcs` produces.
          _hooks="$(${pkgs.git}/bin/git rev-parse --path-format=absolute --git-path hooks 2>/dev/null || true)"
          for _legacy in "$_hooks"/*.legacy; do
            [ -f "$_legacy" ] && grep -q 'reprobuild hook dispatcher' "$_legacy" || continue
            _slot="''${_legacy%.legacy}"
            if [ -f "$_slot" ] && grep -q 'reprobuild hook dispatcher' "$_slot"; then
              rm -f "$_legacy"
            elif [ ! -e "$_slot" ] || grep -Eq '^# File generated by (pre-commit|prek)' "$_slot"; then
              if [ -f "$_slot.repro-local" ] && ! grep -Eq '^# File generated by (pre-commit|prek)' "$_slot.repro-local"; then
                echo "git-hooks: $_slot.repro-local is your own hook; run 'repro hooks ensure --vcs' to reconcile." >&2
                continue
              fi
              if [ -e "$_slot" ]; then mv -f "$_slot" "$_slot.repro-local"; fi
              mv -f "$_legacy" "$_slot"
            else
              echo "git-hooks: $_slot is not a pre-commit shim; run 'repro hooks ensure --vcs' to reconcile." >&2
            fi
          done
          unset _hooks _legacy _slot
          fi
          unset _own_repo_root
        '';
      in
      {
        packages.circom = mcl-blockchain.packages.${system}.circom;
        packages.circom-bus = busCompiler;
        devShells.default = pkgs.mkShell {
          inputsFrom = [ mcl-blockchain.devShells.${system}.circom-recorder ];
          packages = [
            pkgs.prek
            pkgs.uv
            # `just verify-package` is a Python script, and checks the
            # Homebrew formula with `ruby -c`. It fails rather than skips
            # when a tool is missing, so the shell provides both.
            pkgs.python3
            pkgs.ruby
            pkgs.editorconfig-checker
            pkgs.nixfmt-rfc-style
            pkgs.opentofu
            pkgs.nodePackages.prettier
            busCompiler # Published adapted 2.2.3; primary Circom 2.1.5 is unchanged.
            pkgs.zstd # required by libcodetracer_trace_writer (Nim FFI)
            # Declare the toolchain explicitly so CI's dev shell
            # mirrors local dev exactly.  Cached mcl-blockchain
            # devShells from Attic sometimes drop nim/nimble from
            # PATH on resolution; declaring them here keeps the
            # contract visible in flake.nix.
            pkgs.nim
            pkgs.nimble
            # `git` from nixpkgs, ahead of the host's. On macOS the host's
            # `/usr/bin/git` is an xcode-select trampoline that runs
            # `$DEVELOPER_DIR/usr/bin/xcrun`; in this shell DEVELOPER_DIR is the
            # nixpkgs apple-sdk, whose xcrun (xcbuild) prints "warning: unhandled
            # Platform key FamilyDisplayName" on every call. nimble reads git's
            # stderr together with its stdout, so with that git `nimble install` would
            # reject `git rev-parse HEAD` as "not a valid sha1 hash value".
            pkgs.git
            pkgs.just
            pkgs.capnproto
            pkgs.rustc
            pkgs.cargo
            pkgs.rustfmt
            pkgs.clippy
            pkgs.pkg-config
          ];

          # `cargo <subcommand>` looks for `cargo-<subcommand>` in
          # `$CARGO_HOME/bin` BEFORE it searches PATH. On any machine with
          # rustup — including the self-hosted macOS runner — that directory
          # holds rustup's proxies, so `cargo fmt` and `cargo clippy` run
          # rustup's `cargo-fmt` / `cargo-clippy` instead of the rustfmt and
          # clippy above, and fail with "'cargo-fmt' is not installed for the
          # toolchain".
          #
          # The shell therefore gets its own CARGO_HOME with an empty `bin/`,
          # so subcommand lookup falls through to PATH. `registry/` and `git/`
          # are symlinks to the real CARGO_HOME, and so are its config and
          # credentials when present: the download cache is shared, and only
          # the proxy directory is left behind.
          shellHook = ownRepoOnly installGitHooks + ''
            # prek's native fast path for the upstream pre-commit-hooks rounds file
            # sizes differently at the exact 1 MiB boundary; run the configured
            # upstream hooks themselves.
            export PREK_NO_FAST_PATH=1
            _ct_real_cargo_home="''${CARGO_HOME:-$HOME/.cargo}"
            _ct_cargo_home="''${XDG_CACHE_HOME:-$HOME/.cache}/codetracer-circom-recorder/cargo-home"
            if [ "$_ct_real_cargo_home" != "$_ct_cargo_home" ]; then
              mkdir -p "$_ct_cargo_home" \
                "$_ct_real_cargo_home/registry" "$_ct_real_cargo_home/git"
              # Re-pointed on every entry, so a changed CARGO_HOME is followed
              # rather than left sharing the previous one's cache. Only a link
              # is ever replaced; a real file placed here is left alone.
              for _ct_entry in registry git config.toml credentials.toml; do
                if [ -e "$_ct_real_cargo_home/$_ct_entry" ] &&
                  { [ -L "$_ct_cargo_home/$_ct_entry" ] ||
                    [ ! -e "$_ct_cargo_home/$_ct_entry" ]; }; then
                  ln -sfn "$_ct_real_cargo_home/$_ct_entry" "$_ct_cargo_home/$_ct_entry"
                fi
              done
              export CARGO_HOME="$_ct_cargo_home"
            fi
            unset _ct_real_cargo_home _ct_cargo_home _ct_entry
          '';
        };
      }
    );
}
