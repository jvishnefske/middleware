# The workspace's service binaries on `*-unknown-linux-none`: the real Rust
# std with no libc (jvishnefske/rust-std), for one target per import.
#
# std is rebuilt from rust-std's patched sources (-Zbuild-std) on the
# nightly rust-std pins, and talks to the kernel with raw syscalls through
# its runtime crate (`linux_none_rt`): the ELF entry point, TLS, threads,
# the allocator, the vDSO clock and the libc functions crates call
# (`isatty`, `sigaction`, ...). Every binary is a static, non-PIE ET_EXEC
# with no interpreter, no dynamic section and no libc of any kind, musl's
# included (design.md MS59). The recipe is linux-none-pkgs'
# `buildLinuxNone`, which builds this workspace's whole test suite on
# linux-none; it is written out here so it runs on both build machines
# (rust-std's flake exports x86_64-linux only).
#
#   target  `x86_64-unknown-linux-none` (rustc's built-in target, given a
#           std by rust-std) or `aarch64-unknown-linux-none` (rust-std's
#           target JSON). Built natively when the target's CPU is the
#           build machine's, cross compiled otherwise; rust-lld links both.
#
# C code in the dependency graph (ring, through zenoh's QUIC link) is
# compiled by an ordinary gcc for the target's CPU: it calls no libc beyond
# what the runtime supplies (the stack protector's canary, _FORTIFY_SOURCE's
# __*_chk), and empty libc.a / libdl.a / ... satisfy crates that ask the
# linker for them.
{ pkgs, lib, rustStd, src, binaries, target ? "x86_64-unknown-linux-none" }:
let
  # rust-std's pinned nightly, with rust-src (the std it patches) and
  # rust-lld.
  toolchain = pkgs.rust-bin.fromRustupToolchainFile "${rustStd}/rust-toolchain.toml";

  # rust-std's build tool: the sysroot, and the libc and target_env fixups
  # applied to vendored crates. No dependencies, so no cargo.
  xtaskBuild = ''
    export CARGO_MANIFEST_DIR=$PWD/xtask
    rustc --edition 2024 --crate-type lib --crate-name xtask -o libxtask.rlib xtask/src/lib.rs
    rustc --edition 2024 --crate-name xtask_bin -o xtask-bin --extern xtask=libxtask.rlib xtask/src/main.rs
  '';
  # (The input is a store path already, so it is used whole: lib.fileset
  # takes paths only.)
  rustStdSrc = rustStd;
  xtask = pkgs.stdenv.mkDerivation {
    name = "linux-none-xtask";
    src = rustStdSrc;
    nativeBuildInputs = [ toolchain ];
    buildPhase = xtaskBuild;
    installPhase = "install -D xtask-bin $out/bin/xtask";
  };

  # rust-src with std-patches/ and the libc fixup applied and rt copied in.
  stdSrc = pkgs.stdenv.mkDerivation {
    name = "linux-none-std-src";
    src = rustStdSrc;
    nativeBuildInputs = [ toolchain pkgs.git ];
    dontFixup = true;
    buildPhase = xtaskBuild + ''
      ./xtask-bin sysroot --out $PWD/std-src --no-toolchain
      rm -rf std-src/.git
    '';
    installPhase = "mv std-src $out";
  };

  # crates.io for the offline build: the workspace's crates plus std's own
  # (rust-src vendors them). libc gets std's fixup (musl's types and
  # constants for an empty target_env, nothing to link); crates that pick
  # libc's glibc or musl definitions by target_env (socket2, nix, ...) get
  # musl's. A patched crate loses its file checksums.
  registryFor = pname: lockFile: pkgs.runCommand "${pname}-linux-none-registry"
    { nativeBuildInputs = [ xtask pkgs.jq ]; } ''
    mkdir $out
    for d in ${pkgs.rustPlatform.importCargoLock { inherit lockFile; }}/* \
             ${stdSrc}/library/vendor/*; do
      [ -d $d ] || continue
      n=$(basename $d)
      [ -e $out/$n ] && continue
      case $n in
        libc-*) fixup=libc-fixup ;;
        *) grep -rqs 'target_env = "musl"' $d/src && fixup=musl-cfg || fixup= ;;
      esac
      if [ -z "$fixup" ]; then
        ln -s $d $out/$n
        continue
      fi
      cp -rL $d $out/$n
      chmod -R u+w $out/$n
      xtask $fixup $out/$n
      jq -c '.files = {}' $d/.cargo-checksum.json > $out/$n/.cargo-checksum.json
    done
  '';

  emptyLibs = pkgs.runCommand "linux-none-empty-libs" { } ''
    mkdir -p $out/lib
    for l in c dl m pthread rt util; do printf '!<arch>\n' > $out/lib/lib$l.a; done
  '';

  # x86_64's target is built into rustc; aarch64's is rust-std's JSON.
  targetArg = if target == "x86_64-unknown-linux-none" then target
    else "${rustStd}/targets/${target}.json";
  targetCpu = lib.head (lib.splitString "-" target);
  native = targetCpu == pkgs.stdenv.buildPlatform.parsed.cpu.name;
  crossSets = {
    "x86_64-unknown-linux-none" = "gnu64";
    "aarch64-unknown-linux-none" = "aarch64-multiplatform";
  };
  # The C compiler for crates' C code (only compiles: rust-lld links).
  targetCC =
    if native then pkgs.stdenv.cc
    else pkgs.pkgsCross.${crossSets.${target} or (throw "nix/linux-none.nix: no cross set for ${target}")}.stdenv.cc;
  ccPrefix = "${targetCC}/bin/${targetCC.targetPrefix}";
  targetLower = lib.replaceStrings [ "-" ] [ "_" ] target;

  cargoConfig = registry: pkgs.writeText "config.toml" ''
    [source.crates-io]
    replace-with = "vendored"

    [source.vendored]
    directory = "${registry}"

    [net]
    offline = true

    [unstable]
    build-std = ["std", "panic_abort"]
    build-std-features = ["compiler-builtins-mem", "backtrace"]
    json-target-spec = true

    # static, non-PIE: the runtime does not relocate itself. The source
    # paths that panic messages and debug info carry are remapped, so the
    # binaries do not refer to the registry or std's sources.
    [target.${target}]
    rustflags = ["-C", "target-feature=+crt-static", "-C", "relocation-model=static", "-C", "link-arg=-no-pie", "-L", "native=${emptyLibs}/lib", "--remap-path-prefix=${registry}=/cargo/registry", "--remap-path-prefix=${stdSrc}=/rustc/linux-none"]
  '';

  cargoSetup = registry: ''
    export CARGO_HOME=$TMPDIR/cargo-home
    mkdir -p $CARGO_HOME
    cp ${cargoConfig registry} $CARGO_HOME/config.toml
    export __CARGO_TESTS_ONLY_SRC_ROOT=${stdSrc}/library
    export CARGO_TARGET_DIR=$NIX_BUILD_TOP/cargo-target
    export CC_${targetLower}=${ccPrefix}cc
    export AR_${targetLower}=${ccPrefix}ar
  '' + lib.optionalString (targetCpu == "aarch64") ''
    # GCC's default outline atomics call libgcc's __aarch64_cas*/ldadd*
    # helpers, which a libc-free link does not have (aws-lc-sys, under
    # mw-wsgw's rustls: "undefined symbol: __aarch64_cas4_acq_rel"). Inline
    # LSE-free atomics run on every ARMv8 core, the KD240's A53 included.
    export CFLAGS_${targetLower}="-mno-outline-atomics"
  '' + ''
    # C libraries built with cmake: there is no libc.a for its compiler
    # checks to link, so they build a static library instead.
    cat > $TMPDIR/linux-none.cmake <<EOF
    set(CMAKE_SYSTEM_NAME Linux)
    set(CMAKE_SYSTEM_PROCESSOR ${targetCpu})
    set(CMAKE_TRY_COMPILE_TARGET_TYPE STATIC_LIBRARY)
    EOF
    export CMAKE_TOOLCHAIN_FILE_${targetLower}=$TMPDIR/linux-none.cmake
  '';

  # Static executables from one cargo workspace (`src`, with its
  # Cargo.lock), in one derivation: one cargo invocation per executable,
  # so each gets exactly its own packages and features (as `cargo build -p`
  # gives them), over one target directory, so std and the shared
  # dependencies are built once.
  #
  #   builds  name -> { args = cargo selection ("-p P --bin B ..."); out =
  #           the artifact under target/<triple>/release }, installed as
  #           bin/<name>.
  buildWorkspace = { pname, version, src, builds, lockFile ? src + "/Cargo.lock" }:
    let registry = registryFor pname lockFile; in
    pkgs.stdenv.mkDerivation {
      pname = "${pname}-linux-none";
      inherit version src;
      strictDeps = true;
      nativeBuildInputs = [ toolchain pkgs.removeReferencesTo ];
      # static binaries: nothing for strip or patchelf to do
      dontFixup = true;
      # A static executable needs no store path at run time. Whatever the
      # remapping misses (C sources' __FILE__) is cut here, and anything
      # else fails the build instead of reaching the closure (and, with
      # it, the images: bash, glibc, the whole registry).
      allowedReferences = [ ];
      configurePhase = cargoSetup registry;
      buildPhase = lib.concatStringsSep "\n" (lib.mapAttrsToList (name: b: ''
        echo "== ${name}"
        cargo build --release --frozen --target ${targetArg} ${b.args}
        install -Dm0555 $CARGO_TARGET_DIR/${target}/release/${b.out} $out/bin/${name}
        remove-references-to -t ${registry} -t ${stdSrc} -t ${toolchain} $out/bin/${name}
      '') builds);
      installPhase = "true";
      passthru = { inherit registry; };
    };

  cargoArg = b:
    if b ? example then "--example ${b.example}"
    else if b ? bin then "--bin ${b.bin}"
    else throw "nix/binaries.nix: give `example` or `bin`";
  featureArg = b:
    lib.optionalString (b ? features && b.features != [ ])
      "--features ${lib.concatStringsSep "," b.features}";
  version = b: (lib.importTOML (src + "/${b.dir}/Cargo.toml")).package.version;

  all = buildWorkspace {
    pname = "mw-workspace";
    version = "0.0.0";
    inherit src;
    builds = lib.mapAttrs (_: b: {
      args = "-p ${b.package} ${cargoArg b} ${featureArg b}";
      out = if b ? example then "examples/${b.example}" else b.bin;
    }) binaries;
  };

  wrap = name: b: pkgs.runCommand "${name}-${version b}" {
    passthru = { exe = name; version = version b; inherit target; };
    meta.mainProgram = name;
  } ''
    install -Dm0555 ${all}/bin/${name} $out/bin/${name}
  '';

  # zenohd built from the same zenoh release as Cargo.lock's `zenoh`
  # (nixpkgs packages an older 1.x), on linux-none like the rest: it is
  # built without plugins, so it never dlopens. Evaluation fails when the
  # lock moves to another zenoh until this pin follows.
  zenohd = let
    zenohVersion = "1.10.1";
    locked = lib.findFirst (p: p.name == "zenoh") null
      (builtins.fromTOML (builtins.readFile (src + "/Cargo.lock"))).package;
    zsrc = pkgs.fetchFromGitHub {
      owner = "eclipse-zenoh";
      repo = "zenoh";
      rev = zenohVersion;
      hash = "sha256-RF/1xvJxx8D4LQWJOUZuxYvWRIpFdGS0BWJAhsiDXho=";
    };
    built = buildWorkspace {
      pname = "zenohd";
      version = zenohVersion;
      src = zsrc;
      builds.zenohd = { args = "-p zenohd"; out = "zenohd"; };
    };
  in
    assert lib.assertMsg (locked != null && locked.version == zenohVersion)
      "nix/linux-none.nix: zenohd ${zenohVersion} but Cargo.lock has zenoh ${locked.version or "none"}; update zenohVersion and its hash";
    pkgs.runCommand "zenohd-${zenohVersion}" {
      passthru = { exe = "zenohd"; version = zenohVersion; inherit target; };
      meta.mainProgram = "zenohd";
    } ''
      install -Dm0555 ${built}/bin/zenohd $out/bin/zenohd
    '';
in
{
  inherit toolchain target stdSrc all buildWorkspace zenohd;
  binaries = lib.mapAttrs wrap binaries;
}
