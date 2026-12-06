//! Throwaway hierarchies for this module's tests, built the way
//! `scripts/mesh-pki-rehearsal.sh` builds the real one: a P-384 offline
//! root (`CA:TRUE pathlen:1`), a P-256 issuing CA (`pathlen:0`) certified
//! by it, and P-256 leaves. Built at test time rather than committed, so
//! the fixtures cannot rot.

use rcgen::{
    BasicConstraints, CertificateParams, CertificateSigningRequestParams, DistinguishedName,
    DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair, KeyUsagePurpose,
    PKCS_ECDSA_P256_SHA256, PKCS_ECDSA_P384_SHA384, SignatureAlgorithm,
};
use std::string::{String, ToString};
use std::vec::Vec;

const ORG: &str = "mw-test";

/// One layer of the hierarchy: its certificate, and the key that signs the
/// layer below.
pub struct Layer {
    pub issuer: Issuer<'static, KeyPair>,
    pub pem: String,
    /// Its common name, so another layer can be given the same one.
    pub cn: String,
    /// The algorithm of the key it signs with, so a forgery can claim the
    /// same one.
    pub alg: &'static SignatureAlgorithm,
}

impl Layer {
    pub fn der(&self) -> Vec<u8> {
        der(&self.pem)
    }
}

/// The DER of the first PEM block in `pem`, through this module's own
/// decoder (the tests have no other).
pub fn der(pem: &str) -> Vec<u8> {
    let block = super::pem::blocks(pem.as_bytes(), "CERTIFICATE")
        .next()
        .expect("one CERTIFICATE block");
    let mut out = std::vec![0u8; block.len()];
    let n = super::pem::decode_base64(block, &mut out).expect("base64");
    out.truncate(n);
    out
}

/// `O=mw-test, CN=<cn>`: the same name from the same parts every time, so
/// an impostor can be given a real CA's name exactly.
fn dn(cn: &str) -> DistinguishedName {
    let mut d = DistinguishedName::new();
    d.push(DnType::OrganizationName, ORG);
    d.push(DnType::CommonName, cn);
    d
}

fn ca_params(cn: &str, pathlen: u8) -> CertificateParams {
    let mut p = CertificateParams::new(Vec::new()).unwrap();
    p.distinguished_name = dn(cn);
    p.is_ca = IsCa::Ca(BasicConstraints::Constrained(pathlen));
    p.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    p
}

fn self_signed(cn: &str, p: CertificateParams, alg: &'static SignatureAlgorithm) -> Layer {
    let key = KeyPair::generate_for(alg).unwrap();
    let pem = p.self_signed(&key).unwrap().pem();
    Layer {
        issuer: Issuer::new(p, key),
        pem,
        cn: cn.to_string(),
        alg,
    }
}

/// The offline root: P-384/SHA-384, self-signed, `pathlen:1`.
pub fn root(cn: &str) -> Layer {
    self_signed(cn, ca_params(cn, 1), &PKCS_ECDSA_P384_SHA384)
}

/// A self-signed P-256 CA with `pathlen:0`: the single-tier arrangement's
/// mesh CA, and -- given the issuing CA's name -- the impostor the clean
/// cut has to refuse (same name, another key).
pub fn self_signed_ca(cn: &str) -> Layer {
    self_signed(cn, ca_params(cn, 0), &PKCS_ECDSA_P256_SHA256)
}

/// The issuing CA: P-256, `pathlen:0`, certified by `parent`.
pub fn issuing_ca(cn: &str, parent: &Layer) -> Layer {
    let p = ca_params(cn, 0);
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
    let pem = p.signed_by(&key, &parent.issuer).unwrap().pem();
    Layer {
        issuer: Issuer::new(p, key),
        pem,
        cn: cn.to_string(),
        alg: &PKCS_ECDSA_P256_SHA256,
    }
}

/// A CA named `cn` whose issuer field is `parent`'s subject -- so the names
/// chain -- but which is signed with a key of its own, not `parent`'s. Same
/// name, another key: what the clean cut has to refuse.
pub fn forged_ca(cn: &str, parent: &Layer) -> Layer {
    let p = ca_params(cn, 0);
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
    // The liar's key is on the parent's own curve, so the forgery names the
    // algorithm the parent would have used and only the signature itself
    // gives it away.
    let liar = KeyPair::generate_for(parent.alg).unwrap();
    // An issuer with the parent's name and someone else's key: rcgen takes
    // the issuer field from the name and the signature from the key.
    let pem = p
        .signed_by(&key, &Issuer::new(ca_params(&parent.cn, 1), liar))
        .unwrap()
        .pem();
    Layer {
        issuer: Issuer::new(p, key),
        pem,
        cn: cn.to_string(),
        alg: &PKCS_ECDSA_P256_SHA256,
    }
}

/// A leaf signed by `parent`, with its own key: `cn`, the DNS names `dns`
/// and one extended key usage. Handed back as a [`Layer`], so a test can
/// also sign with it -- what an enrolled device could forge with its own
/// key, although the certificate is not a CA.
pub fn leaf(parent: &Layer, cn: &str, dns: &[&str], eku: ExtendedKeyUsagePurpose) -> Layer {
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
    let mut p =
        CertificateParams::new(dns.iter().map(|d| d.to_string()).collect::<Vec<_>>()).unwrap();
    p.distinguished_name = dn(cn);
    p.extended_key_usages = vec![eku];
    p.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    let pem = p.signed_by(&key, &parent.issuer).unwrap().pem();
    Layer {
        issuer: Issuer::new(p, key),
        pem,
        cn: cn.to_string(),
        alg: &PKCS_ECDSA_P256_SHA256,
    }
}

/// The board's certificate: the request `csr_pem`, made on its chip, signed
/// by `parent` as the client `cn`.
pub fn enrol(parent: &Layer, csr_pem: &str, cn: &str) -> String {
    let mut req = CertificateSigningRequestParams::from_pem(csr_pem).expect("the board's CSR");
    req.params.distinguished_name = {
        let mut d = DistinguishedName::new();
        d.push(DnType::CommonName, cn);
        d
    };
    req.params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
    req.params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    req.signed_by(&parent.issuer).unwrap().pem()
}
