{
  description = "Nushell and its plugins, built from this repository";

  inputs = {
    nixpkgs.url = "github:nixos/nixpkgs/nixos-unstable";
    naersk = {
      url = "github:nix-community/naersk";
      flake = false;
    };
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

      # Both Naersk overlays use the consumer's package set and the pinned Rust.
      naerskBuild =
        pkgs:
        let
          rust = toolchain pkgs;
        in
        pkgs.callPackage ./scripts/nix/naersk.nix {
          naersk = pkgs.callPackage inputs.naersk {
            cargo = rust;
            rustc = rust;
          };
          rustPlatform = rustPlatformFor pkgs rust;
          NU_COMMIT_HASH = if commitHash == null then "" else commitHash;
        };

      # Replaces nixpkgs' nushell and its in-tree plugins with builds of this
      # source tree.
      overlay =
        final: previous:
        let
          built = rustPlatformBuild final;
        in
        {
          inherit (built) nushell;
          nushellPlugins = previous.nushellPlugins // built.plugins;
        };

      naerskOverlay = final: _: { nushellNaersk = naerskBuild final; };

      forEachSupportedSystem =
        f:
        lib.genAttrs systems (
          system:
          f {
            pkgs = import inputs.nixpkgs {
              inherit system;
              overlays = [
                overlay
                naerskOverlay
              ];
            };
          }
        );
    in
    {
      overlays.default = overlay;
      # Choose a side-by-side install or replace nushell. Both expose .plugins.
      overlays.naersk = naerskOverlay;
      overlays.naerskOverride = final: previous: {
        nushell = naerskBuild final;
        nushellPlugins = previous.nushellPlugins // final.nushell.plugins;
      };

      packages = forEachSupportedSystem (
        { pkgs, ... }:
        let
          inherit (rustPlatformBuild pkgs) plugins;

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
          inherit (pkgs) nushell nushellNaersk;
          default = pkgs.nushell;
          dev = pkgs.nushell.override { buildType = "debug"; };
          full = full pkgs.nushell plugins;
          # The Naersk build with every plugin loaded at startup. The nightly
          # workflow pushes it to the binary caches.
          fullNaersk = pkgs.nushellNaersk.withPlugins (lib.attrValues pkgs.nushellNaersk.plugins);
        }
      );

      legacyPackages = forEachSupportedSystem (
        { pkgs, ... }:
        {
          # The plugins as a set, in the shape of nixpkgs' `nushellPlugins`.
          nushellPlugins = (rustPlatformBuild pkgs).plugins;
        }
      );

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
          # in ./scripts/nix do.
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
