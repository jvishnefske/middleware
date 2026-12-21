#!/usr/bin/env bash
# The three-layer mesh PKI, rehearsed end to end with throwaway keys.
#
#   layer 1  offline root     EC P-384, CA:TRUE pathlen:1, 20 years
#   layer 2  issuing CA       EC P-256 on a PKCS#11 token, CA:TRUE pathlen:0
#   layer 3  leaves           router, operator and board; keys made where
#                             they live, only CSRs travel
#
# Clients trust the ROOT alone, so a leaf is accepted only through the issuing
# CA. docs/pki-three-layer.md has the model and the production runbook.
#
# What this does and does not prove. The issuing CA's key really is on a
# PKCS#11 token (SoftHSM here, the Wyse's TPM in production) and really is
# non-extractable, and `mw-pki` really signs through it. The root here is a
# software key, because the real root is generated non-extractably inside an
# offline SoftHSM token by the `ceremony` tool during a ceremony that by
# definition does not run in CI; what CI checks is that whatever the root
# signs produces the chain the mesh needs. The ceremony itself is rehearsed
# by hand against throwaway tokens -- see docs/pki-three-layer.md.
#
# The last section hands the chain to a real zenohd (deploy/zenoh/mtls) and
# completes mutual TLS against it, because `openssl verify` says what a chain
# means and not what the mesh's own TLS stack does with it: that a client
# trusting the root alone is accepted when it presents the intermediate, and
# that a certificate from another CA and a connection with no certificate are
# both refused. It needs a zenohd -- $ZENOHD, one on PATH, or
# `docker run eclipse/zenoh` -- and is skipped, loudly, when there is none.
# The router's key is a throwaway file here because a TLS server needs one
# locally; in production it stays in the sidecar's PKCS#11 token.
set -euo pipefail

W=${1:-$(mktemp -d)}
mkdir -p "$W"/{tokens,pins,in,out,leaf}
chmod 700 "$W/tokens" "$W/pins"
echo "rehearsal in $W"

# --- tools ------------------------------------------------------------------
: "${MW_PKI_BIN:=}"
: "${MWCTL_BIN:=}"
if [[ -z "$MW_PKI_BIN" ]]; then
  cargo build --release -p mw-pki -p mwctl >/dev/null
  MW_PKI_BIN=$(pwd)/target/release/mw-pki
  MWCTL_BIN=$(pwd)/target/release/mwctl
fi
mwpki=$MW_PKI_BIN
mwctl=${MWCTL_BIN:-$(dirname "$mwpki")/mwctl}

module=""
for m in /usr/lib/softhsm/libsofthsm2.so \
         /usr/lib/x86_64-linux-gnu/softhsm/libsofthsm2.so \
         "${SOFTHSM2_LIB:-}"; do
  [[ -n "$m" ]] && [[ -e "$m" ]] && module=$m && break
done
# NixOS has no /usr/lib: ask nix for the module rather than failing.
if [[ -z "$module" ]] && command -v nix >/dev/null; then
  p=$(nix build --no-link --print-out-paths nixpkgs#softhsm 2>/dev/null | head -1) || true
  [[ -n "${p:-}" ]] && module=$p/lib/softhsm/libsofthsm2.so
  export PATH="$p/bin:$PATH"
fi
# openssl too: NixOS has neither on a default PATH.
command -v openssl >/dev/null || {
  o=$(nix build --no-link --print-out-paths nixpkgs#openssl 2>/dev/null | grep -m1 'bin$') || true
  [[ -n "${o:-}" ]] && export PATH="$o/bin:$PATH"
}
command -v openssl >/dev/null || { echo "openssl not found" >&2; exit 2; }
[[ -n "$module" ]] && [[ -e "$module" ]] || { echo "SoftHSM2 module not found" >&2; exit 2; }
echo "module $module"

export SOFTHSM2_CONF=$W/softhsm2.conf
printf 'directories.tokendir = %s\nobjectstore.backend = file\nlog.level = ERROR\nslots.removable = false\n' \
  "$W/tokens" > "$SOFTHSM2_CONF"

ORG=example-edge
CA_CN="$ORG zenoh CA"
ROOT_CN="$ORG mesh root CA"
ROUTER=mesh.updates.example.org

fail=0
ok   () { echo "  ok    $*"; }
bad  () { echo "  FAIL  $*"; fail=1; }
# `check MSG cmd...` asserts the command succeeds, `refute` that it fails.
# Both as functions, so a failing assertion is never confused with a failing
# report (shellcheck SC2015 on `a && ok || bad`).
check  () { local m=$1; shift; if "$@" >/dev/null 2>&1; then ok "$m"; else bad "$m"; fi; }
refute () { local m=$1; shift; if "$@" >/dev/null 2>&1; then bad "$m"; else ok "$m"; fi; }

# --- PINs: random, 0400, beside the token, never printed --------------------
for p in edge-user edge-so; do
  (umask 077 && od -An -tx1 -N16 /dev/urandom | tr -d ' \n' > "$W/pins/$p.pin")
  chmod 400 "$W/pins/$p.pin"
done

# --- layer 2 token and key --------------------------------------------------
softhsm2-util --init-token --free --label edge-ca \
  --pin "$(<"$W/pins/edge-user.pin")" --so-pin "$(<"$W/pins/edge-so.pin")" >/dev/null

export PKCS11_MODULE=$module PKCS11_TOKEN=edge-ca
PKCS11_PIN="$(<"$W/pins/edge-user.pin")" \
  "$mwctl" key new --pkcs11 zenoh-ca >/dev/null
ok "issuing CA key generated on the token, not extractable"

export MW_PKI_PIN
MW_PKI_PIN="$(<"$W/pins/edge-user.pin")"

# --- layer 2 asks to be certified; only the request travels -----------------
"$mwpki" csr --key zenoh-ca --org "$ORG" "$CA_CN" "$W/in/zenoh-ca.csr" >/dev/null
check "the request is self-signed: the token holds the private half" \
  openssl req -in "$W/in/zenoh-ca.csr" -noout -verify
subject=$(openssl req -in "$W/in/zenoh-ca.csr" -noout -subject -nameopt RFC2253 | sed 's/^subject=//')
if [[ "$subject" = "CN=$CA_CN,O=$ORG" ]]; then
  ok "the request keeps the CA's existing name"
else
  bad "wrong subject: $subject"
fi

# --- layer 1 (software stand-in for the ceremony) ---------------------------
openssl ecparam -name secp384r1 -genkey -noout -out "$W/out/root.key" 2>/dev/null
openssl req -new -x509 -key "$W/out/root.key" -sha384 -days 7300 \
  -subj "/O=$ORG/CN=$ROOT_CN" -out "$W/out/root.pem" \
  -addext "basicConstraints=critical,CA:TRUE,pathlen:1" \
  -addext "keyUsage=critical,keyCertSign,cRLSign" 2>/dev/null

# The root certifies the request as an issuing CA. pathlen:0 stops it making
# another CA; serverAuth+clientAuth bound what its leaves may be used for.
openssl x509 -req -in "$W/in/zenoh-ca.csr" -CA "$W/out/root.pem" \
  -CAkey "$W/out/root.key" -sha384 -days 3650 \
  -set_serial "0x$(od -An -tx1 -N8 /dev/urandom | tr -d ' \n')" \
  -extfile <(printf '%s\n' \
      'basicConstraints=critical,CA:TRUE,pathlen:0' \
      'keyUsage=critical,keyCertSign,cRLSign' \
      'extendedKeyUsage=serverAuth,clientAuth' \
      'subjectKeyIdentifier=hash' \
      'authorityKeyIdentifier=keyid:always') \
  -out "$W/out/zenoh-ca.pem" 2>/dev/null
ok "the root certified the issuing CA (CSR in, certificate out)"

bc=$(openssl x509 -in "$W/out/zenoh-ca.pem" -noout -text | grep -A1 'Basic Constraints' | tail -1 | tr -d ' ')
if [[ "$bc" = "CA:TRUE,pathlen:0" ]]; then
  ok "issuing CA is $bc"
else
  bad "issuing CA constraints: $bc"
fi

# --- layer 3 ----------------------------------------------------------------
leaf () { # client|server  cn  [san...]
  local kind=$1 cn=$2; shift 2
  openssl ecparam -name prime256v1 -genkey -noout -out "$W/leaf/$cn.key" 2>/dev/null
  openssl req -new -key "$W/leaf/$cn.key" -subj "/CN=$cn" -out "$W/leaf/$cn.csr" 2>/dev/null
  if [[ "$kind" = server ]]; then
    "$mwpki" server --key zenoh-ca "$W/out/zenoh-ca.pem" "$W/leaf/$cn.csr" \
      "$W/leaf/$cn.crt" "$@" >/dev/null
  else
    "$mwpki" client --key zenoh-ca "$W/out/zenoh-ca.pem" "$W/leaf/$cn.csr" \
      "$cn" "$W/leaf/$cn.crt" >/dev/null
  fi
  # The chain a holder presents: its own certificate, then the issuing CA.
  cat "$W/leaf/$cn.crt" "$W/out/zenoh-ca.pem" > "$W/leaf/$cn.chain"
}
leaf server "$ROUTER" "$ROUTER" mesh-zenohd.mesh.svc.cluster.local
leaf client tool-rehearsal01
leaf client kd240-0a1b2c3d4e5f6071
ok "router, operator and board certificates issued through the token"

# --- what has to be true ----------------------------------------------------
check "the issuing CA chains to the root" \
  openssl verify -x509_strict -CAfile "$W/out/root.pem" "$W/out/zenoh-ca.pem"

for cn in "$ROUTER" tool-rehearsal01 kd240-0a1b2c3d4e5f6071; do
  check "$cn verifies against the root through the issuing CA" \
    openssl verify -x509_strict -CAfile "$W/out/root.pem" \
    -untrusted "$W/out/zenoh-ca.pem" "$W/leaf/$cn.crt"
done

# A client that trusts the root must still be given the intermediate.
refute "a leaf alone does not verify: the chain file is required" \
  openssl verify -x509_strict -CAfile "$W/out/root.pem" "$W/leaf/tool-rehearsal01.crt"

# The cut is clean: nothing issued under the old self-signed CA is accepted.
openssl verify -CAfile "$W/out/root.pem" "$W/out/zenoh-ca.pem" >/dev/null 2>&1 || true
old=$W/out/old-self-signed.pem
openssl ecparam -name prime256v1 -genkey -noout -out "$W/out/old.key" 2>/dev/null
openssl req -new -x509 -key "$W/out/old.key" -days 3650 -subj "/O=$ORG/CN=$CA_CN" \
  -addext "basicConstraints=critical,CA:TRUE,pathlen:0" -out "$old" 2>/dev/null
refute "the old self-signed CA does not verify under the root (same name, different key)" \
  openssl verify -CAfile "$W/out/root.pem" "$old"

# Purposes, so a board certificate cannot serve and the router cannot enrol.
check "the router's certificate is good for sslserver" \
  openssl verify -x509_strict -purpose sslserver -CAfile "$W/out/root.pem" \
  -untrusted "$W/out/zenoh-ca.pem" "$W/leaf/$ROUTER.crt"
check "a board's certificate is good for sslclient" \
  openssl verify -x509_strict -purpose sslclient -CAfile "$W/out/root.pem" \
  -untrusted "$W/out/zenoh-ca.pem" "$W/leaf/kd240-0a1b2c3d4e5f6071.crt"
refute "a board's certificate is refused as a server" \
  openssl verify -x509_strict -purpose sslserver -CAfile "$W/out/root.pem" \
  -untrusted "$W/out/zenoh-ca.pem" "$W/leaf/kd240-0a1b2c3d4e5f6071.crt"

# The router's name, which must equal the clients' locator host exactly.
if openssl x509 -in "$W/leaf/$ROUTER.crt" -noout -ext subjectAltName | grep -q "DNS:$ROUTER"; then
  ok "the router's SAN carries $ROUTER"
else
  bad "the router's SAN is missing $ROUTER"
fi

# No private key may ever appear in what the sidecar is given.
refute "no private key in the root, the issuing CA or the router's chain" \
  grep -rlE 'BEGIN (EC |RSA )?PRIVATE KEY' "$W/leaf/$ROUTER.chain" \
  "$W/out/zenoh-ca.pem" "$W/out/root.pem"

# --- the chain against the mesh's own TLS stack -----------------------------
# A verifier that trusts the ROOT alone must accept a leaf that presents the
# intermediate, and must still refuse a foreign CA and a missing client
# certificate. That is zenohd's rustls, not openssl, so it is checked here.
ZENOH_IMAGE=${ZENOH_IMAGE:-eclipse/zenoh:1.10.1}
zport=${MESH_PKI_TLS_PORT:-27447}
zenohd=${ZENOHD:-$(command -v zenohd || true)}
conf=$(cd "$(dirname "$0")/.." && pwd)/deploy/zenoh/mtls/zenohd.json5

tls_dir=$W/router-tls
mkdir -p "$tls_dir"
# What the sidecar is given: the chain to present, the root to verify clients
# with, and (here only) the server key.
cp "$W/leaf/$ROUTER.chain" "$tls_dir/cert"
cp "$W/out/root.pem" "$tls_dir/ca"
cp "$W/leaf/$ROUTER.key" "$tls_dir/key"

if [[ ! -f "$conf" ]]; then
  echo "  SKIP  the router config is not on this branch ($conf)"
elif [[ -z "$zenohd" ]] && ! docker info >/dev/null 2>&1; then
  echo "  SKIP  mutual TLS against a real zenohd: no zenohd and no docker"
  echo "        (set ZENOHD=/path/to/zenohd, or start docker)"
else
  # The live config listens on 0.0.0.0:7447 and reads /etc/mesh/tls. A local
  # zenohd gets this rehearsal's own paths and loopback -- on both address
  # families, because a client given `tls/localhost` tries only the first
  # address resolved -- while in a container the paths and the port are the
  # ones the mount and `-p` provide.
  zconf=$W/out/zenohd.json5
  if [[ -n "$zenohd" ]]; then
    listen="\"tls/127.0.0.1:$zport\", \"tls/[::1]:$zport\""
    certs=$tls_dir
  else
    listen="\"tls/0.0.0.0:7447\""
    certs=/etc/mesh/tls
  fi
  sed -e "s#\"tls/0.0.0.0:7447\"#$listen#" -e "s#/etc/mesh/tls#$certs#g" "$conf" > "$zconf"
  if [[ -n "$zenohd" ]]; then
    "$zenohd" -c "$zconf" >"$W/out/zenohd.log" 2>&1 &
    zpid=$!
    stop_router () { kill "$zpid" 2>/dev/null || true; wait "$zpid" 2>/dev/null || true; }
  else
    docker rm -f mw-mesh-pki-router >/dev/null 2>&1 || true
    docker run -d --name mw-mesh-pki-router -p "127.0.0.1:$zport:7447" \
      -v "$zconf:/etc/mesh/conf/zenohd.json5:ro" -v "$tls_dir:/etc/mesh/tls:ro" \
      "$ZENOH_IMAGE" -c /etc/mesh/conf/zenohd.json5 >/dev/null
    stop_router () { docker logs mw-mesh-pki-router >"$W/out/zenohd.log" 2>&1 || true
                     docker rm -f mw-mesh-pki-router >/dev/null 2>&1 || true; }
  fi
  trap stop_router EXIT
  for _ in $(seq 60); do
    (exec 3<>"/dev/tcp/127.0.0.1/$zport") 2>/dev/null && break
    sleep 1
  done

  # `handshake [<leaf> <key> [<intermediate>]]`: one TLS 1.3 connection,
  # staying open a second so a post-handshake alert (TLS 1.3 sends the
  # client-certificate verdict after the handshake) is read. The
  # intermediate goes in --cert_chain, not in the --cert file: s_client sends
  # only the first certificate of --cert, so leaving it out is what a client
  # that presents no chain looks like.
  handshake () {
    local args=(-tls1_3 -connect "127.0.0.1:$zport" -servername "$ROUTER"
                -CAfile "$W/out/root.pem" -verify_return_error)
    [[ -n "${1:-}" ]] && args+=(-cert "$1" -key "$2")
    [[ -n "${3:-}" ]] && args+=(-cert_chain "$3")
    sleep 1 | timeout 10 openssl s_client "${args[@]}" 2>&1 || true
  }
  refused () { grep -qiE "unknown ca|certificate required|alert|handshake failure" <<<"$1"; }
  accepted () { # the handshake finished and the router did not alert
    grep -q "Verify return code: 0" <<<"$1" && grep -q TLSv1.3 <<<"$1" &&
      ! grep -qi alert <<<"$1"
  }

  if ! (exec 3<>"/dev/tcp/127.0.0.1/$zport") 2>/dev/null; then
    bad "zenohd did not listen on $zport with the three-layer chain"
    tail -5 "$W/out/zenohd.log" 2>/dev/null
  else
    ok "zenohd accepts the three-layer chain and the root as its client CA"
    out=$(handshake "$W/leaf/tool-rehearsal01.crt" "$W/leaf/tool-rehearsal01.key" \
                    "$W/out/zenoh-ca.pem")
    if accepted "$out"; then
      ok "mutual TLS: a leaf that presents the intermediate is accepted, both sides \
trusting the root alone"
    else
      bad "mutual TLS with the operator's chain"
      grep -iE "alert|error|verify" <<<"$out" | head -3
    fi

    # The TLS-layer counterpart of "a leaf alone does not verify": without the
    # intermediate the router cannot reach the root it trusts.
    out=$(handshake "$W/leaf/tool-rehearsal01.crt" "$W/leaf/tool-rehearsal01.key")
    if refused "$out"; then
      ok "mutual TLS: a leaf sent without the intermediate is refused"
    else
      bad "a leaf without the intermediate was accepted"
    fi

    # A certificate from the old self-signed CA: the right name, the wrong root.
    foreign=$W/leaf/foreign
    openssl ecparam -name prime256v1 -genkey -noout -out "$foreign.key" 2>/dev/null
    openssl req -new -key "$foreign.key" -subj "/CN=tool-rehearsal01" -out "$foreign.csr" 2>/dev/null
    printf 'extendedKeyUsage=clientAuth\nbasicConstraints=critical,CA:FALSE\n' > "$foreign.ext"
    openssl x509 -req -in "$foreign.csr" -CA "$old" -CAkey "$W/out/old.key" \
      -CAcreateserial -days 1 -extfile "$foreign.ext" -out "$foreign.crt" 2>/dev/null
    out=$(handshake "$foreign.crt" "$foreign.key" "$old")
    if refused "$out"; then
      ok "mutual TLS: a certificate from another CA is refused (unknown ca)"
    else
      bad "a certificate from another CA was accepted"
      grep -iE "alert|error" <<<"$out" | head -3
    fi

    out=$(handshake)
    if refused "$out"; then
      ok "mutual TLS: a connection with no client certificate is refused"
    else
      bad "a connection with no client certificate was accepted"
      grep -iE "alert|error" <<<"$out" | head -3
    fi
  fi
  stop_router
  trap - EXIT
fi

# --- the router's own key: RSA, in a token, and what serves with it --------
# In production the router's key is an RSA key inside the Wyse's TPM, in its
# own token, and HAProxy serves with it through OpenSSL 3's pkcs11-provider.
# RSA rather than EC because the provider cannot sign with a token EC key at
# all (it fails in EVP_DigestSignUpdate and then segfaults: CKM_ECDSA has no
# multi-part form), and 2048 because that is all the Wyse's Nuvoton TPM does
# -- TPM2_TestParms says rsa3072 and rsa4096 are unsupported.
#
# What is rehearsed here is the middleware half: the key really is on a token
# and really is non-extractable, and `mw-pki server` really issues an RSA
# leaf under the issuing CA that chains to the root. The HAProxy half needs
# haproxy >= 3.3 and pkcs11-provider, so it runs only where both are present
# and says so when they are not; homelab-flux gates it on every PR
# (its mesh check.sh and provision-test.sh).
softhsm2-util --init-token --free --label mesh-router \
  --pin "$(<"$W/pins/edge-user.pin")" --so-pin "$(<"$W/pins/edge-so.pin")" >/dev/null

have () { command -v "$1" >/dev/null 2>&1; }
provider=""
for pp in "${PKCS11_PROVIDER_SO:-}" \
          /usr/lib/x86_64-linux-gnu/ossl-modules/pkcs11.so \
          /usr/lib64/ossl-modules/pkcs11.so /usr/lib/ossl-modules/pkcs11.so; do
  [[ -n "$pp" ]] && [[ -e "$pp" ]] && provider=$pp && break
done
if [[ -z "$provider" ]] && command -v nix >/dev/null; then
  pr=$(nix build --no-link --print-out-paths nixpkgs#pkcs11-provider 2>/dev/null | head -1) || true
  [[ -n "${pr:-}" ]] && [[ -e "$pr/lib/ossl-modules/pkcs11.so" ]] && provider=$pr/lib/ossl-modules/pkcs11.so
fi
if ! have pkcs11-tool && command -v nix >/dev/null; then
  op=$(nix build --no-link --print-out-paths nixpkgs#opensc 2>/dev/null | head -1) || true
  [[ -n "${op:-}" ]] && export PATH="$op/bin:$PATH"
fi

if have pkcs11-tool; then
  # No --private and no --sensitive: the defaults already give `sensitive,
  # always sensitive, never extractable, local`, and --private would also set
  # CKA_PRIVATE on the public half, hiding it from a label lookup.
  pkcs11-tool --module "$module" --token-label mesh-router --login \
    --pin "$(<"$W/pins/edge-user.pin")" --keypairgen --key-type rsa:2048 \
    --label router --id 01 --usage-sign >/dev/null 2>&1
  attrs=$(pkcs11-tool --module "$module" --token-label mesh-router --login \
    --pin "$(<"$W/pins/edge-user.pin")" --list-objects --type privkey 2>/dev/null)
  if grep -q "never extractable" <<<"$attrs" && grep -q "always sensitive" <<<"$attrs"; then
    ok "the router's RSA-2048 key is on the token, never extractable"
  else
    bad "the router's key is extractable or not sensitive: $attrs"
  fi
else
  echo "  skip  the token router key (no pkcs11-tool)"
fi

# The request for the router's key. Through pkcs11-provider where it exists,
# which is the production path; otherwise a software RSA key, which still
# exercises mw-pki's side of it.
if [[ -n "$provider" ]] && have pkcs11-tool; then
  cat > "$W/pkcs11.cnf" <<EOF
openssl_conf = openssl_init
[openssl_init]
providers = provider_sect
[provider_sect]
default = default_sect
pkcs11 = pkcs11_sect
[default_sect]
activate = 1
[pkcs11_sect]
module = $provider
pkcs11-module-path = $module
activate = 1
EOF
  # The exit status is ignored on purpose: openssl writes a complete request
  # and then crashes in OPENSSL_cleanup tearing the PKCS#11 session down,
  # inside the module. The verify below is the property that matters.
  OPENSSL_CONF=$W/pkcs11.cnf openssl req -new \
    -key "pkcs11:token=mesh-router;object=router;type=private?pin-source=file:$W/pins/edge-user.pin" \
    -sha256 -subj "/O=$ORG/CN=$ROUTER" -out "$W/leaf/router-rsa.csr" >/dev/null 2>&1 || true
  if [[ -s "$W/leaf/router-rsa.csr" ]]; then
    check "the token's RSA key signed its own request (pkcs11-provider)" \
      openssl req -in "$W/leaf/router-rsa.csr" -noout -verify
  else
    bad "pkcs11-provider produced no request for the token's RSA key"
  fi
else
  echo "  skip  the request through pkcs11-provider (not installed); using a software RSA key"
  openssl genrsa -out "$W/leaf/router-rsa.key" 2048 2>/dev/null
  openssl req -new -key "$W/leaf/router-rsa.key" -sha256 -subj "/O=$ORG/CN=$ROUTER" \
    -out "$W/leaf/router-rsa.csr" 2>/dev/null
fi

# mw-pki signs it. This is the property the cluster's provisioning Job needs:
# `server` takes an RSA request, while `client` still takes P-256 only.
if "$mwpki" server --key zenoh-ca "$W/out/zenoh-ca.pem" "$W/leaf/router-rsa.csr" \
     "$W/leaf/router-rsa.crt" "$ROUTER" mesh-zenohd.mesh.svc.cluster.local >/dev/null 2>&1
then
  ok "mw-pki issued the router's RSA leaf under the issuing CA"
else
  bad "mw-pki refused the router's RSA request"
fi
check "the router's RSA leaf verifies as a server under the root" \
  openssl verify -x509_strict -purpose sslserver -CAfile "$W/out/root.pem" \
  -untrusted "$W/out/zenoh-ca.pem" "$W/leaf/router-rsa.crt"
if openssl x509 -in "$W/leaf/router-rsa.crt" -noout -text | grep -q "Public Key Algorithm: rsaEncryption"; then
  ok "the leaf carries the RSA key, signed by the token's P-256 issuing CA"
else
  bad "the router's leaf is not an RSA leaf"
fi
# A board or an operator still may not hand in an RSA key.
refute "an RSA request is refused for a client certificate" \
  "$mwpki" client --key zenoh-ca "$W/out/zenoh-ca.pem" "$W/leaf/router-rsa.csr" \
  tool-rsa-attempt "$W/leaf/tool-rsa.crt"

echo
if [[ "$fail" -eq 0 ]]; then
  echo "mesh-pki rehearsal: PASS"
else
  echo "mesh-pki rehearsal: FAIL"
fi
exit "$fail"
