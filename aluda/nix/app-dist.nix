# The aluda web app as static files: what `trunk build --release` in
# crates/aluda-app writes to dist/ (the "Trunk build (app dist)" CI step),
# built in the sandbox.
#
# Three things make this more than `trunk build`:
#
# - The workspace names the middleware crates at the repository root by
#   path (`..`), so the middleware tree is laid out first and this
#   workspace's filtered source is put in it at `aluda/`, as in the
#   repository.
# - trunk's pre-build hook builds the template payload image, which runs a
#   second, nested `cargo build --locked` of a generated crate with its own
#   lock file (crates/aluda-codegen-wasm/template/Cargo.lock). Both lock
#   files are vendored into one directory, and cargo is pointed at it through
#   $CARGO_HOME, which the nested cargo inherits.
# - trunk downloads wasm-bindgen and wasm-opt when it does not find the
#   versions it wants; here they come from nixpkgs and trunk runs offline.
#   wasm-bindgen-cli must be exactly the `wasm-bindgen` in Cargo.lock.
#
# `cspHashes` is a second output: the CSP hash tokens of the inline script
# and style in the built index.html. trunk writes the script that starts the
# module inline, so a policy without 'unsafe-inline' has to name it by hash,
# and the hash belongs to this build (nix/image.nix puts it in the header).
{
  lib,
  stdenv,
  rustPlatform,
  rustToolchain,
  trunk,
  wasm-bindgen-cli,
  binaryen,
  python3,
  # The aluda source (the parts a build reads) and the middleware tree.
  src,
  middlewareSrc,
}:
let
  manifest = lib.importTOML (src + "/Cargo.toml");

  lockOf = lockFile: rustPlatform.importCargoLock { inherit lockFile; };
  workspaceDeps = lockOf (src + "/Cargo.lock");
  templateDeps = lockOf (src + "/crates/aluda-codegen-wasm/template/Cargo.lock");
in
stdenv.mkDerivation {
  pname = "aluda-app-dist";
  inherit (manifest.workspace.package) version;

  outputs = [
    "out"
    "cspHashes"
  ];

  dontUnpack = true;
  dontConfigure = true;
  # Nothing here is an ELF file, and the image wants the bytes trunk wrote.
  dontFixup = true;

  nativeBuildInputs = [
    rustToolchain
    trunk
    wasm-bindgen-cli
    binaryen
    python3
  ];

  env = {
    # trunk reads these (its `--offline` and `--skip-version-check`).
    TRUNK_OFFLINE = "true";
    TRUNK_SKIP_VERSION_CHECK = "true";
    CARGO_INCREMENTAL = "0";
    CARGO_NET_OFFLINE = "true";
  };

  buildPhase = ''
    runHook preBuild

    cp -r ${middlewareSrc} middleware
    chmod -R u+w middleware
    rm -rf middleware/aluda
    cp -r ${src} middleware/aluda
    chmod -R u+w middleware/aluda
    # RUSTC_WRAPPER for the nested payload build; /usr/bin/env is not in
    # the sandbox.
    patchShebangs middleware/aluda/scripts

    # One vendor directory for both lock files (they agree wherever they
    # overlap: `libm` is checked by the build driver itself).
    mkdir vendor
    for deps in ${workspaceDeps} ${templateDeps}; do
      for crate in "$deps"/*/; do
        ln -sfn "''${crate%/}" "vendor/$(basename "$crate")"
      done
    done

    export HOME=$PWD/home
    export CARGO_HOME=$HOME/.cargo
    mkdir -p "$CARGO_HOME"
    cat > "$CARGO_HOME/config.toml" <<EOF
    [source.crates-io]
    replace-with = "vendored-sources"

    [source.vendored-sources]
    directory = "$PWD/vendor"
    EOF

    (cd middleware/aluda/crates/aluda-app && trunk build --release)

    runHook postBuild
  '';

  # A build that silently lost the application would still produce an
  # index.html, so the pieces the page cannot run without are asserted.
  doCheck = true;
  checkPhase = ''
    runHook preCheck
    dist=middleware/aluda/crates/aluda-app/dist
    for f in index.html aluda-deploy.js payload-template.wasm config.json; do
      test -s "$dist/$f" || { echo "dist is missing $f" >&2; exit 1; }
    done
    ls "$dist"/aluda-app-*_bg.wasm "$dist"/aluda-app-*.js > /dev/null
    runHook postCheck
  '';

  installPhase = ''
    runHook preInstall
    cp -r middleware/aluda/crates/aluda-app/dist $out
    python3 ${./csp-hashes.py} $out/index.html $cspHashes
    runHook postInstall
  '';

  meta = {
    description = "aluda editor and simulator as a static web bundle (egui/wasm)";
    license = lib.licenses.mit;
    platforms = lib.platforms.unix;
  };
}
