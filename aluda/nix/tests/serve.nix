# Runs nix/tests/serve-test.sh: the image's entry point, started on the
# sandbox's loopback interface, against the real build of the page.
{
  runCommand,
  curl,
  gawk,
  serve,
  dist,
}:
runCommand "aluda-app-serve-test"
  {
    nativeBuildInputs = [
      serve
      curl
      gawk
    ];
    CSP_HASHES = dist.cspHashes;
  }
  ''
    bash ${./serve-test.sh} | tee $out
  ''
