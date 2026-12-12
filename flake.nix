{
  description = "Nushell and its plugins, built from this repository";

  inputs = {
    nixpkgs.url = "github:nixos/nixpkgs/nixos-unstable";
    crane.url = "github:ipetkov/crane";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    inputs:
    let
      inherit (inputs.nixpkgs) lib;
      # systems = lib.systems.flakeExposed;
      systems = [
        "x86_64-linux"
        "aarch64-linux"
        "powerpc64le-linux"
        "aarch64-darwin"
        "riscv64-linux"
        "armv6l-linux"
        "armv7l-linux"
        "i686-linux"
        ## Broken in `nix flake check`
        # "x86_64-freebsd"
      ];

      # rust-overlay's `rust-bin` for a package set. Taken from its library
      # function and not from its overlay, so that `overlays.default` works on
      # its own and adds nothing but nushell to the consumer's `pkgs`.
      rustBin = inputs.rust-overlay.lib.mkRustBin { };

      # The toolchain pinned in rust-toolchain.toml, the one CI builds with.
      toolchain = pkgs: (rustBin pkgs).fromRustupToolchainFile ./rust-toolchain.toml;

      # nixpkgs' `rustPlatform` around a toolchain.
      rustPlatformFor =
        pkgs: rust:
        pkgs.makeRustPlatform {
          cargo = rust;
          rustc = rust;
        };

      # bindgen's setup hook for a toolchain; only clang-based stdenvs use it.
      bindgenHook = pkgs: rust: (rustPlatformFor pkgs rust).bindgenHook;

      # The commit this flake was fetched at, for `version` to show.
      commitHash = inputs.self.rev or inputs.self.dirtyRev or null;

      # The in-tree plugins and what each needs on top of ./scripts/nix.
      # `nushell` is the package that expression builds for `pkgs`.
      pluginArgs = pkgs: nushell: {
        formats = { };
        gstat.buildInputs = with pkgs; [
          openssl
          libgit2
        ];
        inc = { };
        polars = {
          buildInputs =
            with pkgs;
            [
              openssl
              aws-lc
            ]
            ++ nushell.buildInputs;
          checkFlags = [
            "--skip=dataframe::command::core::to_repr::test::test_examples"
          ];
        };
        query.buildInputs = with pkgs; [
          openssl
          curlMinimal
        ];
      };

      # `nushell` and `plugins` from ./scripts/nix, the `buildRustPackage`
      # expression. One derivation each, shaped like the ones in nixpkgs, so
      # `.override` and `.overrideAttrs` behave as they do there.
      rustPlatformBuild =
        pkgs:
        let
          rustPlatform = rustPlatformFor pkgs (toolchain pkgs);
          nushell = pkgs.callPackage ./scripts/nix {
            inherit rustPlatform;
            NU_COMMIT_HASH = if commitHash == null then "" else commitHash;
          };
        in
        {
          inherit nushell;
          plugins = lib.mapAttrs (
            name: args:
            pkgs.callPackage ./scripts/nix (
              {
                inherit rustPlatform;
                pname = "nu_plugin_${name}";
                extraCargo = ./crates + "/nu_plugin_${name}/Cargo.toml";
                buildAndTestSubdir = "crates/nu_plugin_${name}";
                nativeBuildInputs = [
                  pkgs.pkg-config
                ]
                ++ lib.optionals pkgs.stdenv.cc.isClang [ rustPlatform.bindgenHook ];
              }
              // args
            )
          ) (pluginArgs pkgs nushell);
        };

      # The whole result of ./scripts/nix/crane.nix for a package set: `nushell`,
      # `plugins` and `checks`. It takes `.override`: `nushellSrc` builds another
      # checkout with this expression, `craneLib` swaps the toolchain, `profile`
      # the cargo profile, and `sharedPluginDeps = false` gives every plugin a
      # dependency build of its own.
      craneFor =
        pkgs:
        pkgs.callPackage ./scripts/nix/crane.nix {
          # A function, so that crane picks the package set the toolchain has
          # to come from when `pkgs` is a cross-compiling one.
          craneLib = (inputs.crane.mkLib pkgs).overrideToolchain toolchain;
          bindgenHook = bindgenHook pkgs (toolchain pkgs);
          inherit commitHash;
        };

      # Replaces nixpkgs' nushell and its in-tree plugins with builds of this
      # source tree. Crane is the default since it is what a binary cache can
      # serve across commits: its dependency builds only change with Cargo.lock,
      # the toolchain or nixpkgs.
      overlay = final: previous: {
        nushellCrane = craneFor final;
        nushell = final.nushellCrane.nushell;
        nushellPlugins = previous.nushellPlugins // final.nushellCrane.plugins;
      };

      # The opt-in alternative to `overlay`: the same two attributes from
      # ./scripts/nix, for consumers who want packages shaped like nixpkgs'.
      rustPlatformOverlay =
        final: previous:
        let
          built = rustPlatformBuild final;
        in
        {
          inherit (built) nushell;
          nushellPlugins = previous.nushellPlugins // built.plugins;
        };

      forEachSupportedSystem =
        f:
        lib.genAttrs systems (
          system:
          f {
            pkgs = import inputs.nixpkgs {
              inherit system;
              overlays = [ overlay ];
            };
          }
        );
    in
    {
      overlays = {
        default = overlay;
        rustPlatform = rustPlatformOverlay;
      };

      packages = forEachSupportedSystem (
        { pkgs, ... }:
        let
          inherit (pkgs.nushellCrane) plugins;
          built = rustPlatformBuild pkgs;

          # nu and all the plugins in one profile entry. The plugins still have
          # to be registered with `plugin add`.
          full =
            nushell: plugins:
            pkgs.symlinkJoin {
              name = "nushell-full-${nushell.version}";
              paths = [ nushell ] ++ lib.attrValues plugins;
              passthru = nushell.passthru or { };
              meta = nushell.meta // {
                description = "Nushell with the plugins built from its workspace";
              };
            };
        in
        # Every plugin under its binary name, e.g. `nix run .#nu_plugin_polars`.
        lib.mapAttrs' (name: lib.nameValuePair "nu_plugin_${name}") plugins
        // {
          inherit (pkgs) nushell;
          default = pkgs.nushell;
          dev = (pkgs.nushellCrane.override { profile = "dev"; }).nushell;
          full = full pkgs.nushell plugins;

          # The same packages built with `buildRustPackage`.
          rustPlatform = built.nushell;
          rustPlatform-dev = built.nushell.override { buildType = "debug"; };
          rustPlatform-full = full built.nushell built.plugins;
        }
      );

      legacyPackages = forEachSupportedSystem (
        { pkgs, ... }:
        {
          # The plugins as a set, in the shape of nixpkgs' `nushellPlugins`.
          nushellPlugins = pkgs.nushellCrane.plugins;
          # `nushell` and `plugins` built with `buildRustPackage`, e.g.
          # `.#nushellRustPlatform.plugins.polars`.
          nushellRustPlatform = rustPlatformBuild pkgs;
        }
      );

      checks = forEachSupportedSystem (
        { pkgs, ... }:
        pkgs.nushellCrane.checks
        // {
          # Spell check over the whole tree, as CI's typos workflow does. The
          # crane checks see a filtered source without typos.toml or the docs.
          typos = pkgs.runCommand "nushell-typos" { nativeBuildInputs = [ pkgs.typos ]; } ''
            cd ${inputs.self}
            typos
            touch $out
          '';
          nixfmt = pkgs.runCommand "nushell-nixfmt" { nativeBuildInputs = [ pkgs.nixfmt ]; } ''
            find ${inputs.self} -name '*.nix' -exec nixfmt --check {} +
            touch $out
          '';
        }
      );

      formatter = forEachSupportedSystem ({ pkgs, ... }: pkgs.nixfmt-tree);

      devShells = forEachSupportedSystem (
        { pkgs, ... }:
        let
          # Libraries and build tools that nushell and its plugins link or run:
          # openssl and curl for the gstat, polars and query plugins, python for
          # the virtualenv tests, libx11 for the `system-clipboard` feature.
          # libgit2 and sqlite are the system copies the packages link, see
          # `linkSystemLibs`.
          nativeDeps =
            with pkgs;
            [
              curlMinimal
              libgit2
              openssl
              pkg-config
              sqlite
              zstd
            ]
            ++ lib.optionals stdenv.hostPlatform.isLinux [
              python3
              libx11
            ]
            ++ lib.optionals stdenv.hostPlatform.isDarwin [
              zlib
              nghttp2
            ];

          # Makes cargo link the system libgit2 and sqlite instead of building
          # the bundled ones, so a build in the shell links what the packages
          # in ./scripts/nix/crane.nix do.
          linkSystemLibs = {
            LIBGIT2_NO_VENDOR = 1;
            LIBSQLITE3_SYS_USE_PKG_CONFIG = 1;
          };

          # What the checks before a hand-off call next to cargo: `typos`, and
          # nextest for `toolkit test --fast`.
          checkTools = with pkgs; [
            typos
            cargo-nextest
          ];

          # A toolchain with the components editors need, plus `args`.
          withDevExtensions =
            rust: args:
            rust.override (
              args
              // {
                extensions = [
                  "rust-src"
                  "rust-analyzer"
                ]
                ++ (args.extensions or [ ]);
              }
            );

          shell =
            rust: packages:
            pkgs.mkShell {
              env = linkSystemLibs;
              packages = [
                rust
                (bindgenHook pkgs rust)
              ]
              ++ nativeDeps
              ++ packages;
            };
        in
        {
          # The pinned toolchain, the build dependencies of nushell and its
          # plugins, and the tools the hand-off checks need.
          default = shell (withDevExtensions (toolchain pkgs) { }) checkTools;

          # What `toolkit` and the scripts in this repo shell out to: the wasm
          # target for `toolkit build wasm`, llvm-tools and cargo-llvm-cov for
          # `toolkit cov`, and the tools behind CI's audit job, the ast-grep
          # rules and the virtualenv test. cargo-export, which the benchmark
          # commands call, is not in nixpkgs and still needs `cargo install`.
          full =
            shell
              (withDevExtensions (toolchain pkgs) {
                extensions = [ "llvm-tools" ];
                targets = [ "wasm32-unknown-unknown" ];
              })
              (
                checkTools
                ++ (with pkgs; [
                  ast-grep
                  cargo-audit
                  cargo-llvm-cov
                  hyperfine
                  python3Packages.virtualenv
                ])
              );

          # The latest stable toolchain, to try a bump of rust-toolchain.toml.
          latest = shell (withDevExtensions (rustBin pkgs).stable.latest.default { }) checkTools;
        }
      );
    };
}
