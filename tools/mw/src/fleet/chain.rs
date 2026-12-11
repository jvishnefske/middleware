//! The certificate chain a board is about to be given, checked on the host.
//!
//! An enrolment server answers with the board's certificate and its CA(s).
//! Before any of it is sent to the board the answer has to be what the
//! board should get (docs/pki-three-layer.md):
//!
//! * the **trust anchor** — the last certificate — is the pinned one
//!   (hex SHA-256 of its DER; `MW_PKI_CA` or `MW_MESH_CA_SHA256`). The
//!   anchor is the offline root, not the issuing CA that signs leaves;
//! * below it there is the leaf and at most one issuing CA, each signed
//!   by the next, the CAs being CAs and the leaf not;
//! * the leaf holds the CSR's key and its subject is exactly `CN=<cn>`;
//! * every certificate is within its validity period.
//!
//! The board checks the same path again when it installs
//! (`mw_posix_node::cert`); this is where the trust root is checked,
//! because the board trusts whatever anchor it is handed over USB.
//! `tests/hil/provision.py` did this with the `openssl` command; this is
//! the same policy without a subprocess.

use sha2::{Digest as _, Sha256};
use x509_parser::certification_request::X509CertificationRequest;
use x509_parser::pem::Pem;
use x509_parser::prelude::{FromDer as _, X509Certificate};

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The hex SHA-256 of a DER certificate.
pub fn sha256_hex(der: &[u8]) -> String {
    hex(&Sha256::digest(der))
}

/// The DER of every `label` PEM block in `text`: at least one, at most
/// `most`. Anything that is not such a block is an error naming `what`.
fn pem_blocks(text: &str, label: &str, what: &str, most: usize) -> Result<Vec<Vec<u8>>, String> {
    let mut out = Vec::new();
    for block in Pem::iter_from_buffer(text.as_bytes()) {
        let block = block.map_err(|e| format!("{what} is not valid PEM: {e}"))?;
        if block.label != label {
            return Err(format!(
                "{what} holds a PEM {} where a {label} was expected",
                block.label
            ));
        }
        out.push(block.contents);
    }
    if out.is_empty() {
        return Err(format!("{what} is not a PEM {label}"));
    }
    if out.len() > most {
        return Err(format!(
            "{what} holds {} PEM blocks, at most {most} expected",
            out.len()
        ));
    }
    Ok(out)
}

/// The DER certificates in `pem` (one or two).
pub fn certs(pem: &str, what: &str) -> Result<Vec<Vec<u8>>, String> {
    pem_blocks(pem, "CERTIFICATE", what, 2)
}

/// The trust anchor the board must end up with, as the hex SHA-256 of its
/// DER: from `ca_pem` (the text of the file `MW_PKI_CA` names — a chain's
/// **last** certificate is the anchor) when given, else from
/// `MW_MESH_CA_SHA256`'s value; `None` when neither is set.
pub fn pinned(ca_pem: Option<&str>, sha256: Option<&str>) -> Result<Option<String>, String> {
    if let Some(text) = ca_pem {
        let all = certs(text, "MW_PKI_CA")?;
        return Ok(all.last().map(|der| sha256_hex(der)));
    }
    let Some(pin) = sha256
        .map(|s| s.trim().to_lowercase().replace(':', ""))
        .filter(|s| !s.is_empty())
    else {
        return Ok(None);
    };
    if pin.len() == 64 && pin.bytes().all(|c| c.is_ascii_hexdigit()) {
        Ok(Some(pin))
    } else {
        Err(
            "MW_MESH_CA_SHA256 must be the 64 hex digits of the trust anchor's SHA-256 (DER)"
                .into(),
        )
    }
}

fn to_pem(der: &[u8]) -> String {
    use std::fmt::Write as _;
    const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut b64 = String::with_capacity(der.len().div_ceil(3) * 4);
    for chunk in der.chunks(3) {
        let n = u32::from(chunk[0]) << 16
            | u32::from(*chunk.get(1).unwrap_or(&0)) << 8
            | u32::from(*chunk.get(2).unwrap_or(&0));
        for (i, shift) in [18, 12, 6, 0].into_iter().enumerate() {
            if i <= chunk.len() {
                b64.push(B64[(n >> shift & 63) as usize] as char);
            } else {
                b64.push('=');
            }
        }
    }
    let mut out = String::from("-----BEGIN CERTIFICATE-----\n");
    for line in b64.as_bytes().chunks(64) {
        let _ = writeln!(out, "{}", String::from_utf8_lossy(line));
    }
    out.push_str("-----END CERTIFICATE-----\n");
    out
}

fn parse<'a>(der: &'a [u8], what: &str) -> Result<X509Certificate<'a>, String> {
    match X509Certificate::from_der(der) {
        Ok(([], cert)) => Ok(cert),
        _ => Err(format!("{what} is not an X.509 certificate")),
    }
}

fn is_ca(cert: &X509Certificate<'_>) -> bool {
    cert.basic_constraints()
        .ok()
        .flatten()
        .is_some_and(|bc| bc.value.ca)
}

fn signed_by(
    cert: &X509Certificate<'_>,
    issuer: &X509Certificate<'_>,
    what: &str,
    by: &str,
) -> Result<(), String> {
    if cert.issuer() != issuer.subject() {
        return Err(format!("{what}'s issuer is not the subject of {by}"));
    }
    cert.verify_signature(Some(issuer.public_key()))
        .map_err(|_| format!("{what} is not signed by {by}"))
}

/// Checks the answer of an enrolment (`leaf`: the board's certificate,
/// optionally followed by the issuing CA; `ca`: the trust anchor,
/// optionally preceded by that same issuing CA) against the CSR, the
/// name and the pin, at Unix time `now`. Returns the PEM to install:
/// leaf, the issuing CA when there is one, then the anchor.
pub fn check_chain(
    leaf: &str,
    ca: &str,
    csr: &str,
    cn: &str,
    pin: &str,
    now: i64,
) -> Result<String, String> {
    let mut path: Vec<Vec<u8>> = Vec::new();
    for der in certs(leaf, "the certificate")?
        .into_iter()
        .chain(certs(ca, "the CA certificate")?)
    {
        // The issuing CA may arrive with either half: one copy is kept.
        if !path.contains(&der) {
            path.push(der);
        }
    }
    let anchor_der = path.pop().unwrap_or_default();
    if sha256_hex(&anchor_der) != pin {
        return Err(
            "the trust anchor returned is not the pinned one (MW_PKI_CA / MW_MESH_CA_SHA256)"
                .into(),
        );
    }
    let (leaf_der, mid_der) = match path.as_slice() {
        [] => {
            return Err("no certificate for the board: only the trust anchor was returned".into());
        }
        [leaf] => (leaf, None),
        [leaf, mid] => (leaf, Some(mid)),
        more => {
            return Err(format!(
                "{} certificates below the trust anchor; at most the leaf and one issuing CA",
                more.len()
            ));
        }
    };
    let anchor = parse(&anchor_der, "the trust anchor")?;
    let leaf_cert = parse(leaf_der, "the certificate")?;
    let mid = mid_der.map(|d| parse(d, "the issuing CA")).transpose()?;
    if !is_ca(&anchor) {
        return Err("the trust anchor is not a CA".into());
    }
    if is_ca(&leaf_cert) {
        return Err("the certificate is a CA, not a board's certificate".into());
    }
    match &mid {
        None => signed_by(&leaf_cert, &anchor, "the certificate", "the trust anchor")?,
        Some(mid) => {
            if !is_ca(mid) {
                return Err("the issuing CA is not a CA".into());
            }
            signed_by(&leaf_cert, mid, "the certificate", "the issuing CA")?;
            signed_by(mid, &anchor, "the issuing CA", "the trust anchor")?;
        }
    }
    for (cert, what) in [
        (Some(&leaf_cert), "the certificate"),
        (mid.as_ref(), "the issuing CA"),
        (Some(&anchor), "the trust anchor"),
    ] {
        if let Some(c) = cert
            && !(c.validity().not_before.timestamp() <= now
                && now <= c.validity().not_after.timestamp())
        {
            return Err(format!(
                "{what} is not valid now (expired, or not yet valid)"
            ));
        }
    }
    let csr_der = pem_blocks(csr, "CERTIFICATE REQUEST", "the board's CSR", 1)?;
    let (_, req) = X509CertificationRequest::from_der(&csr_der[0])
        .map_err(|_| "the board's CSR is not a PKCS#10 request".to_string())?;
    if leaf_cert.public_key().raw != req.certification_request_info.subject_pki.raw {
        return Err(
            "the certificate is not for the board's key (it differs from the CSR's)".into(),
        );
    }
    let subject = leaf_cert.subject();
    let names: Vec<&str> = subject
        .iter_common_name()
        .filter_map(|a| a.as_str().ok())
        .collect();
    if names != [cn] || subject.iter_attributes().count() != 1 {
        return Err(format!(
            "the certificate's subject is '{subject}', not CN={cn}"
        ));
    }
    let mut out = to_pem(leaf_der);
    if let Some(mid) = mid_der {
        out.push_str(&to_pem(mid));
    }
    out.push_str(&to_pem(&anchor_der));
    Ok(out)
}

/// Throwaway three-layer hierarchies for tests (rcgen).
#[cfg(test)]
pub mod testpki {
    use rcgen::{
        BasicConstraints, CertificateParams, DistinguishedName, DnType, IsCa, Issuer, KeyPair,
        PKCS_ECDSA_P256_SHA256, PKCS_ECDSA_P384_SHA384,
    };

    pub struct Ca {
        pub issuer: Issuer<'static, KeyPair>,
        pub pem: String,
    }

    fn name(cn: &str) -> DistinguishedName {
        let mut dn = DistinguishedName::new();
        dn.push(DnType::CommonName, cn);
        dn
    }

    fn ca_params(cn: &str) -> CertificateParams {
        let mut p = CertificateParams::new(Vec::<String>::new()).unwrap();
        p.distinguished_name = name(cn);
        p.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        p
    }

    /// A self-signed P-384 root.
    pub fn root(cn: &str) -> Ca {
        let p = ca_params(cn);
        let key = KeyPair::generate_for(&PKCS_ECDSA_P384_SHA384).unwrap();
        let pem = p.self_signed(&key).unwrap().pem();
        Ca {
            issuer: Issuer::new(p, key),
            pem,
        }
    }

    /// A P-256 issuing CA under `parent`.
    pub fn issuing(cn: &str, parent: &Ca) -> Ca {
        let p = ca_params(cn);
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
        let pem = p.signed_by(&key, &parent.issuer).unwrap().pem();
        Ca {
            issuer: Issuer::new(p, key),
            pem,
        }
    }

    /// A board: its key and the CSR it would send for `cn`.
    pub fn csr(cn: &str) -> (KeyPair, String) {
        let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
        let mut p = CertificateParams::new(Vec::<String>::new()).unwrap();
        p.distinguished_name = name(cn);
        let pem = p.serialize_request(&key).unwrap().pem().unwrap();
        (key, pem)
    }

    /// `params` for a leaf named `cn`, valid around now unless changed.
    pub fn leaf_params(cn: &str) -> CertificateParams {
        let mut p = CertificateParams::new(Vec::<String>::new()).unwrap();
        p.distinguished_name = name(cn);
        p
    }

    /// The leaf for `key` as `cn`, signed by `ca`.
    pub fn leaf(cn: &str, key: &KeyPair, ca: &Ca) -> String {
        leaf_params(cn).signed_by(key, &ca.issuer).unwrap().pem()
    }
}

#[cfg(test)]
mod tests {
    use super::testpki::*;
    use super::*;

    const CN: &str = "kd240-00112233aabbccdd";

    fn now() -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64
    }

    fn pin_of(pem: &str) -> String {
        pinned(Some(pem), None).unwrap().unwrap()
    }

    #[test]
    fn three_layers_pass_with_the_issuing_ca_in_either_half() {
        let root = root("mesh root");
        let mid = issuing("mesh issuing", &root);
        let (key, csr) = csr(CN);
        let leaf = leaf(CN, &key, &mid);
        let pin = pin_of(&root.pem);
        // The server's shape: leaf, and `ca` = issuing CA then root.
        let chain_ca = format!("{}{}", mid.pem, root.pem);
        let out = check_chain(&leaf, &chain_ca, &csr, CN, &pin, now()).unwrap();
        assert_eq!(out.matches("BEGIN CERTIFICATE").count(), 3);
        // What goes to the board parses back to the same three DERs, in order.
        let back = pem_blocks(&out, "CERTIFICATE", "out", 3).unwrap();
        assert_eq!(back[0], certs(&leaf, "leaf").unwrap()[0]);
        assert_eq!(back[1], certs(&mid.pem, "mid").unwrap()[0]);
        assert_eq!(back[2], certs(&root.pem, "root").unwrap()[0]);
        // The other shape: leaf + issuing CA, and the root alone; and both.
        let with_mid = format!("{leaf}{}", mid.pem);
        assert_eq!(
            check_chain(&with_mid, &root.pem, &csr, CN, &pin, now()).unwrap(),
            out
        );
        assert_eq!(
            check_chain(&with_mid, &chain_ca, &csr, CN, &pin, now()).unwrap(),
            out
        );
        // A chain file pins its last certificate: the root.
        assert_eq!(pin_of(&chain_ca), pin);
    }

    #[test]
    fn a_single_tier_passes() {
        let ca = root("single tier");
        let (key, csr) = csr(CN);
        let out = check_chain(
            &leaf(CN, &key, &ca),
            &ca.pem,
            &csr,
            CN,
            &pin_of(&ca.pem),
            now(),
        )
        .unwrap();
        assert_eq!(out.matches("BEGIN CERTIFICATE").count(), 2);
    }

    #[test]
    fn the_anchor_must_be_the_pinned_one() {
        let root = root("mesh root");
        let other = self::root("mesh root");
        let (key, csr) = csr(CN);
        let leaf_pem = leaf(CN, &key, &other);
        // A server that answers with its own CA of the same name.
        let e =
            check_chain(&leaf_pem, &other.pem, &csr, CN, &pin_of(&root.pem), now()).unwrap_err();
        assert!(e.contains("not the pinned one"), "{e}");
        // Pinning the issuing CA instead of the root is refused too.
        let mid = issuing("mesh issuing", &root);
        let l = leaf(CN, &key, &mid);
        let e = check_chain(
            &l,
            &format!("{}{}", mid.pem, root.pem),
            &csr,
            CN,
            &pin_of(&mid.pem),
            now(),
        )
        .unwrap_err();
        assert!(e.contains("not the pinned one"), "{e}");
    }

    #[test]
    fn broken_links_are_named() {
        let root = root("mesh root");
        let mid = issuing("mesh issuing", &root);
        let (key, csr_pem) = csr(CN);
        let pin = pin_of(&root.pem);
        let t = now();
        let chain_ca = format!("{}{}", mid.pem, root.pem);

        // Only the anchor came back.
        let e = check_chain(&root.pem, &root.pem, &csr_pem, CN, &pin, t).unwrap_err();
        assert!(e.contains("only the trust anchor"), "{e}");
        // A leaf signed by a CA that is not in the chain.
        let stranger = self::root("stranger");
        let e =
            check_chain(&leaf(CN, &key, &stranger), &root.pem, &csr_pem, CN, &pin, t).unwrap_err();
        assert!(
            e.contains("issuer is not the subject of the trust anchor"),
            "{e}"
        );
        // Same names, another key: the signature fails.
        let forged = self::root("mesh root");
        let e =
            check_chain(&leaf(CN, &key, &forged), &root.pem, &csr_pem, CN, &pin, t).unwrap_err();
        assert!(e.contains("not signed by the trust anchor"), "{e}");
        // An issuing CA the root did not sign.
        let rogue_mid = issuing("mesh issuing", &forged);
        let e = check_chain(
            &leaf(CN, &key, &rogue_mid),
            &format!("{}{}", rogue_mid.pem, root.pem),
            &csr_pem,
            CN,
            &pin,
            t,
        )
        .unwrap_err();
        assert!(
            e.contains("the issuing CA is not signed by the trust anchor"),
            "{e}"
        );
        // Another key than the CSR's.
        let (other_key, _) = csr(CN);
        let e = check_chain(
            &leaf(CN, &other_key, &mid),
            &chain_ca,
            &csr_pem,
            CN,
            &pin,
            t,
        )
        .unwrap_err();
        assert!(e.contains("not for the board's key"), "{e}");
        // Another name, and a name with more than the CN.
        let e = check_chain(
            &leaf("kd240-ffffffffffffffff", &key, &mid),
            &chain_ca,
            &csr_pem,
            CN,
            &pin,
            t,
        )
        .unwrap_err();
        assert!(e.contains("not CN=kd240-00112233aabbccdd"), "{e}");
        let mut p = leaf_params(CN);
        p.distinguished_name
            .push(rcgen::DnType::OrganizationName, "extra");
        let extra = p.signed_by(&key, &mid.issuer).unwrap().pem();
        assert!(
            check_chain(&extra, &chain_ca, &csr_pem, CN, &pin, t)
                .unwrap_err()
                .contains("subject is")
        );
        // A "leaf" that is itself a CA; an intermediate that is not one.
        let ca_leaf = issuing(CN, &mid);
        let e = check_chain(&ca_leaf.pem, &chain_ca, &csr_pem, CN, &pin, t).unwrap_err();
        assert!(e.contains("is a CA"), "{e}");
        let not_ca = leaf("mesh issuing", &key, &root);
        let under = leaf_params(CN)
            .signed_by(
                &key,
                &rcgen::Issuer::new(
                    leaf_params("mesh issuing"),
                    rcgen::KeyPair::generate().unwrap(),
                ),
            )
            .unwrap()
            .pem();
        let e = check_chain(
            &under,
            &format!("{not_ca}{}", root.pem),
            &csr_pem,
            CN,
            &pin,
            t,
        )
        .unwrap_err();
        assert!(e.contains("the issuing CA is not a CA"), "{e}");
        // An anchor that is not a CA (pinned as such, so the pin passes).
        let plain = leaf_params("plain");
        let plain_key = rcgen::KeyPair::generate().unwrap();
        let plain_pem = plain.self_signed(&plain_key).unwrap().pem();
        let e = check_chain(
            &leaf(CN, &key, &mid),
            &plain_pem,
            &csr_pem,
            CN,
            &pin_of(&plain_pem),
            t,
        )
        .unwrap_err();
        assert!(e.contains("the trust anchor is not a CA"), "{e}");
    }

    #[test]
    fn validity_is_checked_at_the_given_time() {
        let root = root("mesh root");
        let (key, csr_pem) = csr(CN);
        let pin = pin_of(&root.pem);
        let l = leaf(CN, &key, &root);
        assert!(check_chain(&l, &root.pem, &csr_pem, CN, &pin, now()).is_ok());
        let long_ago = 86_400; // 1970-01-02
        let e = check_chain(&l, &root.pem, &csr_pem, CN, &pin, long_ago).unwrap_err();
        assert!(e.contains("the certificate is not valid now"), "{e}");
        let far = 99_999_999_999;
        assert!(
            check_chain(&l, &root.pem, &csr_pem, CN, &pin, far)
                .unwrap_err()
                .contains("not valid now")
        );
    }

    #[test]
    fn malformed_input_is_refused_with_its_name() {
        let root = root("mesh root");
        let (key, csr_pem) = csr(CN);
        let pin = pin_of(&root.pem);
        let l = leaf(CN, &key, &root);
        let t = now();
        let e = check_chain("not pem", &root.pem, &csr_pem, CN, &pin, t).unwrap_err();
        assert_eq!(e, "the certificate is not a PEM CERTIFICATE");
        let e = check_chain(&l, "", &csr_pem, CN, &pin, t).unwrap_err();
        assert_eq!(e, "the CA certificate is not a PEM CERTIFICATE");
        let three = format!("{l}{l}{l}");
        assert!(
            check_chain(&three, &root.pem, &csr_pem, CN, &pin, t)
                .unwrap_err()
                .contains("at most 2")
        );
        let e = check_chain(&csr_pem, &root.pem, &csr_pem, CN, &pin, t).unwrap_err();
        assert!(
            e.contains("holds a PEM CERTIFICATE REQUEST where a CERTIFICATE was expected"),
            "{e}"
        );
        let e = check_chain(&l, &root.pem, "garbage", CN, &pin, t).unwrap_err();
        assert!(
            e.contains("the board's CSR is not a PEM CERTIFICATE REQUEST"),
            "{e}"
        );
        let bad_b64 = "-----BEGIN CERTIFICATE-----\n!!!!\n-----END CERTIFICATE-----\n";
        assert!(
            check_chain(bad_b64, &root.pem, &csr_pem, CN, &pin, t)
                .unwrap_err()
                .contains("not valid PEM")
        );
        // Valid PEM around bytes that are no certificate or request.
        let junk = "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n";
        let junk_pin = pin_of(junk);
        assert_eq!(
            check_chain(&l, junk, &csr_pem, CN, &junk_pin, t).unwrap_err(),
            "the trust anchor is not an X.509 certificate"
        );
        assert_eq!(
            check_chain(junk, &root.pem, &csr_pem, CN, &pin, t).unwrap_err(),
            "the certificate is not an X.509 certificate"
        );
        let junk_csr =
            "-----BEGIN CERTIFICATE REQUEST-----\nAAAA\n-----END CERTIFICATE REQUEST-----\n";
        assert!(
            check_chain(&l, &root.pem, junk_csr, CN, &pin, t)
                .unwrap_err()
                .contains("not a PKCS#10 request")
        );
        // Four distinct certificates in all: three below the anchor.
        let a = self::root("a");
        let b = self::root("b");
        let two = format!("{}{}", a.pem, b.pem);
        let e = check_chain(
            &format!("{l}{}", a.pem),
            &format!("{}{}", b.pem, root.pem),
            &csr_pem,
            CN,
            &pin,
            t,
        )
        .unwrap_err();
        assert!(e.contains("3 certificates below the trust anchor"), "{e}");
        assert!(certs(&two, "x").is_ok());
    }

    #[test]
    fn the_pin_comes_from_the_file_or_the_digest() {
        assert_eq!(pinned(None, None), Ok(None));
        assert_eq!(pinned(None, Some("  ")), Ok(None));
        let d = "AB:".repeat(31) + "AB";
        assert_eq!(pinned(None, Some(&d)).unwrap().unwrap(), "ab".repeat(32));
        assert!(
            pinned(None, Some("abc"))
                .unwrap_err()
                .contains("64 hex digits")
        );
        assert!(
            pinned(None, Some(&"g".repeat(64)))
                .unwrap_err()
                .contains("64 hex digits")
        );
        assert!(
            pinned(Some("nothing"), Some(&d))
                .unwrap_err()
                .contains("MW_PKI_CA is not a PEM")
        );
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn pem_output_pads_and_wraps() {
        for len in [0usize, 1, 2, 3, 47, 48, 49, 200] {
            let der: Vec<u8> = (0..len).map(|i| (i * 7 + 3) as u8).collect();
            let pem = to_pem(&der);
            assert!(pem.lines().all(|l| l.len() <= 64), "{pem}");
            if len == 0 {
                continue; // an empty block has no contents to parse back
            }
            assert_eq!(
                pem_blocks(&pem, "CERTIFICATE", "x", 1).unwrap()[0],
                der,
                "len {len}"
            );
        }
    }
}
