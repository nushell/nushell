# Nix Flake for Nushell

`flake.nix` and `flake.lock` are in the root of the repo, so the usual commands work without a path:

```console
$ nix run
$ nix build
$ nix develop
$ nix flake check
$ nix run github:nushell/nushell/<rev or branch>
```

The expressions the flake calls live here in `scripts/nix`:

- `crane.nix` builds nushell, its plugins and the CI checks with
  [crane](https://github.com/ipetkov/crane). It is what the flake's packages and
  `overlays.default` use. Crane compiles the third-party dependencies in derivations of their
  own, which only rebuild when `Cargo.toml` or `Cargo.lock` change. Editing the sources then
  recompiles just the workspace crates, and a binary cache can serve the dependency builds to
  every commit that shares a lock file.
- `default.nix` builds nushell or one plugin with nixpkgs' `buildRustPackage`. It is opt-in from
  the flake, and it works without flakes; see "Building with `buildRustPackage`".
- `nightly-bin` is a second, separate flake that installs the prebuilt nightly archives. The
  nightly workflow publishes it as `github:nushell/nightly/nix`; see below.

`scripts/nix/flake.nix` is a symlink to the one in the root, so that inputs with the old
`github:nushell/nushell?dir=scripts/nix` URL keep working. Do not add one for `flake.lock`: Nix
refuses a lock file that is a symlink. New configurations should use the URL without `?dir`.

## Outputs

| Output | What it is |
| --- | --- |
| `packages.<system>.default`, `.nushell` | `nu`, built with the toolchain from `rust-toolchain.toml` |
| `packages.<system>.nu_plugin_<name>` | One plugin: `formats`, `gstat`, `inc`, `polars`, `query` |
| `packages.<system>.full` | `nu` and all the plugins in one package |
| `packages.<system>.dev` | `nu` in the `dev` cargo profile |
| `packages.<system>.rustPlatform`, `.rustPlatform-full`, `.rustPlatform-dev` | `nushell`, `full` and `dev`, built with `buildRustPackage` |
| `legacyPackages.<system>.nushellPlugins` | The plugins as a set, like nixpkgs' `nushellPlugins` |
| `legacyPackages.<system>.nushellRustPlatform` | `nushell` and `plugins`, built with `buildRustPackage` |
| `overlays.default` | Replaces `nushell` and the in-tree `nushellPlugins` in a package set |
| `overlays.rustPlatform` | The same replacement, built with `buildRustPackage` |
| `checks.<system>` | `fmt`, `clippy`, `test`, `typos`, `nixfmt` |
| `devShells.<system>` | `default`, `full`, `latest` |
| `formatter.<system>` | `nix fmt` for the Nix files |

The default packages do not run the tests; they are a check. The flake passes its own git revision
as `NU_COMMIT_HASH`, so `version` shows the commit the package was built from.

## Building with `buildRustPackage`

The default packages are not shaped like the ones in nixpkgs: `.overrideAttrs` reaches the last
derivation but not the dependency build, and `.override` is on `pkgs.nushellCrane`, not on the
package. For packages that behave like nixpkgs' own, the flake also builds `default.nix`:

```console
$ nix build .#rustPlatform
$ nix build .#rustPlatform-full
$ nix build .#nushellRustPlatform.plugins.polars
```

These are one derivation each, so any change to the source rebuilds every dependency, and they
run their tests while building. They take the arguments of `default.nix` through `.override`,
for example `.override { buildType = "debug"; }`.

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

## Checks

`nix flake check` runs the same fmt, clippy and test steps as CI, in the `ci` profile, plus the
spell check and a format check of the Nix files. One at a time:

```console
$ nix build .#checks.x86_64-linux.clippy
```

The clippy check reads its lint flags from the `nuclippy` alias in `.cargo/config.toml`.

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

> [!WARNING]
> `follows` puts your nixpkgs into every derivation, so their store paths differ from the ones
> built with the lock file here and a binary cache cannot serve them: you compile everything
> yourself once. The same holds for the overlay, which builds inside your package set. Leave
> `follows` out and use the flake's `packages` to get cache hits.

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

`inputs.nushell.overlays.rustPlatform` replaces the same two attributes with the
`buildRustPackage` builds. Use it in place of `overlays.default`, not next to it.

### Building another revision, or with another toolchain

The default overlay also adds `pkgs.nushellCrane`, the result of `crane.nix`, which takes
`.override`:

```nix
# Another source tree, built with this flake's expression. Useful for a
# revision from before the flake existed, or a fork without it.
(pkgs.nushellCrane.override { nushellSrc = inputs.other-nushell.outPath; }).nushell

# nixpkgs' own rustc instead of the pinned toolchain
(pkgs.nushellCrane.override { craneLib = inputs.crane.mkLib pkgs; }).nushell
```

### Installing only some of the plugins

By default the plugins share one dependency build, so the crates they have in common compile
once. That is the cheapest way to build all of them, but it means the first plugin you build
waits for the dependencies of every other one, polars' included. If you install one or two,
give each plugin a dependency build of its own:

```nix
nixpkgs.overlays = [
  inputs.nushell.overlays.default
  (final: previous: {
    nushellCrane = previous.nushellCrane.override { sharedPluginDeps = false; };
  })
];
```

`pkgs.nushellPlugins` picks that up, since the overlay takes the plugins from
`pkgs.nushellCrane`.

To run a specific revision that has the flake, point the input at it. Inside a configuration that
is `--override-input nushell github:nushell/nushell/<rev>`. Because crane's dependency build only
depends on `Cargo.lock`, the toolchain and nixpkgs, it is reused between revisions that share them.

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

## Prebuilt nightlies: `github:nushell/nightly/nix`

The `nix` branch of [nushell/nightly](https://github.com/nushell/nightly) is a second flake that
compiles nothing. It installs `nu` and the plugins from the archives of the latest nightly release,
patched to run from the Nix store. It has the same output names as the flake above (`packages`,
`legacyPackages.<system>.nushellPlugins`, `overlays.default`), so a consumer switches between
building from source and the prebuilt nightly by changing the input URL:

```console
$ nix run github:nushell/nightly/nix
```

```nix
inputs.nushell.url = "github:nushell/nightly/nix";
```

`nix flake update nushell` moves to the newest nightly. A locked revision keeps working only as
long as its release exists, and the nightly workflow deletes all but the newest ten.

The flake is kept here in `scripts/nix/nightly-bin`, since `main` of nushell/nightly is reset to
this repo every night. It is a template: what turns it into a flake is a `nightly.json`, which
names a release and the URL and hash of its archive per system, and that cannot be committed here
because a commit is built before its nightly exists. After the archives are uploaded, the nightly
workflow runs `update.nu`, builds the flake once to check it, and commits `flake.nix`,
`package.nix`, `nightly.json` and the `flake.lock` to the `nix` branch.

To try a change to the template, write the file yourself:

```console
$ cd scripts/nix/nightly-bin
$ nu update.nu                                    # the latest nightly
$ nu update.nu --tag 0.117.1-nightly.5+4e65e63    # a specific one
$ nix build path:.#full
```

`path:` matters: the default `git+file:` would leave out the untracked `nightly.json`.

## Binary cache

Each night the workflow can also build `full` from this flake, at the commit the nightly was made
from, on x86_64-linux and aarch64-linux, and push the result to a [Cachix](https://www.cachix.org)
cache. That covers a `github:nushell/nushell` input locked to that commit, and the crane
dependency build of every commit that shares its `Cargo.lock`, toolchain and locked nixpkgs. The
`follows` and overlay caveat above applies: those builds have store paths of their own.

To use it, add the cache as a substituter:

```nix
nix.settings = {
  extra-substituters = [ "https://<cache>.cachix.org" ];
  extra-trusted-public-keys = [ "<cache>.cachix.org-1:<key>" ];
};
```

The job runs only when nushell/nightly has the repository variable `NIX_CACHE` set to the
cache's name, and the secret `CACHIX_AUTH_TOKEN` set to a token that can push to it.

## Keeping it working

- When `rust-toolchain.toml` moves to a newer Rust, run `nix flake update rust-overlay`. The
  locked rust-overlay only knows the releases that existed when it was locked.
- A new plugin crate, or a new native dependency of one, goes into `pluginArgs` in `flake.nix`
  and into the `plugins` set in `crane.nix`.
- A new top-level directory that the build reads goes into the file lists in `default.nix` and
  `crane.nix`.
