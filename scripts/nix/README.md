# Nix Flake for Nushell

`flake.nix` and `flake.lock` are in the root of the repo, so the usual commands work without a path:

```console
$ nix run
$ nix build
$ nix develop
$ nix run github:nushell/nushell/<rev or branch>
```

The flake builds nushell and its plugins with `scripts/nix/default.nix`, which uses nixpkgs'
`buildRustPackage`. That file stays here and not in the root, since configs outside this repo
`callPackage` it by this path, and it works without flakes; see "Using without flakes".

`scripts/nix/flake.nix` is a symlink to the one in the root, so that inputs with the old
`github:nushell/nushell?dir=scripts/nix` URL keep working. Do not add one for `flake.lock`: Nix
refuses a lock file that is a symlink. New configurations should use the URL without `?dir`.

## Outputs

| Output | What it is |
| --- | --- |
| `packages.<system>.default`, `.nushell` | `nu`, built with the toolchain from `rust-toolchain.toml` |
| `packages.<system>.nu_plugin_<name>` | One plugin: `formats`, `gstat`, `inc`, `polars`, `query` |
| `packages.<system>.full` | `nu` and all the plugins in one package |
| `packages.<system>.dev` | `nu` in the debug build type |
| `legacyPackages.<system>.nushellPlugins` | The plugins as a set, like nixpkgs' `nushellPlugins` |
| `overlays.default` | Replaces `nushell` and the in-tree `nushellPlugins` in a package set |
| `devShells.<system>` | `default`, `full`, `latest` |

The packages are one derivation each and run their tests while building. They take the arguments
of `default.nix` through `.override`, for example `.override { buildType = "debug"; }`. The flake
passes its own git revision as `NU_COMMIT_HASH`, so `version` shows the commit the package was
built from.

## Dev shells

```console
$ nix develop          # default
$ nix develop .#full
```

- `default` has the pinned toolchain with rust-analyzer, the libraries nushell and its plugins
  link, `typos` and `cargo-nextest`. That covers `cargo fmt`, `cargo nuclippy`, `typos` and
  `toolkit test --fast`.
- `full` adds what the rest of `toolkit` and the scripts call: the `wasm32-unknown-unknown` target
  for `toolkit build wasm`, `cargo-llvm-cov` for `toolkit cov`, `cargo-audit`, `ast-grep`,
  `virtualenv` and `hyperfine`. `cargo-export`, which the benchmark commands use, is not in nixpkgs
  and still needs `cargo install cargo-export`.
- `latest` has the latest stable toolchain instead of the pinned one, to try a toolchain bump.

With direnv, a `.envrc` containing `use flake .#full` loads the shell on `cd`.

## Including in another flake

```nix
# flake.nix
{
  inputs = {
    nixpkgs.url = "...";
    nushell = {
      url = "github:nushell/nushell";
      # Build against your nixpkgs instead of the one locked here.
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };
}
```

### Using the overlay

The overlay is the way to use the flake from a NixOS or home-manager configuration. It replaces
`pkgs.nushell` and the in-tree plugins in `pkgs.nushellPlugins` everywhere at once, it builds
inside your own package set, and it is the only output that works when that set cross-compiles.
It needs no other overlay next to it.

```nix
{
  nixpkgs.overlays = [ inputs.nushell.overlays.default ];

  # NixOS: nu as a login shell
  users.users.you.shell = pkgs.nushell;

  # home-manager: its own module takes the package and registers the plugins
  programs.nushell = {
    enable = true;
    plugins = with pkgs.nushellPlugins; [ polars query ];
  };
}
```

Without the overlay, the same packages are `inputs.nushell.packages.<system>.default` and
`inputs.nushell.legacyPackages.<system>.nushellPlugins`.

To run a specific revision that has the flake, point the input at it. Inside a configuration that
is `--override-input nushell github:nushell/nushell/<rev>`.

## Using without flakes

The package can be built using the `scripts/nix/default.nix` file:

```nix
let
  pkgs = import <nixpkgs> { };
in
{
  nushell = pkgs.callPackage ./scripts/nix { };
}
```

## Keeping it working

- When `rust-toolchain.toml` moves to a newer Rust, run `nix flake update rust-overlay`. The
  locked rust-overlay only knows the releases that existed when it was locked.
- A new plugin crate, or a new native dependency of one, goes into `pluginArgs` in `flake.nix`.
- A new top-level directory that the build reads goes into the file list in `default.nix`.
