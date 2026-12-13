//! A three-layer test PKI, minted in process with `rcgen`.
//!
//! The dev shell has **no openssl and no softhsm** (`scripts/zenoh-e2e.sh`
//! needs both and so cannot be a `#[test]`), so nothing here shells out:
//! the whole hierarchy is produced by `rcgen` 0.14 in a few milliseconds.
//! The shapes follow `tools/mw-pki` and `docs/pki-three-layer.md`, so that
//! a certificate this module mints is the same *kind* of certificate the
//! real tool issues; what it does not reproduce is the air gap (`mw-pki`
//! keeps the issuing CA's key on a PKCS#11 token and the root offline),
//! because a test rig has no ceremony. It is the same approach as
//! aluda's `crates/aluda-hil/tests/support/pki.rs`, ported here.
//!
//! ```text
//!   root        EC P-384, self-signed, CA:TRUE pathlen:1
//!     └── issuing CA   EC P-256, root-signed, CA:TRUE pathlen:0, EKU serverAuth+clientAuth
//!           ├── router leaf    CN localhost, SAN DNS:localhost + IP:127.0.0.1, EKU serverAuth
//!           ├── idp leaf       CN localhost, SAN DNS:localhost + IP:127.0.0.1, EKU serverAuth
//!           ├── operator leaf  CN tool-<id>,                     EKU clientAuth
//!           └── node leaf      CN kd240-<16 hex>,                EKU clientAuth
//! ```
//!
//! Three details are load-bearing and each has cost a failed handshake
//! somewhere:
//!
//! * **the router's SANs.** `middleware::zenoh::tls_endpoint` sets
//!   `verify_name_on_connect=true` on every `tls/` endpoint, and the rig
//!   connects to `tls/127.0.0.1:<port>`, so the certificate is verified
//!   against the *IP*. A CN alone is not enough; `IP:127.0.0.1` must be in
//!   the SAN list.
//! * **the chain in `cert`.** Every holder presents leaf **then** issuing
//!   CA, concatenated, because the parties trust the root alone. A leaf on
//!   its own is refused by the router as `UnknownIssuer` — the rule
//!   `docs/wsgw.md` §3 states for `MW_ZENOH_TLS_DIR`.
//! * **`authorityKeyIdentifier` on the leaves.** With two CAs above a leaf
//!   it is what tells a verifier which of them signed it; strict verifiers
//!   refuse a leaf without it.
//!
//! Each party gets a directory holding exactly `ca`, `cert` and `key` —
//! the layout `mwctl::zlink::tls_from_dir` requires and the one
//! `MW_ZENOH_TLS_DIR` is documented to hold.

use std::net::IpAddr;
use std::path::{Path, PathBuf};

use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa,
    Issuer, KeyPair, KeyUsagePurpose, SanType,
};

/// One holder's credentials directory.
#[derive(Debug, Clone)]
pub struct Party {
    /// The directory holding `ca`, `cert`, `key`.
    pub dir: PathBuf,
    /// The leaf's common name — which is also what the router's ACL pins,
    /// so a test that asserts on an authorisation decision asserts on
    /// this string.
    pub cn: String,
}

/// A whole minted hierarchy.
#[derive(Debug, Clone)]
pub struct Pki {
    /// The root certificate, PEM. This is what every party's `ca` holds.
    pub root_pem: String,
    /// The issuing CA certificate, PEM (the second block of every `cert`).
    pub issuing_pem: String,
    /// The router's credentials (CN `localhost`, SAN `IP:127.0.0.1`).
    pub router: Party,
    /// The identity provider's HTTPS credentials, the same shape as the
    /// router's: `scripts/demo/idp.py` serves HTTPS only, and the rig
    /// reaches it at `https://127.0.0.1:<port>`, so the address is in the
    /// SAN list. Its `ca` is the root, which is `MW_AUTH_CA`.
    pub idp: Party,
    /// The operator's credentials: the identity `mw-wsgw` and `mwctl`
    /// present. Its CN is what the `router` module substitutes into the
    /// shipped ACL's `tool` subject.
    pub tool: Party,
    /// The node's credentials (CN `kd240-<16 lowercase hex>`).
    pub node: Party,
}

/// The CN the router's certificate carries. `localhost` rather than an
/// address because that is what `scripts/zenoh-pki.sh server` issues; the
/// IP is in the SAN list, which is the part verification uses.
pub const ROUTER_CN: &str = "localhost";

fn dn(cn: &str) -> DistinguishedName {
    let mut d = DistinguishedName::new();
    d.push(DnType::CommonName, cn);
    d
}

fn err(what: &'static str) -> impl Fn(rcgen::Error) -> String {
    move |e: rcgen::Error| format!("{what}: {e}")
}

/// Writes `ca`, `cert` and `key` into `dir`, creating it.
///
/// `cert` is `leaf` then `chain`, concatenated in that order; passing an
/// empty `chain` is how [`without_intermediate`]'s shape is produced.
fn write_party(
    dir: &Path,
    cn: &str,
    leaf: &str,
    chain: &str,
    key: &str,
    ca: &str,
) -> Result<Party, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let write = |name: &str, body: &str| {
        std::fs::write(dir.join(name), body).map_err(|e| format!("{}/{name}: {e}", dir.display()))
    };
    write("ca", ca)?;
    write("cert", &format!("{leaf}{chain}"))?;
    write("key", key)?;
    Ok(Party {
        dir: dir.to_path_buf(),
        cn: cn.to_owned(),
    })
}

/// Mints a fresh hierarchy under `dir`, with the operator CN `tool_cn` and
/// the node CN `node_cn`.
///
/// The three parties land in `dir/router`, `dir/tool` and `dir/node`.
///
/// # Errors
///
/// A string describing the step that failed; nothing here depends on the
/// environment or on a network, so a failure is a programming error rather
/// than a flake.
pub fn mint(dir: &Path, tool_cn: &str, node_cn: &str) -> Result<Pki, String> {
    // The offline root: P-384, self-signed, allowed exactly one CA below
    // it. P-384 only here — `docs/pki-three-layer.md` has every leaf and
    // the issuing CA on P-256, and a board that trusts the root still has
    // to verify one P-384/SHA-384 signature.
    let root_key =
        KeyPair::generate_for(&rcgen::PKCS_ECDSA_P384_SHA384).map_err(err("root key"))?;
    let mut root_params = CertificateParams::new(Vec::new()).map_err(err("root params"))?;
    root_params.distinguished_name = dn("mw-wsgw test root CA");
    root_params.is_ca = IsCa::Ca(BasicConstraints::Constrained(1));
    root_params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let root = root_params
        .clone()
        .self_signed(&root_key)
        .map_err(err("root certificate"))?;

    // The issuing CA: P-256, root-signed, no CA below it, both EKUs
    // because it certifies the router as well as the two clients.
    let issuing_key =
        KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).map_err(err("CA key"))?;
    let mut ca_params = CertificateParams::new(Vec::new()).map_err(err("CA params"))?;
    ca_params.distinguished_name = dn("mw-wsgw test issuing CA");
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    ca_params.extended_key_usages = vec![
        ExtendedKeyUsagePurpose::ServerAuth,
        ExtendedKeyUsagePurpose::ClientAuth,
    ];
    ca_params.use_authority_key_identifier_extension = true;
    let issuing = ca_params
        .clone()
        .signed_by(&issuing_key, &Issuer::from_params(&root_params, &root_key))
        .map_err(err("issuing CA certificate"))?;

    let root_pem = root.pem();
    let issuing_pem = issuing.pem();
    let ca_issuer = Issuer::from_params(&ca_params, &issuing_key);

    let leaf = |name: &str, cn: &str, eku: ExtendedKeyUsagePurpose, sans: Vec<SanType>| {
        let key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).map_err(err("leaf key"))?;
        let mut params = CertificateParams::new(Vec::new()).map_err(err("leaf params"))?;
        params.distinguished_name = dn(cn);
        params.is_ca = IsCa::ExplicitNoCa;
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![eku];
        params.subject_alt_names = sans;
        // Two CAs above a leaf: this is what says which one signed it.
        params.use_authority_key_identifier_extension = true;
        let cert = params
            .signed_by(&key, &ca_issuer)
            .map_err(err("leaf certificate"))?;
        write_party(
            &dir.join(name),
            cn,
            &cert.pem(),
            &issuing_pem,
            &key.serialize_pem(),
            &root_pem,
        )
    };

    let loopback: IpAddr = "127.0.0.1".parse().map_err(|e| format!("loopback: {e}"))?;
    let loopback_sans = || -> Result<Vec<SanType>, String> {
        Ok(vec![
            SanType::DnsName(
                ROUTER_CN
                    .to_owned()
                    .try_into()
                    .map_err(|e| format!("SAN {ROUTER_CN}: {e}"))?,
            ),
            // Load-bearing: the rig connects by address, and both
            // `verify_name_on_connect=true` (the router) and an HTTPS
            // client (the provider) check the SANs.
            SanType::IpAddress(loopback),
        ])
    };
    let router = leaf(
        "router",
        ROUTER_CN,
        ExtendedKeyUsagePurpose::ServerAuth,
        loopback_sans()?,
    )?;
    let idp = leaf(
        "idp",
        ROUTER_CN,
        ExtendedKeyUsagePurpose::ServerAuth,
        loopback_sans()?,
    )?;
    let tool = leaf(
        "tool",
        tool_cn,
        ExtendedKeyUsagePurpose::ClientAuth,
        Vec::new(),
    )?;
    let node = leaf(
        "node",
        node_cn,
        ExtendedKeyUsagePurpose::ClientAuth,
        Vec::new(),
    )?;

    Ok(Pki {
        root_pem,
        issuing_pem,
        router,
        idp,
        tool,
        node,
    })
}

/// A credentials directory holding a client certificate with the common
/// name `cn` issued by an **unrelated** one-level CA, and that CA as `ca`.
///
/// The negative case the whole mutual-TLS arrangement exists for, and the
/// Rust port of `scripts/zenoh-e2e.sh`'s "rogue CA": right CN, wrong root.
/// The router holds only [`Pki::root_pem`], so it cannot build a path to
/// this leaf and refuses the link before any ACL decision is reached — and
/// because it is refused at the transport, a test using it proves the
/// router is checking client certificates at all, not merely that the CN
/// happened to match.
///
/// `ca` is the foreign root, so the holder still *trusts* the foreign CA
/// and not the rig's. That is deliberate: a directory whose `ca` was the
/// rig's root would also fail, but on the client's own verification of the
/// server rather than on the router's verification of the client, and the
/// two failures are not the same claim.
///
/// # Errors
///
/// A string naming the minting or filesystem step that failed.
pub fn foreign(dir: &Path, cn: &str) -> Result<Party, String> {
    let ca_key =
        KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).map_err(err("rogue CA key"))?;
    let mut ca_params = CertificateParams::new(Vec::new()).map_err(err("rogue CA params"))?;
    ca_params.distinguished_name = dn("mw-wsgw foreign CA");
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    ca_params.extended_key_usages = vec![
        ExtendedKeyUsagePurpose::ServerAuth,
        ExtendedKeyUsagePurpose::ClientAuth,
    ];
    ca_params.use_authority_key_identifier_extension = true;
    let ca = ca_params
        .clone()
        .self_signed(&ca_key)
        .map_err(err("rogue CA certificate"))?;

    let key =
        KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).map_err(err("rogue leaf key"))?;
    let mut params = CertificateParams::new(Vec::new()).map_err(err("rogue leaf params"))?;
    params.distinguished_name = dn(cn);
    params.is_ca = IsCa::ExplicitNoCa;
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
    params.use_authority_key_identifier_extension = true;
    let cert = params
        .signed_by(&key, &Issuer::from_params(&ca_params, &ca_key))
        .map_err(err("rogue leaf certificate"))?;

    write_party(
        dir,
        cn,
        &cert.pem(),
        // One level: the leaf's issuer *is* the trust anchor, so there is
        // no intermediate to append.
        "",
        &key.serialize_pem(),
        &ca.pem(),
    )
}

/// A copy of `party` whose `cert` holds the **leaf alone**, without its
/// issuing CA.
///
/// The negative case of the chain rule in `docs/wsgw.md` §3: "A bare leaf
/// is refused by a router that holds only the root and cannot build the
/// path."
///
/// # Errors
///
/// A string naming the filesystem step that failed.
pub fn without_intermediate(party: &Party, dir: &Path) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let chain = std::fs::read_to_string(party.dir.join("cert"))
        .map_err(|e| format!("{}: {e}", party.dir.display()))?;
    let end = "-----END CERTIFICATE-----";
    let leaf_end = chain
        .find(end)
        .ok_or_else(|| format!("{}: the chain has no certificate", party.dir.display()))?
        + end.len();
    for name in ["ca", "key"] {
        std::fs::copy(party.dir.join(name), dir.join(name)).map_err(|e| format!("{name}: {e}"))?;
    }
    let leaf = chain.get(..leaf_end).unwrap_or_default();
    std::fs::write(dir.join("cert"), format!("{leaf}\n")).map_err(|e| format!("cert: {e}"))?;
    Ok(dir.to_path_buf())
}
