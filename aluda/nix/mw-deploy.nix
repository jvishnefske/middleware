# middleware's browser "deploy bundle": `$out/mw-deploy.js`.
#
# aluda-app (egui/wasm, built by trunk, no bundler) imports this as one
# self-contained ES module to sign and upload a payload over Web Serial.
# `$out` is a copy of middleware's `web/dist-deploy/`, whatever that holds.
# At the pinned revision that is the single file: vite's library mode
# inlines every asset, so the Rust protocol module is a base64 `data:` URL
# inside the .js and there is no `assets/*.wasm` beside it (the comment in
# `web/vite.deploy.config.ts` says otherwise; middleware's CHANGELOG and the
# real output agree on one file). Copy the directory anyway, so a later
# middleware that does emit a sibling asset keeps working.
#
# Upstream builds it with
#
#   cd web && npm ci && npm run build:wasm && npm run build:deploy
#
# which needs the network three times (crates.io, wasm-pack fetching
# wasm-bindgen, npm). Here every step is offline:
#
#   cargo deps   vendored from the ROOT Cargo.lock. `web/protocol-wasm` is a
#                member of middleware's root workspace and has no lock of
#                its own; that lock has no git dependencies, so
#                `importCargoLock` needs no `outputHashes`.
#   build:wasm   wasm-pack is replaced by the two commands it runs, because
#                it would download a wasm-bindgen matching the lock:
#                `cargo build --lib --release --target wasm32-unknown-unknown`
#                (default features, i.e. `simulator`), then
#                `wasm-bindgen --target web --typescript` into `web/src/pkg`,
#                which emits the `protocol_wasm.js` / `protocol_wasm_bg.wasm`
#                that `web/src/protocol/wasm.ts` imports. wasm-bindgen's CLI
#                must be the exact version of the `wasm-bindgen` crate in
#                the lock (the schema is versioned); the assertion below
#                fails evaluation with a readable message when a middleware
#                bump moves it. No wasm-opt: the crate sets
#                `package.metadata.wasm-pack.profile.release.wasm-opt = false`,
#                so wasm-pack would not run it either.
#   npm deps     `fetchNpmDeps` from `web/package-lock.json`; `npmConfigHook`
#                does the offline `npm ci` in `web/` (`npmRoot`).
#   build:deploy `vite build --config vite.deploy.config.ts`, unchanged.
#
# Arguments beyond nixpkgs:
#
#   middlewareSrc  the middleware source tree (a `flake = false` input)
#   rustToolchain  a rust toolchain with the wasm32-unknown-unknown target
#
# When middleware is bumped: update `npmDepsHash` if `web/package-lock.json`
# changed, and the `wasm-bindgen-cli_0_2_NNN` attribute if the assertion
# says so.
{
  lib,
  stdenv,
  makeRustPlatform,
  fetchNpmDeps,
  npmHooks,
  nodejs,
  wasm-bindgen-cli_0_2_129,
  middlewareSrc,
  rustToolchain,
}:
let
  wasm-bindgen-cli = wasm-bindgen-cli_0_2_129;
  npmDepsHash = "sha256-JnhSFmxyshWgrhYwVmnMJa+faV7FuZTjtGoRFVbD0MQ=";

  # cargoSetupHook and importCargoLock bound to the caller's toolchain
  # rather than to nixpkgs' own rustc.
  rustPlatform = makeRustPlatform {
    cargo = rustToolchain;
    rustc = rustToolchain;
  };

  lockFile = "${middlewareSrc}/Cargo.lock";
  crate = (lib.importTOML "${middlewareSrc}/web/protocol-wasm/Cargo.toml").package;
  # `protocol-wasm` -> `protocol_wasm`, as cargo names the artifact.
  wasmName = lib.replaceStrings [ "-" ] [ "_" ] crate.name;

  lockedWasmBindgen =
    (lib.findFirst (p: p.name == "wasm-bindgen") {
      version = "absent";
    } (lib.importTOML lockFile).package).version;
in
assert lib.assertMsg (lockedWasmBindgen == wasm-bindgen-cli.version) ''
  mw-deploy: middleware's Cargo.lock has wasm-bindgen ${lockedWasmBindgen}, but
  nix/mw-deploy.nix uses wasm-bindgen-cli ${wasm-bindgen-cli.version}. Switch it to the
  matching wasm-bindgen-cli_0_2_NNN attribute.
'';
stdenv.mkDerivation {
  pname = "mw-deploy";
  inherit (crate) version;

  # The whole tree: cargo has to load every workspace member's manifest to
  # resolve the one crate built here.
  src = middlewareSrc;

  cargoDeps = rustPlatform.importCargoLock { inherit lockFile; };

  npmDeps = fetchNpmDeps {
    name = "mw-deploy-${crate.version}-npm-deps";
    src = "${middlewareSrc}/web";
    hash = npmDepsHash;
  };
  npmRoot = "web";

  nativeBuildInputs = [
    rustToolchain
    rustPlatform.cargoSetupHook
    nodejs
    npmHooks.npmConfigHook
    wasm-bindgen-cli
  ];

  buildPhase = ''
    runHook preBuild

    cargo build --offline --locked -j "$NIX_BUILD_CORES" \
      --manifest-path web/protocol-wasm/Cargo.toml \
      --lib --release --target wasm32-unknown-unknown

    wasm-bindgen --target web --typescript --out-dir web/src/pkg \
      target/wasm32-unknown-unknown/release/${wasmName}.wasm

    (cd web && npm run build:deploy)

    runHook postBuild
  '';

  installPhase = ''
    runHook preInstall

    mkdir -p "$out"
    cp -r web/dist-deploy/. "$out/"

    runHook postInstall
  '';

  # Ship vite's bytes as written; there is nothing to strip or patch.
  dontFixup = true;

  meta = {
    description = "Browser deploy bundle of middleware (mw-deploy.js and its protocol wasm)";
    homepage = "https://github.com/jvishnefske/middleware";
    license = with lib.licenses; [
      mit
      asl20
    ];
    platforms = lib.platforms.unix;
  };
}
