# The web app as a container image: the static files, a static file server
# and the entry point that configures both at start (nix/serve.sh).
#
#   www     the page's files: the trunk dist, middleware's deploy bundle
#           beside it (so the Deploy pane can sign and upload) and
#           precompressed copies of the scripts and wasm. config.json is
#           left out: the entry point writes it
#   serve   the entry point, with the server on its PATH
#   image   a docker-archive tarball (`docker load`, `podman load`,
#           `k3s ctr images import`)
#
# The image follows middleware's (its nix/images.nix): name
# localhost/aluda/<name>, tag = this repository's short revision, uid/gid
# 65532, uncompressed, epoch timestamps. It runs with a read-only root
# filesystem; the one thing it writes is under /run/aluda, which is the
# image's own directory for `docker run` and an emptyDir under Kubernetes.
#
# Nothing of a deployment is in it: addresses arrive in the environment
# (see the header of nix/serve.sh for the variables).
{
  lib,
  runCommand,
  writeShellApplication,
  dockerTools,
  static-web-server,
  coreutils,
  brotli,
  gzip,
  # The trunk dist (its `out` and `cspHashes` outputs) and the deploy bundle.
  dist,
  mwDeploy,
  # Image tag and labels.
  tag,
  revision,
  source,
}:
let
  nonroot = "65532";

  www =
    runCommand "aluda-app-www"
      {
        nativeBuildInputs = [
          brotli
          gzip
        ];
      }
      ''
        mkdir $out
        cp -r ${dist}/. $out/
        chmod -R u+w $out

        # middleware's signed-upload bundle, where aluda-deploy.js imports
        # it from: ./mw-deploy.js (one file, its wasm inlined).
        cp -r ${mwDeploy}/. $out/
        chmod -R u+w $out

        # Written per container, at start (nix/serve.sh).
        rm $out/config.json

        # The server sends these as they are to a client that accepts them
        # (compression-static), instead of compressing several megabytes of
        # wasm per request on a small machine.
        find $out -type f \( -name '*.wasm' -o -name '*.js' \) -print0 |
          while IFS= read -r -d "" f; do
            gzip -9 -k -n "$f"
            brotli -q 11 -k "$f"
          done
      '';

  serve = writeShellApplication {
    name = "aluda-app-serve";
    runtimeInputs = [
      coreutils
      static-web-server
    ];
    runtimeEnv = {
      ALUDA_IMAGE_WWW = www;
      ALUDA_IMAGE_CSP = dist.cspHashes;
    };
    text = builtins.readFile ./serve.sh;
  };

  image = dockerTools.buildLayeredImage {
    name = "localhost/aluda/aluda-app";
    inherit tag;
    compressor = "none";
    # Where the entry point writes: its settings and the web root. Owned by
    # the image's user, so the image runs as it is under plain `docker run`;
    # with a read-only root filesystem, mount something writable here.
    extraCommands = "mkdir -p run/aluda";
    fakeRootCommands = "chown ${nonroot}:${nonroot} run/aluda";
    config = {
      Entrypoint = [ (lib.getExe serve) ];
      User = "${nonroot}:${nonroot}";
      ExposedPorts."8080/tcp" = { };
      Labels = {
        "org.opencontainers.image.source" = source;
        "org.opencontainers.image.revision" = revision;
        "org.opencontainers.image.version" = dist.version;
        "org.opencontainers.image.title" = "aluda-app";
      };
    };
  };
in
{
  inherit www serve image;
}
