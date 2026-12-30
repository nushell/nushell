# Nix Flake for Nushell

Run these commands from the repository root, where `flake.nix` and `flake.lock` live:

```console
$ nix run
$ nix build
$ nix build .#nushellNaersk
$ nix develop
$ nix run github:nushell/nushell/<rev or branch>
```

By default, the flake builds Nushell and its plugins with nixpkgs' `buildRustPackage`
via `scripts/nix/default.nix`. For incremental builds and a shell that loads selected
plugins at startup, use one of the [Naersk overlays][overlays]. To compile nothing, see
[`nightly-bin`][nightly-bin], a second flake that installs the prebuilt nightly archives.

`scripts/nix/flake.nix` is a symlink to the one in the root, so that inputs with the old
`github:nushell/nushell?dir=scripts/nix` URL keep working. Do not add one for `flake.lock`: Nix
refuses a lock file that is a symlink. New configurations should use the URL without `?dir`.

## Outputs

| Output                                    | What it provides                       |
| ----------------------------------------- | -------------------------------------- |
| `packages.<system>.default`, `.nushell`   | Nu with the pinned Rust toolchain      |
| `packages.<system>.nushellNaersk`         | Nu built with Naersk                   |
| `packages.<system>.nu_plugin_<name>`      | One plugin, e.g. `nu_plugin_formats`   |
| `packages.<system>.full`                  | Nu and all five plugin binaries        |
| `packages.<system>.fullNaersk`            | The Naersk build, all plugins loaded   |
| `packages.<system>.dev`                   | A debug build of Nu                    |
| `legacyPackages.<system>.nushellPlugins`  | The five plugins as an attribute set   |
| `overlays.default`                        | Replaces Nu and the in-tree plugins    |
| `overlays.naersk`                         | Adds `pkgs.nushellNaersk`              |
| `overlays.naerskOverride`                 | Like `default`, built with Naersk      |
| `devShells.<system>`                      | `default`, `full`, `latest`            |

The default packages run their tests while building. They take the arguments of
`default.nix` through `.override`, for example `.override { buildType = "debug"; }`.
Both builders use `rust-toolchain.toml` and pass the flake's Git revision as
`NU_COMMIT_HASH` so `version` shows the commit the shell was built from.

## Dev shells

```console
$ nix develop          # default
$ nix develop .#full
```

- `default` includes the pinned toolchain, rust-analyzer, native dependencies,
  `typos` and `cargo-nextest`. It supports `cargo fmt`, `cargo nuclippy`, `typos`
  and `toolkit test --fast`.
- `full` adds tools for `toolkit` and other scripts: the `wasm32-unknown-unknown` target
  for `toolkit build wasm`, `cargo-llvm-cov` for `toolkit cov`, `cargo-audit`, `ast-grep`,
  `virtualenv` and `hyperfine`. The benchmark commands also need `cargo-export`,
  which isn't in nixpkgs. Install it with `cargo install cargo-export`.
- `latest` lets you try the latest stable toolchain instead of the pinned one.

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

### Using the default overlay

The default overlay replaces `pkgs.nushell` and the in-tree plugins in
`pkgs.nushellPlugins`. It builds inside your own package set, including when
cross-compiling, and needs no other overlay.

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

To try a specific revision, use `--override-input nushell github:nushell/nushell/<rev>`.

### Naersk overlays

Use `inputs.nushell.packages.<system>.nushellNaersk` directly or choose one
overlay. `overlays.naersk` adds `pkgs.nushellNaersk` alongside
`pkgs.nushell` and leaves `pkgs.nushellPlugins` alone. `overlays.naerskOverride`
puts the same build at `pkgs.nushell` and replaces the in-tree plugins in
`pkgs.nushellPlugins`, as the default overlay does. With both, the shell package
also has the plugins under `.plugins`.

For example, in a NixOS configuration with `inputs` in scope:

```nix
{ inputs, pkgs, ... }:
{
  nixpkgs.overlays = [ inputs.nushell.overlays.naersk ];
  users.users.you.shell = pkgs.nushellNaersk.withPlugins (
    with pkgs.nushellNaersk.plugins; [ formats inc ]
  );
}
```

`plugins` contains `formats`, `gstat`, `inc`, `polars`, and `query`.
`withPlugins` takes a list of plugin packages. A native wrapper passes their
executable paths to `nu --plugins` at startup, so you can use the commands
without running `plugin add`. An empty list returns plain Nu.

[Naersk] builds dependencies separately from workspace code. Nu and each plugin
are packages of their own, each with its own dependency build. `withPlugins`
only wraps them, so changing the selection compiles nothing but the plugins you
add.

#### Building and testing in your flake

Naersk packages skip tests by default. Each package exposes `tests.check`,
which runs the Cargo tests of its crate using the same dependency build. On a
shell from `withPlugins` it runs those of Nu.
For example, inside your flake's `outputs`, with `system` in scope:

```nix
let
  pkgs = import inputs.nixpkgs {
    inherit system;
    overlays = [ inputs.nushell.overlays.naerskOverride ];
  };
  nu = pkgs.nushell.withPlugins (with pkgs.nushell.plugins; [ formats inc ]);
in
{
  packages.${system}.default = nu;
  checks.${system} = {
    nu = nu.tests.check;
    inc = pkgs.nushell.plugins.inc.tests.check;
  };
}
```

Run these commands in the consuming flake:

```console
$ nix build --print-out-paths
$ nix run . -- -n -c 'plugin list | get name'
$ nix flake check
```

[overlays]: #naersk-overlays
[nightly-bin]: #prebuilt-nightlies-githubnushellnightlynix
[Naersk]: https://github.com/nix-community/naersk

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
patched to run from the Nix store. The default package, the plugins and `overlays.default` have the
same names as in the flake above, so a consumer of those switches between building from source and
the prebuilt nightly by changing the input URL. There are no Naersk outputs.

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
names a release and the URL and hash of its archive per system. That file cannot be committed here,
since the archives of a commit are built after it. Once they are uploaded, the nightly workflow runs
`update.nu`, builds the flake once to check it, and commits `flake.nix`, `package.nix`,
`nightly.json` and the `flake.lock` to the `nix` branch.

To try a change to the template, write the file yourself:

```console
$ cd scripts/nix/nightly-bin
$ nu update.nu                                    # the latest nightly
$ nu update.nu --tag 0.117.1-nightly.5+4e65e63    # a specific one
$ nix build $"path:($env.PWD)#full"               # in Nushell; "path:$PWD#full" in Bash
```

`path:` matters: the default `git+file:` would leave out the untracked `nightly.json`. The path
has to be absolute, since Lix refuses `path:.`.

## Nightlies on FlakeHub

The workflow also publishes this flake, at the commit of each nightly, to
[FlakeHub](https://flakehub.com) as `nushell/nightly`:

```nix
inputs.nushell.url = "https://flakehub.com/f/nushell/nightly/*";
```

It is the source flake, not the prebuilt one. An update always lands on the commit of a nightly,
and those are the commits the binary caches below are filled from. The versions are
`0.1.<number of commits>`, not Nushell's own.

## Binary caches

Each night the workflow builds `nushellNaersk` and its plugins from this flake, at the commit the
nightly was made from, on x86_64-linux, aarch64-linux and aarch64-darwin. It pushes them to two
caches:

- FlakeHub Cache, which needs a login (`determinate-nixd login`),
- and [Cachix](https://www.cachix.org), which works without an account, once nushell/nightly has a
  cache configured.

A build only comes from a cache when its store path is the same, which takes:

- an input locked to the commit of a nightly,
- without `inputs.nixpkgs.follows`, since another nixpkgs gives other store paths,
- and `inputs.nushell.packages.<system>.nushellNaersk` with its `.plugins` and `.withPlugins`, or
  `.fullNaersk`, not an overlay, which builds with your package set.

To use Cachix, add the cache as a substituter:

```nix
nix.settings = {
  extra-substituters = [ "https://<cache>.cachix.org" ];
  extra-trusted-public-keys = [ "<cache>.cachix.org-1:<key>" ];
};
```

## Keeping it working

- When `rust-toolchain.toml` moves to a newer Rust, run `nix flake update rust-overlay`.
  The locked rust-overlay only knows the releases that existed when it was locked.
- Add production plugins and their native dependencies to `pluginArgs` in
  `flake.nix` and `pluginInputs` in `scripts/nix/naersk.nix`, and their names to
  `pluginNames` in `scripts/nix/nightly-bin/package.nix`.
- nushell/nightly runs the copy of `nightly-build.yml` on its `nightly` branch, not the one on
  `main`. A change to the Nix jobs in this repo has to be copied there.
- Add new top-level directories the build reads to the source filters in
  `default.nix` and `naersk.nix`.
