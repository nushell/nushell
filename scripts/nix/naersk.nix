# nushellNaersk = pkgs.callPackage ./scripts/nix/naersk.nix { inherit naersk; };
# nushellNaersk.withPlugins (with nushellNaersk.plugins; [ formats inc ])
{
  lib,
  stdenv,
  naersk,
  rustPlatform,
  runCommand,
  makeBinaryWrapper,
  python3,
  zstd,
  libgit2,
  sqlite,
  libx11,
  zlib,
  nghttp2,
  curlMinimal,
  NU_COMMIT_HASH ? "",
}:
let
  root = ../..;
  manifest = lib.importTOML (root + /Cargo.toml);
  inherit (manifest.workspace.package) version license;

  # All production crates inherit the workspace version and SPDX license.
  metaFor = cargo: {
    inherit (cargo.package) description;
    homepage = cargo.package.homepage or cargo.package.repository;
    license = lib.meta.getLicenseFromSpdxId license;
    mainProgram = cargo.package.default-run or (builtins.head (cargo.bin or [ cargo.package ])).name;
  };
  shellMeta = metaFor manifest;

  # No `.cargo`: its aarch64-darwin rustflags would override the ones Naersk
  # passes to remap store paths.
  sourceFiles = lib.fileset.difference (lib.fileset.unions [
    ../../Cargo.toml
    ../../Cargo.lock
    ../../src
    ../../crates
    ../../tests
    ../../assets
    ../../benches
    ../../toolkit
    ../../scripts
  ]) ./.;

  src = lib.fileset.toSource {
    inherit root;
    fileset = sourceFiles;
  };

  buildInputs = [
    zstd
    libgit2
    sqlite
  ]
  ++ lib.optionals stdenv.hostPlatform.isLinux [ libx11 ]
  ++ lib.optionals stdenv.hostPlatform.isDarwin [
    zlib
    nghttp2
  ];

  # Apply the same Cargo selection to the dependency and workspace stages.
  package =
    {
      name,
      crates,
      extraInputs,
      overrideMain,
    }:
    let
      selection = [
        "--locked"
      ]
      ++ lib.concatMap (crate: [
        "-p"
        crate
      ]) crates;
      build = naersk.buildPackage {
        inherit
          src
          version
          name
          overrideMain
          ;
        buildInputs = buildInputs ++ lib.unique extraInputs;
        strictDeps = true;
        # Naersk supplies pkg-config and OpenSSL for openssl-sys in Cargo.lock.
        nativeBuildInputs =
          lib.optionals stdenv.hostPlatform.isLinux [ python3 ]
          ++ lib.optionals stdenv.cc.isClang [ rustPlatform.bindgenHook ];
        LIBGIT2_NO_VENDOR = 1;
        LIBSQLITE3_SYS_USE_PKG_CONFIG = 1;
        cargoBuildOptions = opts: opts ++ selection;
      };

      # Enable Naersk's check phase only on the final derivation, reusing
      # the exact same dependency build as the unchecked package.
      check = build.overrideAttrs (old: {
        name = "${name}-check-${version}";
        doCheck = true;
        cargo_test_options =
          old.cargo_test_options
          ++ selection
          ++ lib.optionals (lib.elem "nu_plugin_polars" crates) [
            "--"
            "--skip=dataframe::command::core::to_repr::test::test_examples"
          ];
        checkInputs = lib.optionals stdenv.hostPlatform.isDarwin [ curlMinimal ];
        NUSHELL_CARGO_PROFILE = "release";
        NU_TEST_LOCALE_OVERRIDE = "en_US.UTF-8";
        preCheck = ''
          export HOME=$(mktemp -d)
        '';
      });
    in
    build.overrideAttrs (old: {
      passthru = old.passthru // {
        tests.check = check;
      };
    });

  pluginInputs = {
    formats = [ ];
    gstat = [ ];
    inc = [ ];
    polars = [ ];
    query = [ curlMinimal ];
  };

  # Standalone plugins each compile only their own dependency graph.
  plugins = lib.mapAttrs (
    name: extraInputs:
    let
      cargo = lib.importTOML (root + "/crates/nu_plugin_${name}/Cargo.toml");
      pname = cargo.package.name;
    in
    package {
      name = pname;
      crates = [ pname ];
      inherit extraInputs;
      overrideMain = _: {
        inherit pname;
        meta = metaFor cargo;
      };
    }
  ) pluginInputs;

  nushell = package {
    name = "nushell";
    crates = [ manifest.package.name ];
    extraInputs = [ ];
    overrideMain = old: {
      # A new commit should invalidate only the final shell build.
      inherit NU_COMMIT_HASH;
      passthru = old.passthru // {
        inherit plugins withPlugins;
        shellPath = "/bin/${shellMeta.mainProgram}";
      };
      meta = shellMeta;
    };
  };

  # Wrap the separately built nu so that it loads `requested` at startup.
  withPlugins =
    requested:
    let
      flag = plugin: "--add-flag --plugins --add-flag ${lib.escapeShellArg (lib.getExe plugin)}";
    in
    if requested == [ ] then
      nushell
    else
      runCommand "nushell-with-plugins-${version}"
        {
          inherit version;
          inherit (nushell) passthru;
          nativeBuildInputs = [ makeBinaryWrapper ];
          meta = shellMeta;
        }
        # nu detects a login shell by the `-` in front of argv[0].
        ''
          makeWrapper ${lib.getExe nushell} "$out/bin/${shellMeta.mainProgram}" \
            --inherit-argv0 ${lib.concatMapStringsSep " " flag (lib.unique requested)}
        '';
in
nushell
