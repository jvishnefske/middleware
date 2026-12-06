# The mesh PKI, in three layers

Status: the model, the chain and the verifiers are implemented and gated in CI
(`scripts/mesh-pki-rehearsal.sh`, job `mesh-pki`). The production ceremony has
**not** been run; it needs John's go-ahead, and [section 4a](#4a-the-ceremony-as-an-ordered-list)
is the ordered list of commands for it. Nothing is enrolled on the mesh yet, so
switching trust anchors is a clean cut, not a migration.

This replaces the single-tier arrangement of [pki-ceremony.md](pki-ceremony.md),
where one self-signed CA on a token signed every leaf.

## 1. The layers

| Layer | Key | Lives in | Certificate | Signs |
|---|---|---|---|---|
| Root | EC P-384, non-extractable | a SoftHSM2 token kept **offline** on `equus`, used only from an air-gapped ceremony container | self-signed, `CA:TRUE pathlen:1`, 20 y | the issuing CA, and nothing else |
| Issuing CA | EC P-256, non-extractable, label `zenoh-ca` | the Wyse's TPM (`tpm2-pkcs11` token `edge-ca`, store `/persist/edge-ca/tpm2-pkcs11`) | signed by the root, `CA:TRUE pathlen:0`, `serverAuth,clientAuth`, 10 y | every leaf |
| Leaves | EC P-256, where they live | boards: SecureChip; operators: `mwctl key new --pkcs11`; the router: its own token `mesh-router` | signed by the issuing CA, `CA:FALSE`, 1 EKU | nothing |

**Clients trust the root alone.** A leaf is therefore accepted only when it is
presented together with the issuing CA, so every holder's `cert` file is a
chain: its own certificate, then `zenoh-ca`. `ca` is the root.

`pathlen:1` on the root and `pathlen:0` on the issuing CA mean the hierarchy is
exactly this deep: the issuing CA cannot mint another CA.

**Only CSRs travel.** No private key is ever copied, including the issuing CA's:
the root certifies it from a certification request made on the Wyse
(`mw-pki csr`), which is also the proof the TPM holds the private half.

## 2. What signs what, and with which tool

    mwctl key new --pkcs11 <LABEL>        generate a key in a token (never leaves it)
    mw-pki csr --key <LABEL> [--org O] CN OUT
                                          a request for that token key -- the air gap
    ceremony init-root ...                the offline root (P-384, pathlen 1), on equus
    ceremony sign-csr  ...                the root certifies the issuing CA (pathlen 0)
    mw-pki client|server --key zenoh-ca <CA.crt> <CSR> ...
                                          leaves, signed through the TPM

`ceremony` is the trusted-infrastructure demo's tool (`~/src/tid-stack`,
`crates/ceremony`). It is used rather than `mw-pki` for the root because
`mw-pki` signs through `middleware::secure_chip::SecureChip`, which is **P-256
and SHA-256 only**, and the root is P-384. `ceremony` signs P-384/SHA-384
through `cryptoki` and is already CSR-in/certificate-out, which is exactly the
shape of layer 1 → layer 2.

`mw-pki client` and `mw-pki server` need **no change** for the extra layer.
They check that `CA.crt` is a certificate *of the token's key*, and a
root-signed issuing-CA certificate still is; only the chain the holder is given
grows by one. There is a test for precisely this
(`leaves_are_issued_under_a_root_signed_issuing_ca`).

### Do not use OpenSSL's PKCS#11 provider

`openssl req`/`x509 -req` with a token key through OpenSSL 3's
`pkcs11-provider` does not work. On openssl 3.6.5 with pkcs11-provider 1.2.0 it
fails in `EVP_DigestSignUpdate` ("provider signature failure ... PKCS11 ECDSA
Implementation") and then **segfaults**; older notes in
[pki-ceremony.md](pki-ceremony.md) record `x509 -req` reporting "operation not
supported for this keytype". Everything here signs through `cryptoki` instead.

### Confirm the TPM key first

`mwctl` and `mw-pki` find a token key by `CKA_LABEL` **on a public-key object**
(`mwctl::pkcs11`, `has_key`).

**Done, 2026-12-05: the Wyse's `zenoh-ca` is found.** This was the one open
question before the ceremony, and it is answered. A glibc-dynamic `mwctl` was
copied to `/tmp` on the Wyse, run read-only against the live token, and
removed:

    ### zenoh-ca
    signing with Pkcs11Signer(p256 key 'zenoh-ca' in token 'edge-ca') via .../libtpm2_pkcs11.so
    02e95bb2cf2cd36b8c6757c26ed2e1788b90ef951350d2d375daa350a337d40fe6
    ### ca (the NATS CA, control)      -> 0248ba9b67c2...  found
    ### no-such-key (negative control) -> no key labelled 'no-such-key'  (exit 6)

So `tpm2_ptool addkey --key-label zenoh-ca` *does* create a public-key object
carrying that label, and `mw-pki csr` will find it. The negative control
shows the lookup really would have failed had it not. (The caveat stands for
keys made by `pkcs11-tool --keypairgen`, which is a different path and is not
used for either CA key.)

To re-check it at any time, on the Wyse:

    sudo -n env TPM2_PKCS11_STORE=/persist/edge-ca/tpm2-pkcs11 \
      TPM2_PKCS11_TCTI=device:/dev/tpmrm0 \
      PKCS11_MODULE=<libtpm2_pkcs11.so> PKCS11_TOKEN=edge-ca \
      PKCS11_PIN="$(cat /persist/secrets/edge-ca.pin)" \
      mwctl key pub --pkcs11 zenoh-ca

`mwctl` is not in the Wyse's system closure; the copy above came from a
`cargo build --release -p mwctl` on another NixOS box whose glibc store path
the Wyse also has. A static musl build will *not* work -- `cryptoki`
`dlopen()`s the PKCS#11 module.

## 3. Rehearsal

`scripts/mesh-pki-rehearsal.sh [DIR]` builds the whole hierarchy with throwaway
keys and asserts what has to be true: the request is self-signed and keeps the
CA's name; the issuing CA comes out `CA:TRUE pathlen:0`; the router, an
operator and a board all verify to the **root** through the issuing CA under
`openssl verify -x509_strict`; a leaf alone does *not* verify; a self-signed CA
with the same name does *not* verify under the root; a board's certificate is
refused as a server; and no private key appears in anything published.

It is CI job `mesh-pki`. The issuing CA's key really is on a PKCS#11 token
(SoftHSM there, the TPM in production) and really is non-extractable. The
root in CI is a software key, because a real root is generated inside an
offline token during a ceremony that by definition does not run in CI.

To rehearse the ceremony itself, including `ceremony init-root` and
`ceremony sign-csr` against throwaway SoftHSM tokens, build `ceremony` from
`~/src/tid-stack` (`cargo build --release -p ceremony`) and run the same steps
as section 4 with `--token`/`--pin-file` pointing into a temporary directory.
That rehearsal has been done: the root came out P-384 `pathlen:1` with
`always_sensitive`/`never_extractable` true, `sign-csr` produced the
`pathlen:0` issuing CA, and all three leaves verified to the root.

## 4. The production ceremony (needs John's go-ahead)

Nothing below has been run. No step writes to the mesh; the last two install
the new chain.

**Before the ceremony** -- confirm the TPM key as in section 2, and back up
what will be replaced:

    ssh j@192.168.1.143 'sudo -n cp -a /persist/edge-ca/zenoh/ca.crt \
        /persist/edge-ca/zenoh/ca.crt.self-signed.bak'

**On the Wyse: make the request for the TPM key.** Reads the token and the PIN
file; writes only a CSR. The private key does not move. `$ORG` below is the
organisation name the mesh's certificates carry; it is the deployment's to
choose and this repository does not name one (`ORG=example-edge` here, and
the two CA subjects are derived from it).

    ssh j@192.168.1.143 'ORG=example-edge; sudo -n env \
        TPM2_PKCS11_STORE=/persist/edge-ca/tpm2-pkcs11 \
        TPM2_PKCS11_TCTI=device:/dev/tpmrm0 \
        PKCS11_MODULE=<libtpm2_pkcs11.so> PKCS11_TOKEN=edge-ca \
        MW_PKI_PIN="$(cat /persist/secrets/edge-ca.pin)" \
        mw-pki csr --key zenoh-ca --org "$ORG" \
          "$ORG zenoh CA" /persist/edge-ca/zenoh/zenoh-ca.csr'

Copy it to the transfer-in directory on `equus` (and nothing else):

    ssh j@192.168.1.143 'sudo -n cat /persist/edge-ca/zenoh/zenoh-ca.csr' \
      | ssh j@192.168.1.190 'cat > ~/mesh-ceremony/in/zenoh-ca.csr'

**On equus, inside the air-gapped container.** The container runs with
`--network none`, a read-only root filesystem, `--cap-drop ALL`,
`--security-opt no-new-privileges`, and the script refuses to start if any
interface besides `lo` exists. PINs come from `/dev/urandom` into 0400 files
beside the token and are never printed.

    ORG=example-edge   # the same organisation name the request above carries

    # once: the offline root. Writes the token, the PIN files and root.pem.
    ceremony init-root --module <libsofthsm2.so> --token offline-root \
      --pin-file ~/mesh-ceremony/pins/root-user.pin \
      --subject "CN=$ORG mesh root CA,O=$ORG" \
      --days 7300 --out ~/mesh-ceremony/out/root.pem
    ceremony check-key --module <libsofthsm2.so> --token offline-root \
      --pin-file ~/mesh-ceremony/pins/root-user.pin --label root-ca

    # the root certifies the issuing CA. Reads in/zenoh-ca.csr, writes out/zenoh-ca.pem.
    ceremony sign-csr --root-module <libsofthsm2.so> --root-token offline-root \
      --root-pin-file ~/mesh-ceremony/pins/root-user.pin \
      --root-cert ~/mesh-ceremony/out/root.pem \
      --csr ~/mesh-ceremony/in/zenoh-ca.csr \
      --purpose infrastructure --days 3650 \
      --out ~/mesh-ceremony/out/zenoh-ca.pem

    openssl verify -x509_strict -CAfile ~/mesh-ceremony/out/root.pem \
      ~/mesh-ceremony/out/zenoh-ca.pem

The root token and its PINs stay on `equus`, offline. Only `root.pem` and
`zenoh-ca.pem` leave -- both public.

**Install the chain on the Wyse.** `edge-ca install-chain` does this, and
checks it first: that the root is self-signed, that the intermediate is signed
by it and is `CA:TRUE pathlen:0`, and that the intermediate is a certificate of
*this host's* `zenoh-ca` key. It backs up what it replaces and refuses to
overwrite an installed chain without `--force`.

    sudo edge-ca install-chain ~/zenoh-ca.pem ~/root.pem

It writes `/persist/edge-ca/zenoh/ca.crt` = issuing CA **then** root and
`/persist/edge-ca/zenoh/root.crt` = the root alone, both 0644.

**And in the cluster**, so the admin pod's `mw-pki` signs under the new chain:
`MW_PKI_CA` must point at the root-signed issuing CA, not the self-signed one.
Replacing the file is enough -- the deployment repository's own admin-tpm patch
mounts `/persist/edge-ca/zenoh/ca.crt` at `/etc/mw-pki/ca.crt`, and `mw-pki`
reads only its first PEM block -- but the pod holds the file open, so it must
be restarted.

## 4a. The ceremony, as an ordered list

Everything above, in the order to type it, with nothing left implicit. Three
shell variables stand for what the deployment chooses and this repository does
not name: `ORG` the organisation the certificates carry, `SITE` the DNS zone
the router is reachable in, and `NS` the cluster namespace. Set them once:

    ORG=example-edge SITE=example.com NS=mesh

Run the prerequisites first: they are four merges and one rebuild, and none of
them needs the ceremony.

**Prerequisites (not the ceremony).**

    # 1. middleware: `mw-pki server` must accept the router's RSA request.
    # 2. the image repository: the mesh-haproxy and mesh-pki images, with
    #    this repo's rev as the middleware input.
    # 3. the host repository: edge-ca (install-chain, the gids, the
    #    /persist/mesh-router store).
    # 4. the deployment repository: the mesh front end and the PKI Job.
    # Then, from the host repository -- this rebuilds the hosts and
    # preloads the two new images on the Wyse:
    ./scripts/deploy-site.sh

Check that it landed. `squat.ai/tpmrm` must read 4, and both images must be
present at the tag the deployment repository pins:

    kubectl get node wyse -o jsonpath='{.status.allocatable}' | tr ',' '\n' | grep tpmrm
    ssh j@192.168.1.143 'sudo k3s ctr -n k8s.io images ls -q | grep mesh-'

**Step 1 -- on the Wyse: confirm the key and back up what will be replaced.**
The key check is section 2; it was done on 2026-12-05 and found the key.

    ssh j@192.168.1.143 'sudo -n cp -a /persist/edge-ca/zenoh/ca.crt \
        /persist/edge-ca/zenoh/ca.crt.self-signed.bak'

**Step 2 -- make the issuing CA's certification request.** The private half
does not move; the request is self-signed by the TPM, which is the proof of
possession. `mw-pki` is not in the Wyse's system closure, but the admin pod
already has it, the TPM, the token store and the PIN, and its `/tmp` is a
writable emptyDir. `csr` only reads the store, so the read-only mount is fine:

    kubectl -n $NS exec deploy/admin -- sh -c \
      'mw-pki csr --key zenoh-ca --org $ORG \
         "$ORG zenoh CA" /tmp/zenoh-ca.csr >/dev/null \
       && cat /tmp/zenoh-ca.csr && rm -f /tmp/zenoh-ca.csr' > ~/zenoh-ca.csr

    openssl req -in ~/zenoh-ca.csr -noout -verify -subject -nameopt RFC2253
    # Certificate request self-signature verify OK
    # subject=CN=$ORG zenoh CA,O=$ORG

**Step 3 -- carry only the request to `equus`.**

    scp ~/zenoh-ca.csr j@192.168.1.190:~/mesh-ceremony/in/zenoh-ca.csr

**Step 4 -- on `equus`, inside the air-gapped container** (`--network none`,
read-only root, `--cap-drop ALL`, `--security-opt no-new-privileges`; the
script refuses to start if any interface besides `lo` exists). PINs come from
`/dev/urandom` into 0400 files beside the token and are never printed.

    # once, if the root does not exist yet
    ceremony init-root --module <libsofthsm2.so> --token offline-root \
      --pin-file ~/mesh-ceremony/pins/root-user.pin \
      --subject "CN=$ORG mesh root CA,O=$ORG" \
      --days 7300 --out ~/mesh-ceremony/out/root.pem
    ceremony check-key --module <libsofthsm2.so> --token offline-root \
      --pin-file ~/mesh-ceremony/pins/root-user.pin --label root-ca

    # every time: the root certifies the issuing CA
    ceremony sign-csr --root-module <libsofthsm2.so> --root-token offline-root \
      --root-pin-file ~/mesh-ceremony/pins/root-user.pin \
      --root-cert ~/mesh-ceremony/out/root.pem \
      --csr ~/mesh-ceremony/in/zenoh-ca.csr \
      --purpose infrastructure --days 3650 \
      --out ~/mesh-ceremony/out/zenoh-ca.pem

    openssl verify -x509_strict -CAfile ~/mesh-ceremony/out/root.pem \
      ~/mesh-ceremony/out/zenoh-ca.pem
    openssl x509 -in ~/mesh-ceremony/out/zenoh-ca.pem -noout -text \
      | grep -A1 'Basic Constraints'        # CA:TRUE, pathlen:0

The root token and its PINs stay on `equus`, offline. Only `root.pem` and
`zenoh-ca.pem` leave, and both are public.

**Step 5 -- carry the two certificates to the Wyse and install them.**

    scp j@192.168.1.190:~/mesh-ceremony/out/{root.pem,zenoh-ca.pem} ~/
    scp ~/root.pem ~/zenoh-ca.pem j@192.168.1.143:~/
    ssh j@192.168.1.143 'sudo -n edge-ca install-chain ~/zenoh-ca.pem ~/root.pem'

**Step 6 -- restart the admin pod**, which holds `ca.crt` open:

    kubectl -n $NS rollout restart deploy/admin
    kubectl -n $NS rollout status deploy/admin

That is the whole ceremony. Nothing after step 6 is manual.

### What then happens by itself

CronJob `mesh-pki-renew` runs at 04:17; the deployment repository's
`just mesh-pki` starts it now instead of waiting. On the first run after step 6 it:

1. sees that `ca.crt`'s first certificate is no longer self-signed and does
   verify under `root.crt`, so it stops waiting;
2. generates the router token's PIN into Secret `mesh-router-pin`, creates
   token `mesh-router` in `/persist/mesh-router/tpm2-pkcs11` and an RSA-2048
   key `router` in it (RSA because OpenSSL's pkcs11-provider cannot sign with
   a token EC key; 2048 because the Wyse's Nuvoton TPM does no more);
3. makes that key's certification request with `openssl req` through
   pkcs11-provider and has `mw-pki server --key zenoh-ca` sign it, with SANs
   `mesh.updates.$SITE`, `mesh-zenohd.$NS.svc` and
   `mesh-zenohd.$NS.svc.cluster.local`;
4. writes ConfigMap `zenohd-tls` -- `ca` = the root, `chain` = leaf + issuing
   CA, `key` = a PKCS#11 URI, no private key anywhere -- and rolls
   Deployment `mesh-zenohd`;
5. and from then on reissues once two thirds of the 90 days are gone.

The router pod's `haproxy` container then has its `crt` and its key URI, and
becomes Ready.

    kubectl -n $NS logs job/mesh-pki
    kubectl -n $NS get configmap zenohd-tls
    kubectl -n $NS get pods -l app=mesh-zenohd        # 2/2 Running

### Verifying it, from outside

The chain the router serves, and that it refuses an anonymous client:

    openssl s_client -tls1_3 -connect mesh.updates.$SITE:443 \
      -servername mesh.updates.$SITE -CAfile ~/root.pem </dev/null 2>&1 \
      | grep -E 'Certificate chain|^ [0-9] [si]:|Verify return code|certificate required'

Expect two certificates -- the router's then `$ORG zenoh CA` --
and, with no client certificate, `certificate required` on the first read.
`Verify return code: 0` against `root.pem` alone is the point: the root is the
only thing a client needs.

With an enrolled operator's directory `D` (`ca`, `cert`, `key`, where `cert`
is the leaf **followed by** the issuing CA -- `-cert` alone sends only the
first certificate, so the intermediate goes in `-cert_chain`):

    openssl s_client -tls1_3 -connect mesh.updates.$SITE:443 \
      -servername mesh.updates.$SITE \
      -CAfile D/ca -cert D/cert -key D/key -cert_chain D/cert </dev/null 2>&1 \
      | grep -E 'Verify return code|^depth='

Then the real thing -- a tool talking to an enrolled board over the mesh:

    mwctl --zenoh tls/mesh.updates.$SITE:443 --zenoh-tls-dir D \
      info --node <zid16>

`--node` is required: the ACL covers only `@mw/node/<id>/sys/...`, so a
`Target::Any` query gets nothing. A board is enrolled with
`mwctl enroll` (the admin server's `POST /api/enroll`) and needs no change
anywhere in the deployment repository; an **operator** also needs its `tool-<id>` CN
added to the deployment repository's mesh operator allowlist, in a PR, because the front end
admits operators by name.

### If it goes wrong

- `mesh-pki` still says `waiting for the root ceremony`: read the rest of the
  line. It names the file and the reason -- no `ca.crt`, still self-signed, no
  `root.crt`, or not signed by it.
- `mw-pki` says "the CA certificate is not for the token's key": `ca.crt`'s
  first block is not a certificate of `zenoh-ca`. `install-chain` checks this,
  so suspect a hand-edited file.
- the `haproxy` container will not start: `kubectl logs ... -c haproxy`. "is
  present but cannot be read or parsed" for `chain.pem.key` means the pkcs11
  provider is not active; a hang with no log line means the key URI lost its
  `pin-source`.
- nothing is wrong with the chain and the pod still will not start: check that
  the host repository's deploy script has run, i.e. that the two Nix-built
  images are on the node. `ErrImageNeverPull` says it has not.
- to start over: `ca.crt.self-signed.bak` is beside `ca.crt`, the root token
  on `equus` is untouched, and nothing is enrolled, so a second ceremony costs
  only the typing.

## 5. The verifiers, and the rule they now implement

Four verifiers used to accept a chain of **exactly two** certificates and to
require the CA to be **self-signed and the leaf's direct issuer**. All four
now take either arrangement. They are done, with tests:

- `posix-node/src/cert.rs` -- `install`
- `src/mtls_lite/identity.rs` -- `Identity::install` / `check`
- `src/mtls_lite/tls.rs` -- `MeshVerifier::verify_certificate`
- `tests/hil/provision.py` -- `check_chain`, `pinned_ca_sha256`

**The rule.** The chain a holder presents is its leaf and **at most one**
intermediate; the trust anchor is separate (the `ca` file, or the last
certificate of an install body). Then:

- the leaf is signed by the intermediate when there is one, and by the
  anchor when there is not;
- the intermediate is signed by the anchor;
- the anchor verifies under its **own** key when it names itself as its
  issuer -- a root does, and so did the single tier's CA -- but being
  self-signed is not required: nothing stands above the anchor, so it is
  trusted as installed, while the path from the leaf up to it never is;
- the intermediate and the anchor must be `CA:TRUE` and the leaf must not
  be;
- three certificates below the anchor, or none, are refused: with
  `pathlen:1` the hierarchy is exactly this deep.

Each refusal says which link failed (`IdentityError::LeafSignature` /
`IntermediateSignature` / `AnchorSignature` on boards, a logged line on the
Linux node, the openssl error in `provision.py`).

`src/mtls_lite/x509.rs` also takes P-384 with ecdsa-with-SHA384 now, and the
`mtls-lite` feature pulls in `p384` (and embedded-tls's `p384`): a board that
trusts the root has to check the issuing CA's signature by it, and that is
the one signature in the mesh above the P-256 profile.

Trust is pinned as a single hash (`MW_PKI_CA` / `MW_MESH_CA_SHA256`), and it
is the **anchor's**: `pinned_ca_sha256` takes the **last** certificate of
`MW_PKI_CA`, so the production file (`ca.crt`, the issuing CA then the root)
pins the root. `check_chain` compares the pin against the anchor it is
given, never against the issuing CA.
