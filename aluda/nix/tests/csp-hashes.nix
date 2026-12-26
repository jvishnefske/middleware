# nix/csp-hashes.py against a page with known contents, with the expected
# tokens computed another way (sha256sum, xxd, base64) so the test does not
# agree with the script by construction.
{
  runCommand,
  python3,
  xxd,
}:
runCommand "aluda-csp-hashes-test"
  {
    nativeBuildInputs = [
      python3
      xxd
    ];
  }
  ''
    token() { printf "'sha256-%s'" "$(printf '%s' "$1" | sha256sum | cut -d' ' -f1 | xxd -r -p | base64)"; }
    nl=$'\n'

    first="''${nl}import init from '/app-0123.js';''${nl}await init();''${nl}"
    second="window.x = 1;"
    style="''${nl}  body { margin: 0; }''${nl}"

    {
      printf '<!doctype html><html><head>\n'
      printf '<script type="module">%s</script>\n' "$first"
      printf '<!-- a comment quoting <script>not.a.script()</script> and <style>x</style> -->\n'
      printf '<script src="/external.js"></script>\n'
      printf '<SCRIPT>%s</SCRIPT>\n' "$second"
      printf '<style>%s</style>\n' "$style"
      printf '</head><body></body></html>\n'
    } > page.html

    python3 ${../csp-hashes.py} page.html out
    [ "$(cat out/script-src)" = "$(token "$first") $(token "$second")" ] || {
      echo "script-src: got $(cat out/script-src)" >&2; exit 1; }
    [ "$(cat out/style-src)" = "$(token "$style")" ] || {
      echo "style-src: got $(cat out/style-src)" >&2; exit 1; }

    # A script's raw text ends only at its own end tag, which may carry
    # whitespace and attributes after the name (as a browser reads it).
    third="if (a<b && c) { x(); }"
    printf '<html><script>%s</script\t\n bar></html>' "$third" > endtag.html
    python3 ${../csp-hashes.py} endtag.html endtag
    [ "$(cat endtag/script-src)" = "$(token "$third")" ] || {
      echo "end tag: got $(cat endtag/script-src)" >&2; exit 1; }

    # A page with neither writes two empty lines, not an error.
    printf '<html><script src="a.js"></script></html>' > bare.html
    python3 ${../csp-hashes.py} bare.html bare
    [ "$(cat bare/script-src)" = "" ] && [ "$(cat bare/style-src)" = "" ]

    # And the wrong number of arguments is a usage error.
    if python3 ${../csp-hashes.py} page.html 2>/dev/null; then
      echo "one argument must be refused" >&2; exit 1
    fi

    cp -r out $out
  ''
