# shellcheck shell=bash
# The container's entry point (nix/serve.sh) against the real build: start
# it the way a deployment would, ask it for the page over HTTP, and read
# what came back. Run by `nix flake check` (nix/tests/serve.nix), which
# puts aluda-app-serve and curl on PATH and names the build's CSP hash
# directory in $CSP_HASHES.
set -euo pipefail

fails=0
fail() {
  printf 'FAIL: %s\n' "$*" >&2
  fails=$((fails + 1))
}

# header NAME FILE: the value of response header NAME in a `curl -D` dump.
header() {
  local name=$1 file=$2
  awk -v want="$name" 'BEGIN { IGNORECASE = 1; FS = ": " }
    tolower($1) == tolower(want) { sub(/\r$/, ""); sub(/^[^:]*: /, ""); print; exit }' "$file"
}

# expect WHAT ACTUAL EXPECTED
expect() {
  local what=$1 actual=$2 expected=$3
  [[ $actual == "$expected" ]] || fail "$what: expected '$expected', got '$actual'"
}

# contains WHAT HAYSTACK NEEDLE
contains() {
  local what=$1 haystack=$2 needle=$3
  [[ $haystack == *"$needle"* ]] || fail "$what: '$needle' is not in '$haystack'"
}

# lacks WHAT HAYSTACK NEEDLE
lacks() {
  local what=$1 haystack=$2 needle=$3
  [[ $haystack != *"$needle"* ]] || fail "$what: '$needle' must not be in '$haystack'"
}

port=18080
base=http://127.0.0.1:$port
export ALUDA_HOST=127.0.0.1 ALUDA_PORT=$port
pid=

start() {
  export ALUDA_RUN_DIR=$TMPDIR/run
  aluda-app-serve 2>"$TMPDIR/serve.log" &
  pid=$!
  for _ in $(seq 100); do
    curl -fsS -o /dev/null "$base/health" 2>/dev/null && return 0
    kill -0 "$pid" 2>/dev/null || break
    sleep 0.1
  done
  cat "$TMPDIR/serve.log" >&2
  fail "the server did not come up"
  return 1
}

stop() {
  kill "$pid"
  wait "$pid" 2>/dev/null || true
}

# get PATH [curl args...]: body in $TMPDIR/body, headers in $TMPDIR/head.
get() {
  local path=$1
  shift
  curl -sS -D "$TMPDIR/head" -o "$TMPDIR/body" "$@" "$base$path"
}

script_hash=$(<"$CSP_HASHES/script-src")
style_hash=$(<"$CSP_HASHES/style-src")
[[ $script_hash == "'sha256-"* ]] || fail "the build has no inline-script hash: '$script_hash'"

echo "== a deployment that names an endpoint and an issuer"
export ALUDA_ENDPOINT=https://wsgw.example.com/base
export ALUDA_OIDC_ISSUER=https://auth.example.com:8443/realms/mesh
export ALUDA_CSP_CONNECT_SRC="https://admin.example.com wss://other.example.com:7448"
start

get /
expect "GET / status" "$(head -1 "$TMPDIR/head" | tr -d '\r')" "HTTP/1.1 200 OK"
contains "index.html" "$(<"$TMPDIR/body")" '<canvas id="aluda_canvas">'
csp=$(header content-security-policy "$TMPDIR/head")
echo "   $csp"
contains "CSP" "$csp" "default-src 'none'"
contains "CSP" "$csp" "script-src 'self' 'wasm-unsafe-eval' $script_hash;"
contains "CSP" "$csp" "style-src 'self' $style_hash;"
contains "CSP" "$csp" "connect-src 'self' data: https://wsgw.example.com wss://wsgw.example.com https://auth.example.com:8443 https://admin.example.com wss://other.example.com:7448;"
contains "CSP" "$csp" "frame-ancestors 'none'"
lacks "CSP" "$csp" "'unsafe-inline'"
lacks "CSP" "$csp" "'unsafe-eval'"
lacks "CSP" "$csp" "/realms/mesh"
expect "index.html Cache-Control" "$(header cache-control "$TMPDIR/head")" "no-store"
expect "X-Content-Type-Options" "$(header x-content-type-options "$TMPDIR/head")" "nosniff"
expect "X-Frame-Options" "$(header x-frame-options "$TMPDIR/head")" "DENY"
expect "Referrer-Policy" "$(header referrer-policy "$TMPDIR/head")" "no-referrer"
contains "Permissions-Policy" "$(header permissions-policy "$TMPDIR/head")" "serial=(self)"

# The inline script the page really has is the one the policy names.
contains "index.html names the hashed module" "$(<"$TMPDIR/body")" "import init, * as bindings from '/aluda-app-"

get /config.json
expect "config.json" "$(<"$TMPDIR/body")" \
  '{"endpoint":"https://wsgw.example.com/base","issuer":"https://auth.example.com:8443/realms/mesh"}'
expect "config.json Content-Type" "$(header content-type "$TMPDIR/head")" "application/json"
expect "config.json Cache-Control" "$(header cache-control "$TMPDIR/head")" "no-store"

wasm=$(basename "$TMPDIR"/run/www/aluda-app-*_bg.wasm)
js=${wasm%_bg.wasm}.js
get "/$wasm"
expect "wasm status" "$(head -1 "$TMPDIR/head" | tr -d '\r')" "HTTP/1.1 200 OK"
expect "wasm Content-Type" "$(header content-type "$TMPDIR/head")" "application/wasm"
expect "wasm Cache-Control" "$(header cache-control "$TMPDIR/head")" "public, max-age=31536000, immutable"
contains "wasm CSP" "$(header content-security-policy "$TMPDIR/head")" "default-src 'none'"
expect "wasm magic" "$(head -c 4 "$TMPDIR/body" | od -An -tx1 | tr -d ' ')" "0061736d"
plain_size=$(stat -c %s "$TMPDIR/body")

get "/$wasm" -H 'Accept-Encoding: br'
expect "wasm Content-Encoding (br)" "$(header content-encoding "$TMPDIR/head")" "br"
expect "wasm Content-Type (br)" "$(header content-type "$TMPDIR/head")" "application/wasm"
br_size=$(stat -c %s "$TMPDIR/body")
[[ $br_size -lt $plain_size ]] || fail "the br wasm ($br_size) is not smaller than the plain one ($plain_size)"
echo "   $wasm: $plain_size bytes, $br_size as br"

get "/$wasm" -H 'Accept-Encoding: gzip'
expect "wasm Content-Encoding (gzip)" "$(header content-encoding "$TMPDIR/head")" "gzip"

get "/$js"
contains "js Content-Type" "$(header content-type "$TMPDIR/head")" "javascript"
expect "js Cache-Control" "$(header cache-control "$TMPDIR/head")" "public, max-age=31536000, immutable"

# Files that keep their names from one build to the next are never stored.
for path in /aluda-deploy.js /mw-deploy.js /payload-template.wasm; do
  get "$path"
  expect "GET $path status" "$(head -1 "$TMPDIR/head" | tr -d '\r')" "HTTP/1.1 200 OK"
  expect "$path Cache-Control" "$(header cache-control "$TMPDIR/head")" "no-store"
done
get /payload-template.wasm
expect "template Content-Type" "$(header content-type "$TMPDIR/head")" "application/wasm"

get /no-such-file
expect "missing file status" "$(head -1 "$TMPDIR/head" | tr -d '\r')" "HTTP/1.1 404 Not Found"
get /health
expect "health status" "$(head -1 "$TMPDIR/head" | tr -d '\r')" "HTTP/1.1 200 OK"
stop

echo "== a deployment that names nothing"
unset ALUDA_ENDPOINT ALUDA_OIDC_ISSUER ALUDA_CSP_CONNECT_SRC
start
get /
csp=$(header content-security-policy "$TMPDIR/head")
echo "   $csp"
contains "CSP" "$csp" "connect-src 'self' data:;"
get /config.json
expect "config.json" "$(<"$TMPDIR/body")" '{"endpoint":"","issuer":""}'
stop

echo "== plain http is accepted to this machine only, and its socket is ws"
export ALUDA_ENDPOINT=http://localhost:8787
start
get /
contains "CSP" "$(header content-security-policy "$TMPDIR/head")" \
  "connect-src 'self' data: http://localhost:8787 ws://localhost:8787;"
stop
unset ALUDA_ENDPOINT

echo "== values the entry point must refuse"
# refuse VAR VALUE: the container exits 64 and names the variable.
refuse() {
  local var=$1 value=$2 rc=0
  env "$var=$value" ALUDA_RUN_DIR="$TMPDIR/refuse" aluda-app-serve 2>"$TMPDIR/refuse.log" || rc=$?
  [[ $rc == 64 ]] || fail "$var='$value' must be refused with 64, got $rc"
  grep -q "$var" "$TMPDIR/refuse.log" || fail "the refusal of $var='$value' does not name it: $(<"$TMPDIR/refuse.log")"
  [[ ! -e $TMPDIR/refuse/sws.toml ]] || fail "$var='$value' was refused after the settings were written"
}
refuse ALUDA_ENDPOINT 'http://wsgw.example.com'
refuse ALUDA_ENDPOINT 'https://wsgw.example.com"; script-src *'
refuse ALUDA_ENDPOINT "https://wsgw.example.com/'unsafe-inline'"
refuse ALUDA_ENDPOINT 'https://user@wsgw.example.com'
refuse ALUDA_ENDPOINT 'https://wsgw.example.com/?q=1'
refuse ALUDA_ENDPOINT 'wsgw.example.com'
refuse ALUDA_OIDC_ISSUER 'https://auth.example.com/realms/a b'
refuse ALUDA_OIDC_ISSUER 'https://*.example.com'
refuse ALUDA_CSP_CONNECT_SRC '*'
refuse ALUDA_CSP_CONNECT_SRC 'https://ok.example.com https://bad.example.com/path'
refuse ALUDA_CSP_CONNECT_SRC "'unsafe-inline'"
refuse ALUDA_PORT '80; x'
refuse ALUDA_HOST 'localhost"'
refuse ALUDA_LOG_LEVEL 'loud'

if [[ $fails -gt 0 ]]; then
  echo "$fails check(s) failed" >&2
  exit 1
fi
echo "all checks passed"
