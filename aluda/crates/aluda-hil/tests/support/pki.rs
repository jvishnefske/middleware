//! A three-layer test PKI, minted in process with `rcgen`.
//!
//! The dev shell has **no openssl and no softhsm**, so nothing here shells
//! out: the whole hierarchy is produced by `rcgen` 0.14 in a few
//! milliseconds. The shapes follow `middleware/tools/mw-pki` so that a
//! certificate this module mints is the same *kind* of certificate the real
//! tool issues; what it does not reproduce is the air gap (`mw-pki` keeps
//! the issuing CA's key on a PKCS#11 token and the root offline), because a
//! test rig has no ceremony.
//!
//! ```text
//!   root        EC P-384, self-signed, CA:TRUE pathlen:1
//!     └── issuing CA   EC P-256, root-signed, CA:TRUE pathlen:0, EKU serverAuth+clientAuth
//!           ├── router leaf  CN localhost, SAN DNS:localhost + IP:127.0.0.1, EKU serverAuth
//!           ├── tool leaf    CN tool-<id>,                      EKU clientAuth
//!           └── node leaf    CN kd240-<16 hex>,                 EKU clientAuth
//! ```
//!
//! Three details are load-bearing and each has cost a failed handshake
//! somewhere:
//!
//! * **the router's SANs.** `middleware/src/zenoh.rs` sets
//!   `verify_name_on_connect=true` on every `tls/` endpoint, and the rig
//!   connects to `tls/127.0.0.1:<port>`, so the certificate is verified
//!   against the *IP*. A CN alone is not enough; `IP:127.0.0.1` must be in
//!   the SAN list.
//! * **the chain in `cert`.** Every holder presents leaf **then** issuing
//!   CA, concatenated, because the parties trust the root alone. A leaf on
//!   its own is refused by the router as `UnknownIssuer`.
//! * **`authorityKeyIdentifier` on the leaves.** With two CAs above a leaf
//!   it is what tells a verifier which of them signed it; strict verifiers
//!   refuse a leaf without it.
//!
//! Each party gets a directory with exactly `ca`, `cert` and `key` — the
//! layout `mwctl::zlink::tls_from_dir` and the node's `MW_ZENOH_TLS_DIR`
//! both require.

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
    /// The leaf's common name.
    pub cn: String,
}

/// A whole minted hierarchy.
#[derive(Debug, Clone)]
pub struct Pki {
    /// The root certificate, PEM. This is what every party's `ca` holds.
    pub root_pem: String,
    /// The issuing CA certificate, PEM (the second block of every `cert`).
    pub issuing_pem: String,
    /// The router's credentials (CN `localhost`).
    pub router: Party,
    /// The operator's credentials.
    pub tool: Party,
    /// The node's credentials.
    pub node: Party,
}

fn dn(cn: &str) -> DistinguishedName {
    let mut d = DistinguishedName::new();
    d.push(DnType::CommonName, cn);
    d
}

/// Mints a fresh hierarchy under `dir`, with the operator CN `tool_cn` and
/// the node CN `node_cn`.
///
/// # Errors
///
/// A string describing the step that failed; nothing here depends on the
/// environment, so a failure is a programming error, not a flake.
pub fn mint(dir: &Path, tool_cn: &str, node_cn: &str) -> Result<Pki, String> {
    fn e(what: &'static str) -> impl Fn(rcgen::Error) -> String {
        move |err: rcgen::Error| format!("{what}: {err}")
    }

    // The offline root: P-384, self-signed, allowed one CA below it.
    let root_key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P384_SHA384).map_err(e("root key"))?;
    let mut root_params = CertificateParams::new(Vec::new()).map_err(e("root params"))?;
    root_params.distinguished_name = dn("aluda C6 test root CA");
    root_params.is_ca = IsCa::Ca(BasicConstraints::Constrained(1));
    root_params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let root = root_params
        .clone()
        .self_signed(&root_key)
        .map_err(e("root certificate"))?;

    // The issuing CA: P-256, root-signed, no CA below it, both EKUs because
    // it certifies the router as well as the clients.
    let issuing_key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).map_err(e("CA key"))?;
    let mut ca_params = CertificateParams::new(Vec::new()).map_err(e("CA params"))?;
    ca_params.distinguished_name = dn("aluda C6 test issuing CA");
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
        .map_err(e("issuing CA certificate"))?;

    let root_pem = root.pem();
    let issuing_pem = issuing.pem();
    let ca_issuer = Issuer::from_params(&ca_params, &issuing_key);

    let leaf = |name: &str, cn: &str, eku: ExtendedKeyUsagePurpose, sans: Vec<SanType>| {
        let key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).map_err(e("leaf key"))?;
        let mut params = CertificateParams::new(Vec::new()).map_err(e("leaf params"))?;
        params.distinguished_name = dn(cn);
        params.is_ca = IsCa::ExplicitNoCa;
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![eku];
        params.subject_alt_names = sans;
        params.use_authority_key_identifier_extension = true;
        let cert = params
            .signed_by(&key, &ca_issuer)
            .map_err(e("leaf certificate"))?;
        let party_dir = dir.join(name);
        std::fs::create_dir_all(&party_dir).map_err(|err| format!("{name}: {err}"))?;
        let write = |file: &str, body: &str| {
            std::fs::write(party_dir.join(file), body)
                .map_err(|err| format!("{name}/{file}: {err}"))
        };
        write("ca", &root_pem)?;
        // Leaf then issuing CA, concatenated: the chain, not the leaf.
        write("cert", &format!("{}{issuing_pem}", cert.pem()))?;
        write("key", &key.serialize_pem())?;
        Ok::<Party, String>(Party {
            dir: party_dir,
            cn: cn.to_owned(),
        })
    };

    let loopback: IpAddr = "127.0.0.1"
        .parse()
        .map_err(|err| format!("loopback: {err}"))?;
    let router = leaf(
        "router",
        "localhost",
        ExtendedKeyUsagePurpose::ServerAuth,
        vec![
            SanType::DnsName(
                "localhost"
                    .to_owned()
                    .try_into()
                    .map_err(|err| format!("SAN localhost: {err}"))?,
            ),
            SanType::IpAddress(loopback),
        ],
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
        tool,
        node,
    })
}

/// A copy of `party` whose `cert` holds the **leaf alone**, without its
/// issuing CA.
///
/// The negative case of the chain rule: a router refuses this with
/// `UnknownIssuer` (`docs/fleet-rung.md` §6), and
/// `crate::mesh::Creds::validate` catches it before any connection.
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
        .ok_or_else(|| "the chain has no certificate".to_owned())?
        + end.len();
    for name in ["ca", "key"] {
        std::fs::copy(party.dir.join(name), dir.join(name)).map_err(|e| format!("{name}: {e}"))?;
    }
    let leaf = chain.get(..leaf_end).unwrap_or_default();
    std::fs::write(dir.join("cert"), format!("{leaf}\n")).map_err(|e| format!("cert: {e}"))?;
    Ok(dir.to_path_buf())
}
