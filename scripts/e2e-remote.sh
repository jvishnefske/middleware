#!/usr/bin/env bash
# The fleet path end to end against a real site, from a remote operator's
# machine that is also the edge system under test. Nothing here names a
# site: every address comes from the environment, as the README's operator
# settings do.
#
#   operator   mwctl: an OpenID Connect sign-in (MW_AUTH_ISSUER) and a mesh
#              client certificate of its own, CN tool-<id>, enrolled through
#              the admin server (MW_ADMIN_URL /api/enroll)
#   edge       mw-posix-node on this machine: it makes its key itself
#              (SecureChip), answers sys/cert/csr, and installs the chain the
#              admin server signs as kd240-<node id>
#   mesh       the node connects to MW_ZENOH_ROUTER with that certificate
#              (Zenoh mutual TLS); the operator reaches it there and receives
#              its telemetry
#
# Phases, each PASS or FAIL with its evidence: login, enroll-operator,
# node-csr, enroll-node, connect, command, telemetry, cleanup. A phase whose
# input is missing is SKIP. The exit status is the number of failed phases
# (0 when all pass, 2 for a usage or preflight error).
#
# Settings (environment only):
#
#   MW_AUTH_ISSUER     required  the OpenID Connect issuer, e.g.
#                                https://auth.<site>/realms/<realm>
#   MW_ADMIN_URL       required  the admin server, e.g. https://admin.<site>
#   MW_ZENOH_ROUTER    required  the mesh router's locator, e.g.
#                                tls/mesh.<site>:443
#   MW_AUTH_CLIENT_ID  mwctl     the client the sign-in is for
#   MW_PKI_CA                    the pinned mesh CA certificate (PEM), or
#   MW_MESH_CA_SHA256            its SHA-256 over the DER, 64 hex digits.
#                                One of the two is required: without it a
#                                certificate from any CA would be installed.
#                                E2E_ALLOW_UNPINNED_CA=1 runs anyway and
#                                prints the SHA-256 it was given, to pin.
#   E2E_TOOL_CN                  the operator's CN [tool-e2e-<8 hex>]
#   E2E_NAMESPACE      telemetry the node's cluster namespace: its app/<x>
#                                publications become app/<namespace>/<x>
#   E2E_PAYLOAD                  the telemetry payload
#                                [payloads/target/wasm32-unknown-unknown/release/blink.wasm]
#   E2E_PAYLOAD_KEY    blink     the payload's key space under app/
#   E2E_LISTEN                   the node's loopback listener, the local
#                                channel the enrolment uses
#                                [tcp/127.0.0.1:17458]
#   E2E_WORK                     working directory [a new temporary one]
#   E2E_KEEP           0         1 keeps the working directory
#   E2E_MWCTL, E2E_NODE, E2E_MESH_SUB
#                                the binaries [target/release/...]
#
# On a machine whose NAT does not hairpin, the site's public address is not
# reachable from inside: E2E_LAN_OVERRIDE=1 runs every process that talks to
# the site in a private mount namespace whose /etc/hosts maps the site's
# names to E2E_LAN_IP (and nscd is hidden, so glibc does not ask it). It
# needs SITE_HOST (the site's domain) and E2E_LAN_IP, and rootless user
# namespaces. Off, nothing is overridden and the script is unchanged for a
# truly remote operator.
#
# Needs: mwctl built with `--features auth,zenoh`, mw-posix-node, the
# mesh_sub example, openssl, python3, socat, curl. No token, key or device
# code is ever printed or written outside the working directory, which is
# mode 0700 and removed at the end.
set -uo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
FAILS=0
NODE_PID=""
SOCAT_PID=""
TOOL_SERIAL=""
NODE_SERIAL=""

say() { printf '\n== %s\n' "$*"; }
pass() { printf 'PASS %s\n' "$*"; }
fail() {
  printf 'FAIL %s\n' "$*"
  FAILS=$((FAILS + 1))
}
skip() { printf 'SKIP %s\n' "$*"; }
note() { printf '     %s\n' "$*"; }
die() {
  printf 'e2e-remote: %s\n' "$*" >&2
  exit 2
}

# ---------------------------------------------------------------------------
# Preflight
# ---------------------------------------------------------------------------

for v in MW_AUTH_ISSUER MW_ADMIN_URL MW_ZENOH_ROUTER; do
  [[ -n "${!v:-}" ]] || die "$v is not set (see the settings in this script's header)"
done
ADMIN=${MW_ADMIN_URL%/}
ROUTER=$MW_ZENOH_ROUTER
NAMESPACE=${E2E_NAMESPACE:-telemetry}
PAYLOAD_KEY=${E2E_PAYLOAD_KEY:-blink}
LISTEN=${E2E_LISTEN:-tcp/127.0.0.1:17458}
MWCTL=${E2E_MWCTL:-$ROOT/target/release/mwctl}
NODE_BIN=${E2E_NODE:-$ROOT/target/release/mw-posix-node}
MESH_SUB=${E2E_MESH_SUB:-$ROOT/target/release/examples/mesh_sub}
PAYLOAD=${E2E_PAYLOAD:-$ROOT/payloads/target/wasm32-unknown-unknown/release/$PAYLOAD_KEY.wasm}

for t in openssl python3 socat curl; do
  command -v "$t" >/dev/null || die "needs $t"
done
[[ -x "$MWCTL" ]] || die "no mwctl at $MWCTL; build it:
  cargo build --release -p mwctl --features auth,zenoh"
[[ -x "$NODE_BIN" ]] || die "no mw-posix-node at $NODE_BIN; build it:
  cargo build --release -p mw-posix-node"
[[ -x "$MESH_SUB" ]] || die "no mesh_sub at $MESH_SUB; build it:
  cargo build --release --example mesh_sub --features zenoh"
[[ -f "$PAYLOAD" ]] || die "no telemetry payload at $PAYLOAD; build it:
  (cd payloads && cargo build --release -p $PAYLOAD_KEY)"

W=${E2E_WORK:-$(mktemp -d "${TMPDIR:-/tmp}/mw-e2e-remote.XXXXXX")} || die "no working directory"
mkdir -p "$W" || die "$W"
chmod 700 "$W"
mkdir -p "$W/tool" "$W/node" "$W/empty"
chmod 700 "$W/tool"

# shellcheck disable=SC2329  # run by the EXIT trap below, which shellcheck does not follow
cleanup() {
  stop_payload
  stop_node
  if [[ -n "$SOCAT_PID" ]]; then
    kill "$SOCAT_PID" 2>/dev/null
    SOCAT_PID=""
  fi
  if [[ "${E2E_KEEP:-0}" = 1 ]]; then
    printf '\nworking directory kept: %s\n' "$W"
  else
    rm -rf "$W"
  fi
}
trap cleanup EXIT

# The site's names, resolved to E2E_LAN_IP inside a private mount namespace.
HOSTS=$W/hosts
NSPROG=$W/in-namespace.sh
if [[ "${E2E_LAN_OVERRIDE:-0}" = 1 ]]; then
  [[ -n "${SITE_HOST:-}" ]] || die "E2E_LAN_OVERRIDE=1 needs SITE_HOST (the site's domain)"
  [[ -n "${E2E_LAN_IP:-}" ]] || die "E2E_LAN_OVERRIDE=1 needs E2E_LAN_IP (the ingress on the LAN)"
  command -v unshare >/dev/null || die "E2E_LAN_OVERRIDE=1 needs unshare"
  {
    printf '127.0.0.1 localhost\n::1 localhost\n'
    for h in "$SITE_HOST" "auth.$SITE_HOST" "admin.$SITE_HOST" "updates.$SITE_HOST" \
      "mesh.updates.$SITE_HOST" "grafana.$SITE_HOST"; do
      printf '%s %s\n' "$E2E_LAN_IP" "$h"
    done
  } >"$HOSTS" || die "$HOSTS"
  # The program the namespace runs: bind the hosts file over /etc/hosts and
  # an empty directory over nscd's socket directory (glibc asks nscd before
  # the file, and nscd has the real answer cached), then become the command,
  # so it keeps this pid.
  cat >"$NSPROG" <<'NS' || die "$NSPROG"
#!/bin/sh
set -e
mount --bind "$1" /etc/hosts
if [[ -d /run/nscd ]]; then mount --bind "$2" /run/nscd; fi
shift 2
exec "$@"
NS
  chmod 755 "$NSPROG"
  unshare -rm true 2>/dev/null || die "rootless user namespaces are not available for E2E_LAN_OVERRIDE"
fi

# Runs a command that talks to the site, under the override when it is on.
# The namespace program execs the command, so a background process started
# through this is still the one $! names and kill stops.
site() {
  if [[ "${E2E_LAN_OVERRIDE:-0}" != 1 ]]; then
    "$@"
    return
  fi
  unshare -rm /bin/sh "$NSPROG" "$HOSTS" "$W/empty" "$@"
}

# ---------------------------------------------------------------------------
# The admin server's enrolment
# ---------------------------------------------------------------------------

# The pinned mesh CA as the hex SHA-256 of its DER, or empty when unpinned.
PIN=""
if [[ -n "${MW_PKI_CA:-}" ]]; then
  PIN=$(openssl x509 -in "$MW_PKI_CA" -outform DER 2>/dev/null | openssl dgst -sha256 -r 2>/dev/null |
    cut -d' ' -f1) || true
  [[ -n "$PIN" ]] || die "MW_PKI_CA ($MW_PKI_CA) is not one PEM certificate"
elif [[ -n "${MW_MESH_CA_SHA256:-}" ]]; then
  PIN=$(printf '%s' "$MW_MESH_CA_SHA256" | tr 'A-F' 'a-f' | tr -d ':[:space:]')
  case $PIN in
  *[^0-9a-f]* | "") die "MW_MESH_CA_SHA256 must be the 64 hex digits of the CA certificate's SHA-256 (DER)" ;;
  esac
  [[ ${#PIN} -eq 64 ]] || die "MW_MESH_CA_SHA256 must be 64 hex digits"
elif [[ "${E2E_ALLOW_UNPINNED_CA:-0}" != 1 ]]; then
  die "refusing to enrol without a pinned mesh CA: set MW_PKI_CA or MW_MESH_CA_SHA256
(E2E_ALLOW_UNPINNED_CA=1 runs anyway and prints the CA's SHA-256, to pin next time)"
fi

# A P-256 key and a CSR for CN=$2 in the directory $1.
make_csr() {
  local dir=$1 cn=$2
  mkdir -p "$dir"
  chmod 700 "$dir"
  (
    umask 077
    openssl ecparam -name prime256v1 -genkey -noout -out "$dir/key"
  ) 2>>"$W/openssl.log" &&
    openssl req -new -key "$dir/key" -subj "/CN=$cn" -out "$dir/csr" 2>>"$W/openssl.log"
}

# What the admin server said went wrong, from its `error` field, else the
# first line of whatever it sent.
answer_error() {
  python3 - "$1" <<'PY'
import json, os, sys
path = sys.argv[1]
if not os.path.exists(path):
    print("no answer")
    raise SystemExit
raw = open(path, errors="replace").read()
try:
    print(json.loads(raw).get("error", raw[:200]))
except ValueError:
    print(" ".join(raw[:200].split()))
PY
}

# POST /api/enroll for CN=$2 with the CSR file $3; writes $1/cert and $1/ca
# and prints the serial. The bearer token goes in a curl config file, mode
# 0600, so it is in no command line and no log.
#
# `mwctl enroll --profile node|tool|router` (built with --features auth) is
# the supported way to do all of this -- the request, the token, the POST and
# the files, with a request_id that makes a retry idempotent. This script
# keeps its own openssl and curl so that what it exercises is the server's
# wire contract rather than mwctl's view of it.
enroll() {
  local dir=$1 cn=$2 csr=$3
  python3 - "$cn" "$csr" "$dir/body.json" <<'PY' || return 1
import json, sys, uuid
cn, csr, out = sys.argv[1:4]
with open(csr) as f:
    body = {"cn": cn, "csr": f.read(), "request_id": str(uuid.uuid4())}
with open(out, "w") as f:
    json.dump(body, f)
PY
  (
    umask 077
    {
      printf 'header = "Authorization: Bearer '
      tr -d '\r\n' <"$W/token"
      printf '"\n'
      printf 'header = "Content-Type: application/json"\n'
      # No `location`: curl does not follow redirects unless told to, and a
      # redirect would carry the bearer token elsewhere.
    } >"$dir/curlrc"
  )
  local code
  code=$(site curl -sS --config "$dir/curlrc" -X POST --data-binary "@$dir/body.json" \
    -o "$dir/answer.json" -w '%{http_code}' --max-time 120 "$ADMIN/api/enroll" \
    2>>"$W/curl.log")
  rm -f "$dir/curlrc"
  if [[ "$code" != 200 ]]; then
    note "the admin server answered HTTP ${code:-none}: $(answer_error "$dir/answer.json")"
    return 1
  fi
  python3 - "$dir/answer.json" "$dir/cert" "$dir/ca" "$dir/serial" <<'PY' || return 1
import json, sys
answer, cert, ca, serial = sys.argv[1:5]
d = json.load(open(answer))
if not isinstance(d, dict):
    raise SystemExit("the admin server's answer is not a JSON object")
for name, path in (("certificate", cert), ("ca", ca)):
    v = d.get(name)
    if not isinstance(v, str) or v.count("-----BEGIN CERTIFICATE-----") != 1:
        raise SystemExit(f"{name} is not one PEM certificate")
    open(path, "w").write(v.strip() + "\n")
open(serial, "w").write(str(d.get("serial", "")).strip() + "\n")
PY
  cat "$dir/serial"
}

# The chain in $1 is what this machine should install: the CA is the pinned
# one, the leaf is signed by it for client use, holds the CSR's key, and its
# subject is exactly CN=$2.
check_chain() {
  local dir=$1 cn=$2 got
  got=$(openssl x509 -in "$dir/ca" -outform DER | openssl dgst -sha256 -r | cut -d' ' -f1)
  if [[ -n "$PIN" ]]; then
    [[ "$got" = "$PIN" ]] || {
      note "the CA returned is not the pinned mesh CA (got $got)"
      return 1
    }
  else
    note "unpinned: the CA returned has SHA-256 (DER) $got"
    note "pin it next time with MW_MESH_CA_SHA256=$got"
  fi
  openssl verify -purpose sslclient -CAfile "$dir/ca" "$dir/cert" >>"$W/openssl.log" 2>&1 || {
    note "the certificate does not verify against the CA for client use"
    return 1
  }
  [[ "$(openssl x509 -in "$dir/cert" -noout -pubkey)" = "$(openssl req -in "$dir/csr" -noout -pubkey)" ]] || {
    note "the certificate is not for this machine's key"
    return 1
  }
  local subject
  subject=$(openssl x509 -in "$dir/cert" -noout -subject -nameopt RFC2253)
  [[ "$subject" = "subject=CN=$cn" ]] || {
    note "the certificate's subject is '$subject', not CN=$cn"
    return 1
  }
}

# ---------------------------------------------------------------------------
# The node on this machine
# ---------------------------------------------------------------------------

STATE=$W/node
PTY_NODE=$W/pty-node
PTY_OP=$W/pty-op

# The local channel: a serial port the node serves as the physical authority
# (MW_POSIX_NODE_LOCAL_SERIAL, a USB gadget's /dev/ttyGS0 on a board), here
# a pty pair, for the payload install that a Zenoh caller is not allowed to
# make.
start_pty() {
  socat -d0 "PTY,link=$PTY_NODE,raw,echo=0,b115200" \
    "PTY,link=$PTY_OP,raw,echo=0,b115200" >>"$W/socat.log" 2>&1 &
  SOCAT_PID=$!
  for _ in $(seq 50); do
    [[ -e "$PTY_NODE" ]] && [[ -e "$PTY_OP" ]] && return 0
    sleep 0.1
  done
  return 1
}

# Starts the node. With an argument it is the mutual-TLS directory, so the
# node presents its certificate to the mesh router; without one it has no
# identity yet and only the local channels answer.
start_node() {
  local tls=${1:-}
  local -a env=(
    "MW_ZENOH_ROUTER=$ROUTER"
    "MW_ZENOH_LISTEN=$LISTEN"
    "MW_POSIX_NODE_STATE=$STATE"
    "MW_POSIX_NODE_LOCAL_SERIAL=$PTY_NODE"
    "MW_GATEWAY_NAMESPACE=$NAMESPACE"
    # sys/cert/* over Zenoh: a signed chain does not fit a serial frame, so
    # the enrolment keys go straight to the controller (posix-node sysnode).
    "MW_GATEWAY_SYS_ALLOW=sys/info,sys/log,sys/manifest,sys/cert/csr,sys/cert/install"
  )
  [[ -n "$tls" ]] && env+=("MW_ZENOH_TLS_DIR=$tls")
  site env "${env[@]}" "$NODE_BIN" >>"$W/node.log" 2>&1 &
  NODE_PID=$!
}

stop_node() {
  [[ -n "$NODE_PID" ]] || return 0
  kill "$NODE_PID" 2>/dev/null
  for _ in $(seq 60); do
    kill -0 "$NODE_PID" 2>/dev/null || break
    sleep 1
  done
  wait "$NODE_PID" 2>/dev/null
  NODE_PID=""
}

# The node over the local serial port (the physical authority).
local_op() { timeout 120 "$MWCTL" --port "$PTY_OP" --timeout 10000 "$@"; }
# The node over its own loopback listener (the enrolment channel).
listen_op() { timeout 180 "$MWCTL" --zenoh "$LISTEN" --node "$NODE_ID" --timeout 30000 "$@"; }
# The node over the mesh, as a remote operator with its own certificate.
mesh_op() {
  timeout 120 site "$MWCTL" --zenoh "$ROUTER" --zenoh-tls-dir "$W/tool" \
    --node "$NODE_ID" --timeout 10000 "$@"
}

stop_payload() {
  [[ -n "$NODE_PID" ]] && [[ -e "$PTY_OP" ]] && local_op stop >/dev/null 2>&1
  return 0
}

# Waits until the node answers sys/info the way `asker` reaches it: $2 tries
# (default 15), two seconds apart. Each try is itself a request with its own
# timeout, so a wait that fails takes a few minutes, not seconds.
wait_node() {
  local asker=$1
  for _ in $(seq "${2:-15}"); do
    "$asker" info >/dev/null 2>&1 && return 0
    sleep 2
  done
  return 1
}

# ---------------------------------------------------------------------------
# Phase: the operator's sign-in
# ---------------------------------------------------------------------------

# The claims the admin server checks, read from the token's payload; never
# the token itself, and no signature check (the server does that).
token_claims() {
  python3 - "$W/token" <<'PY'
import base64, json, sys, time
part = open(sys.argv[1]).read().strip().split(".")
if len(part) != 3:
    raise SystemExit("the access token is not a JWT")
pad = part[1] + "=" * (-len(part[1]) % 4)
c = json.loads(base64.urlsafe_b64decode(pad))
aud = c.get("aud")
aud = ",".join(aud) if isinstance(aud, list) else str(aud)
print(f"iss={c.get('iss')} azp={c.get('azp')} aud={aud} "
      f"email_verified={c.get('email_verified')} "
      f"expires_in={c.get('exp', 0) - int(time.time())}s")
PY
}

# The access token in $W/token, mode 0600.
fetch_token() {
  umask 077
  site "$MWCTL" auth token >"$W/token" 2>"$W/token.err"
}

say "login: the operator's OpenID Connect sign-in ($MW_AUTH_ISSUER)"
LOGGED_IN=0
CLAIMS=""
STATUS=$(site "$MWCTL" auth status 2>&1)
if printf '%s' "$STATUS" | grep -q '^signed in to '; then
  note "$STATUS"
  if ! (fetch_token) || [[ ! -s "$W/token" ]]; then
    fail "mwctl auth token: $(tr -d '\n' <"$W/token.err")"
  elif ! CLAIMS=$(token_claims 2>&1); then
    fail "the token's claims could not be read: $CLAIMS"
  else
    pass "a bearer token is held: $CLAIMS"
    LOGGED_IN=1
  fi
else
  fail "not signed in: $STATUS"
  note "run: MW_AUTH_ISSUER=$MW_AUTH_ISSUER $MWCTL auth login"
fi

# ---------------------------------------------------------------------------
# Phase: the operator's own mesh certificate
# ---------------------------------------------------------------------------

TOOL_CN=${E2E_TOOL_CN:-tool-e2e-$(openssl rand -hex 4)}
say "enroll-operator: a mesh client certificate for the operator, CN=$TOOL_CN"
TOOL_OK=0
if [[ "$LOGGED_IN" != 1 ]]; then
  skip "enroll-operator: no bearer token"
elif ! make_csr "$W/tool" "$TOOL_CN"; then
  fail "could not make the operator's key and CSR (see $W/openssl.log)"
elif ! TOOL_SERIAL=$(enroll "$W/tool" "$TOOL_CN" "$W/tool/csr"); then
  fail "the admin server refused the operator's enrolment"
elif ! check_chain "$W/tool" "$TOOL_CN"; then
  fail "the operator's chain is not what this machine should use"
else
  pass "issued: CN=$TOOL_CN serial=$TOOL_SERIAL"
  note "$(openssl x509 -in "$W/tool/cert" -noout -issuer -enddate -nameopt RFC2253 | tr '\n' ' ')"
  TOOL_OK=1
fi

# ---------------------------------------------------------------------------
# Phase: the node's key and its request
# ---------------------------------------------------------------------------

say "node-csr: the edge system makes its own key and asks to be signed"
NODE_ID=""
CSR_OK=0
if ! start_pty; then
  fail "no pty pair for the node's local serial port (see $W/socat.log)"
else
  start_node
  if ! wait_node local_op; then
    fail "the node did not answer on its local serial port"
    note "$(tail -5 "$W/node.log" | tr '\n' ' ')"
  else
    NODE_ID=$(local_op info 2>/dev/null | sed -n 's/^node: *//p' | tr -d ' ')
    if ! printf '%s' "$NODE_ID" | grep -qE '^[0-9a-f]{16}$'; then
      fail "the node did not report a node id (got '${NODE_ID}')"
      NODE_ID=""
    else
      note "node $NODE_ID, state $STATE"
      NODE_CN=kd240-$NODE_ID
      if ! wait_node listen_op; then
        fail "the node does not answer on its own listener $LISTEN"
      elif ! listen_op request sys/cert/csr >"$W/node/csr" 2>"$W/node/csr.err" ||
        ! grep -q 'BEGIN CERTIFICATE REQUEST' "$W/node/csr"; then
        fail "no CSR from the node: $(tr -d '\n' <"$W/node/csr.err")"
      else
        SUBJECT=$(openssl req -in "$W/node/csr" -noout -subject -nameopt RFC2253)
        if [[ "$SUBJECT" != "subject=CN=$NODE_CN" ]]; then
          fail "the node's CSR is for '$SUBJECT', not CN=$NODE_CN"
        elif ! openssl req -in "$W/node/csr" -noout -verify >>"$W/openssl.log" 2>&1; then
          fail "the node's CSR does not verify against the key it names"
        else
          pass "CSR for CN=$NODE_CN, self-signed by the node's own key"
          note "the private key stays in $STATE/tls/key (mode $(stat -c %a "$STATE/tls/key" 2>/dev/null))"
          CSR_OK=1
        fi
      fi
    fi
  fi
fi

# ---------------------------------------------------------------------------
# Phase: the admin server signs it and the node installs it
# ---------------------------------------------------------------------------

say "enroll-node: the admin server signs the CSR and the node installs the chain"
NODE_OK=0
if [[ "$LOGGED_IN" != 1 ]] || [[ "$CSR_OK" != 1 ]]; then
  skip "enroll-node: no token or no CSR"
elif ! NODE_SERIAL=$(enroll "$W/node" "$NODE_CN" "$W/node/csr"); then
  fail "the admin server refused the node's enrolment"
elif ! check_chain "$W/node" "$NODE_CN"; then
  fail "the node's chain is not what it should install"
elif ! {
  # The body sys/cert/install takes: the router locator, then the chain,
  # the node's certificate first and the CA that signed it second. The
  # files are concatenated rather than interpolated, so each PEM block
  # keeps its own newlines.
  printf 'router=%s\n' "$ROUTER" >"$W/node/chain" &&
    cat "$W/node/cert" "$W/node/ca" >>"$W/node/chain"
}; then
  fail "could not write the install body"
elif ! listen_op request sys/cert/install "$(cat "$W/node/chain")" \
  >"$W/node/install.out" 2>&1; then
  fail "the node refused the install: $(tr -d '\n' <"$W/node/install.out")"
elif [[ ! -s "$STATE/tls/cert" ]] || [[ ! -s "$STATE/tls/ca" ]] || [[ ! -s "$STATE/tls/env" ]]; then
  fail "the node did not write its certificate files in $STATE/tls"
elif ! grep -qx "MW_ZENOH_ROUTER=$ROUTER" "$STATE/tls/env"; then
  fail "the node's $STATE/tls/env does not name the router: $(tr '\n' ' ' <"$STATE/tls/env")"
else
  pass "issued and installed: CN=$NODE_CN serial=$NODE_SERIAL"
  note "$(tr '\n' ' ' <"$STATE/tls/env")"
  NODE_OK=1
fi

# ---------------------------------------------------------------------------
# Phase: the node joins the mesh with its certificate
# ---------------------------------------------------------------------------

say "connect: the node joins the mesh at $ROUTER and the operator reaches it"
CONNECTED=0
if [[ "$NODE_OK" != 1 ]] || [[ "$TOOL_OK" != 1 ]]; then
  skip "connect: the node or the operator has no certificate"
else
  # The node reads its files when it starts, so the new certificate takes
  # effect after a restart, as on a board.
  stop_node
  start_node "$STATE/tls"
  if wait_node mesh_op; then
    pass "the operator reaches $NODE_CN over the mesh (sys/info answered)"
    CONNECTED=1
  else
    fail "no answer over the mesh"
    note "the node's own side: $(grep -iE 'zenoh|tls|runner' "$W/node.log" | tail -3 | tr '\n' ' ')"
    note "the operator's side: $(mesh_op info 2>&1 | tail -2 | tr '\n' ' ')"
  fi
fi

# ---------------------------------------------------------------------------
# Phase: the operator commands the node over the mesh
# ---------------------------------------------------------------------------

say "command: the operator asks the node over the mesh"
if [[ "$CONNECTED" != 1 ]]; then
  skip "command: the node is not on the mesh"
else
  INFO=$(mesh_op info 2>/dev/null)
  if printf '%s' "$INFO" | grep -q '^chip:' && printf '%s' "$INFO" | grep -q "^node: *$NODE_ID"; then
    pass "sys/info: $(printf '%s' "$INFO" | tr -s ' ' | tr '\n' ' ')"
  else
    fail "sys/info: $(printf '%s' "$INFO" | tr '\n' ' ')"
  fi
  RECORD=$(mesh_op request sys/node/status 2>/dev/null)
  if printf '%s' "$RECORD" | grep -qx "id=$NODE_ID" &&
    printf '%s' "$RECORD" | grep -qE '^up=[0-9]+$'; then
    pass "sys/node/status: $(printf '%s' "$RECORD" | tr '\n' ' ')"
  else
    fail "sys/node/status: $(printf '%s' "$RECORD" | tr '\n' ' ')"
  fi
fi

# ---------------------------------------------------------------------------
# Phase: the node's telemetry reaches the operator
# ---------------------------------------------------------------------------

say "telemetry: the node publishes and the operator receives it"
if [[ "$CONNECTED" != 1 ]]; then
  skip "telemetry: the node is not on the mesh"
elif ! local_op upload "$PAYLOAD" --start >"$W/upload.out" 2>&1; then
  fail "the payload did not install over the local serial port: $(tail -2 "$W/upload.out" | tr '\n' ' ')"
else
  note "$(grep -m1 '^installed' "$W/upload.out")"
  SUB_KEY=app/$NAMESPACE/$PAYLOAD_KEY
  if timeout 90 site "$MESH_SUB" --connect "$ROUTER" --tls-dir "$W/tool" \
    --key "$SUB_KEY" --count 3 --seconds 60 >"$W/telemetry.out" 2>"$W/telemetry.err"; then
    pass "3 samples on $SUB_KEY/**: $(tr '\n' ' ' <"$W/telemetry.out")"
  else
    fail "no telemetry on $SUB_KEY/**: $(tail -2 "$W/telemetry.err" | tr '\n' ' ')"
  fi
fi

# ---------------------------------------------------------------------------
# Phase: cleanup
# ---------------------------------------------------------------------------

say "cleanup"
stop_payload
stop_node
if [[ -n "$SOCAT_PID" ]]; then
  kill "$SOCAT_PID" 2>/dev/null
  SOCAT_PID=""
fi
pass "the node and the local serial port are stopped"
[[ -n "$TOOL_SERIAL" ]] && note "revoke the operator's test certificate: CN=$TOOL_CN serial=$TOOL_SERIAL"
[[ -n "$NODE_SERIAL" ]] && note "revoke the node's test certificate: CN=${NODE_CN:-} serial=$NODE_SERIAL"
[[ -n "$TOOL_SERIAL$NODE_SERIAL" ]] && note "the keys and certificates are in $W, removed unless E2E_KEEP=1"

say "result"
if [[ "$FAILS" -eq 0 ]]; then
  echo "every phase passed"
else
  echo "$FAILS phase(s) failed; the node's log is $W/node.log (E2E_KEEP=1 keeps it)"
  tail -20 "$W/node.log" 2>/dev/null
fi
exit "$FAILS"
