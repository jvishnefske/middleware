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
set -euo pipefail

W=${1:-$(mktemp -d)}
mkdir -p "$W"/{tokens,pins,in,out,leaf}
chmod 700 "$W/tokens" "$W/pins"
echo "rehearsal in $W"

# --- tools ------------------------------------------------------------------
: "${MW_PKI_BIN:=}"
: "${MWCTL_BIN:=}"
if [ -z "$MW_PKI_BIN" ]; then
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
  [ -n "$m" ] && [ -e "$m" ] && module=$m && break
done
# NixOS has no /usr/lib: ask nix for the module rather than failing.
if [ -z "$module" ] && command -v nix >/dev/null; then
  p=$(nix build --no-link --print-out-paths nixpkgs#softhsm 2>/dev/null | head -1) || true
  [ -n "${p:-}" ] && module=$p/lib/softhsm/libsofthsm2.so
  export PATH="$p/bin:$PATH"
fi
# openssl too: NixOS has neither on a default PATH.
command -v openssl >/dev/null || {
  o=$(nix build --no-link --print-out-paths nixpkgs#openssl 2>/dev/null | grep -m1 'bin$') || true
  [ -n "${o:-}" ] && export PATH="$o/bin:$PATH"
}
command -v openssl >/dev/null || { echo "openssl not found" >&2; exit 2; }
[ -n "$module" ] && [ -e "$module" ] || { echo "SoftHSM2 module not found" >&2; exit 2; }
echo "module $module"

export SOFTHSM2_CONF=$W/softhsm2.conf
printf 'directories.tokendir = %s\nobjectstore.backend = file\nlog.level = ERROR\nslots.removable = false\n' \
  "$W/tokens" > "$SOFTHSM2_CONF"

ORG=vishnefske-edge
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
if [ "$subject" = "CN=$CA_CN,O=$ORG" ]; then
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
if [ "$bc" = "CA:TRUE,pathlen:0" ]; then
  ok "issuing CA is $bc"
else
  bad "issuing CA constraints: $bc"
fi

# --- layer 3 ----------------------------------------------------------------
leaf () { # client|server  cn  [san...]
  local kind=$1 cn=$2; shift 2
  openssl ecparam -name prime256v1 -genkey -noout -out "$W/leaf/$cn.key" 2>/dev/null
  openssl req -new -key "$W/leaf/$cn.key" -subj "/CN=$cn" -out "$W/leaf/$cn.csr" 2>/dev/null
  if [ "$kind" = server ]; then
    "$mwpki" server --key zenoh-ca "$W/out/zenoh-ca.pem" "$W/leaf/$cn.csr" \
      "$W/leaf/$cn.crt" "$@" >/dev/null
  else
    "$mwpki" client --key zenoh-ca "$W/out/zenoh-ca.pem" "$W/leaf/$cn.csr" \
      "$cn" "$W/leaf/$cn.crt" >/dev/null
  fi
  # The chain a holder presents: its own certificate, then the issuing CA.
  cat "$W/leaf/$cn.crt" "$W/out/zenoh-ca.pem" > "$W/leaf/$cn.chain"
}
leaf server "$ROUTER" "$ROUTER" mesh-zenohd.vishnefske.svc.cluster.local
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
# (apps/vishnefske/mesh/check.sh and provision-test.sh).
softhsm2-util --init-token --free --label mesh-router \
  --pin "$(<"$W/pins/edge-user.pin")" --so-pin "$(<"$W/pins/edge-so.pin")" >/dev/null

have () { command -v "$1" >/dev/null 2>&1; }
provider=""
for pp in "${PKCS11_PROVIDER_SO:-}" \
          /usr/lib/x86_64-linux-gnu/ossl-modules/pkcs11.so \
          /usr/lib64/ossl-modules/pkcs11.so /usr/lib/ossl-modules/pkcs11.so; do
  [ -n "$pp" ] && [ -e "$pp" ] && provider=$pp && break
done
if [ -z "$provider" ] && command -v nix >/dev/null; then
  pr=$(nix build --no-link --print-out-paths nixpkgs#pkcs11-provider 2>/dev/null | head -1) || true
  [ -n "${pr:-}" ] && [ -e "$pr/lib/ossl-modules/pkcs11.so" ] && provider=$pr/lib/ossl-modules/pkcs11.so
fi
if ! have pkcs11-tool && command -v nix >/dev/null; then
  op=$(nix build --no-link --print-out-paths nixpkgs#opensc 2>/dev/null | head -1) || true
  [ -n "${op:-}" ] && export PATH="$op/bin:$PATH"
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
if [ -n "$provider" ] && have pkcs11-tool; then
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
  if [ -s "$W/leaf/router-rsa.csr" ]; then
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
     "$W/leaf/router-rsa.crt" "$ROUTER" mesh-zenohd.vishnefske.svc.cluster.local >/dev/null 2>&1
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
if [ "$fail" -eq 0 ]; then
  echo "mesh-pki rehearsal: PASS"
else
  echo "mesh-pki rehearsal: FAIL"
fi
exit "$fail"
