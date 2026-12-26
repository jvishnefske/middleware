# shellcheck shell=bash
# aluda-app-serve: the container's entry point (nix/image.nix).
#
# Serves the built page with static-web-server, after writing the two files
# that depend on where the container runs:
#
#   /run/aluda/www/config.json  what the page prefills its Deploy pane
#                               with (crates/aluda-app/src/site.rs)
#   /run/aluda/sws.toml         the server's settings, with the response
#                               headers: the Content-Security-Policy, the
#                               cache rules and the rest
#
# /run/aluda/www is the web root: config.json beside a copy of the built
# page. A copy, because the server refuses to follow a symlink out of its
# root, and the page's own directory in the image is read-only.
#
# Nothing about a deployment is built into the image. It is all here:
#
#   ALUDA_ENDPOINT          base URL of the mesh endpoint (mw-wsgw), e.g.
#                           https://wsgw.example.com          (optional)
#   ALUDA_OIDC_ISSUER       OIDC issuer the page signs in to, e.g.
#                           https://auth.example.com/realms/mesh (optional)
#   ALUDA_CSP_CONNECT_SRC   more origins the page may connect to, space
#                           separated (https:// or wss://)     (optional)
#   ALUDA_PORT              port to listen on                  (default 8080)
#   ALUDA_HOST              address to listen on               (default ::)
#   ALUDA_LOG_LEVEL         static-web-server's log level      (default warn)
#
# The policy's connect-src is derived from the same two addresses the page
# is told about, so the page cannot be prefilled with an address the
# browser will then refuse to connect to, and it can connect nowhere else.
# With neither set the page talks to its own origin only: editing,
# simulation and Web Serial need nothing more.
#
# Every value is checked against a narrow pattern before it is written into
# JSON, TOML or a header, and the container refuses to start on one that
# does not match: a deployment mistake shows up as a pod that is not ready,
# not as a page with a broken or widened policy.
#
# ALUDA_IMAGE_WWW and ALUDA_IMAGE_CSP are set by the wrapper Nix generates:
# the web root, and the directory holding this build's CSP hash tokens.

www=${ALUDA_IMAGE_WWW:?set by the image}
hashes=${ALUDA_IMAGE_CSP:?set by the image}
run=${ALUDA_RUN_DIR:-/run/aluda}

endpoint=${ALUDA_ENDPOINT:-}
issuer=${ALUDA_OIDC_ISSUER:-}
extra=${ALUDA_CSP_CONNECT_SRC:-}
port=${ALUDA_PORT:-8080}
host=${ALUDA_HOST:-::}
log_level=${ALUDA_LOG_LEVEL:-warn}

die() {
  printf 'aluda-app-serve: %s\n' "$*" >&2
  exit 64
}

# https://host[:port][/path], or plain http to this machine: the rule the
# page itself applies before it posts a token anywhere
# (aluda_app::remote::endpoint_problem). No userinfo, query or fragment,
# and nothing that would need escaping in JSON, TOML or a header.
name_re='[A-Za-z0-9]([A-Za-z0-9.-]*[A-Za-z0-9])?'
port_re='(:[0-9]{1,5})?'
url_re="^(https://${name_re}|http://(localhost|127\.0\.0\.1))${port_re}(/[A-Za-z0-9._~/-]*)?\$"
origin_re="^(https|wss)://${name_re}${port_re}\$"

check_url() {
  local name="$1"
  local url="$2"
  [[ $url =~ $url_re ]] ||
    die "$name must be https://host[:port][/path] (plain http only to localhost), got '$url'"
}

# scheme://host[:port] of a URL that passed check_url.
origin_of() {
  local url="$1"
  [[ $url =~ ^([a-z]+://[^/]+) ]]
  printf '%s' "${BASH_REMATCH[1]}"
}

[[ $port =~ ^[0-9]{1,5}$ ]] || die "ALUDA_PORT must be a port number, got '$port'"
[[ $host =~ ^[0-9A-Fa-f:.]+$ ]] || die "ALUDA_HOST must be an IP address, got '$host'"
[[ $log_level =~ ^(error|warn|info|debug|trace)$ ]] ||
  die "ALUDA_LOG_LEVEL must be error, warn, info, debug or trace, got '$log_level'"

# 'self' covers the template image, config.json and the deploy bundle.
# data: is for that bundle too: middleware builds it as one file with its
# protocol module inlined as a data: URL, which it loads with fetch(). A
# data: URL is not a destination, so this lets nothing out.
connect=("'self'" "data:")
if [[ -n $endpoint ]]; then
  check_url ALUDA_ENDPOINT "$endpoint"
  origin=$(origin_of "$endpoint")
  # The session is opened over HTTPS and continues on a WebSocket to the
  # same host, which is a different origin as far as connect-src goes.
  connect+=("$origin" "${origin/#http/ws}")
fi
if [[ -n $issuer ]]; then
  check_url ALUDA_OIDC_ISSUER "$issuer"
  connect+=("$(origin_of "$issuer")")
fi
read -ra extra_origins <<<"$extra"
for origin in "${extra_origins[@]}"; do
  [[ $origin =~ $origin_re ]] ||
    die "ALUDA_CSP_CONNECT_SRC takes https://host[:port] or wss://host[:port], got '$origin'"
  connect+=("$origin")
done

# This build's inline script and style, by hash (nix/csp-hashes.py).
script_hashes=$(<"$hashes/script-src")
style_hashes=$(<"$hashes/style-src")

# default-src 'none' and then only what the page uses:
#   script-src   its own files, the inline module loader trunk writes (by
#                hash), and compiling WebAssembly ('wasm-unsafe-eval'; no
#                'unsafe-eval', no 'unsafe-inline')
#   style-src    its own inline <style>, by hash
#   img-src      egui draws to a canvas; data: is the empty favicon
#   connect-src  see above
csp="default-src 'none'"
csp+="; script-src 'self' 'wasm-unsafe-eval'${script_hashes:+ $script_hashes}"
csp+="; style-src 'self'${style_hashes:+ $style_hashes}"
csp+="; img-src 'self' data: blob:"
csp+="; font-src 'self'"
csp+="; connect-src ${connect[*]}"
csp+="; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"

# Rebuilt on every start: the directory outlives a container restart when
# it is a volume.
rm -rf "$run/www"
mkdir -p "$run/www"
cp -r --no-preserve=mode "$www/." "$run/www/"
printf '{"endpoint":"%s","issuer":"%s"}\n' "$endpoint" "$issuer" >"$run/www/config.json"

# Cache rules. trunk names the application's script and wasm by content
# hash, so those may be kept for good. Everything else keeps its name from
# one build to the next and is never stored: every file in a Nix-built
# image has the same modification time, so a browser revalidating
# index.html by date would be told "not modified" by a newer image and
# keep loading assets that no longer exist.
cat >"$run/sws.toml" <<EOF
[general]
host = "$host"
port = $port
root = "$run/www"
log-level = "$log_level"
health = true
directory-listing = false
compression = true
compression-static = true
cache-control-headers = false
security-headers = false

[advanced]

[[advanced.headers]]
source = "**"
[advanced.headers.headers]
Content-Security-Policy = "$csp"
X-Content-Type-Options = "nosniff"
X-Frame-Options = "DENY"
Referrer-Policy = "no-referrer"
Cross-Origin-Opener-Policy = "same-origin"
Cross-Origin-Resource-Policy = "same-origin"
Permissions-Policy = "serial=(self), camera=(), geolocation=(), microphone=(), payment=(), usb=()"
Strict-Transport-Security = "max-age=31536000"
Cache-Control = "no-store"

[[advanced.headers]]
source = "**/aluda-app-*.{js,wasm}"
[advanced.headers.headers]
Cache-Control = "public, max-age=31536000, immutable"
EOF

printf 'aluda-app-serve: port %s, endpoint %s, issuer %s\n' \
  "$port" "${endpoint:-(none)}" "${issuer:-(none)}" >&2

exec static-web-server --config-file "$run/sws.toml"
