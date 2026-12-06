//! `mwctl key csr`: a PKCS#10 certificate request (RFC 2986) for a key
//! mwctl can use, made and signed where the key lives.
//!
//! The key is a [`SecureChip`]: a PKCS#11 token ([`crate::pkcs11::Pkcs11Chip`],
//! a TPM or an HSM) or a P-256 key file on this machine ([`FileKey`]). The
//! private key is never read: the request's signed part goes to the chip and
//! only the signature comes back, so a certificate is always for a key its
//! holder made (MESH.md, docs/pki-three-layer.md).
//!
//! This is a request for an *enrolling* key: a board's, an operator's or the
//! router's. `mw-pki csr` is the other one -- a request for the issuing CA's
//! own key on its token, which the offline root certifies -- and the two meet
//! only in that `mw-pki` parses both.
//!
//! The request carries one common name and, for a server certificate, the
//! DNS names it will be reached by, as an `extensionRequest` attribute with
//! a subjectAltName. `mw-pki` keeps only the public key and decides every
//! other field itself, so the names here are a request, not a grant.
//!
//! The board's own request is [`middleware::mtls_lite::csr`], the same
//! encoding without a heap. It is not shared with this module because
//! `mtls_lite` is behind a middleware feature and mwctl enables none
//! (`scripts/check-features.sh`); the two are checked against each other by
//! `mw-pki`, which parses and signs both.

use crate::error::Error;
use crate::sign::SignError;
use middleware::loader::trust::{P256_KEY_LEN, SIGNATURE_LEN};
use middleware::secure_chip::{SecureChip, Slot};
use std::fmt;
use std::path::{Path, PathBuf};

/// DER tags used here.
const SEQUENCE: u8 = 0x30;
const SET: u8 = 0x31;
const INTEGER: u8 = 0x02;
const BIT_STRING: u8 = 0x03;
const OCTET_STRING: u8 = 0x04;
const OID: u8 = 0x06;
const UTF8_STRING: u8 = 0x0c;
/// `[0]` constructed: the request's attributes.
const ATTRIBUTES: u8 = 0xa0;
/// `[2]`: a GeneralName's dNSName.
const DNS_NAME: u8 = 0x82;

/// Object identifiers, the content bytes of the OID encoding.
mod oid {
    /// id-at-commonName 2.5.4.3
    pub const CN: &[u8] = &[0x55, 0x04, 0x03];
    /// id-ecPublicKey 1.2.840.10045.2.1
    pub const EC_PUBLIC_KEY: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
    /// prime256v1 1.2.840.10045.3.1.7
    pub const P256: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];
    /// ecdsa-with-SHA256 1.2.840.10045.4.3.2
    pub const ECDSA_SHA256: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02];
    /// pkcs-9-at-extensionRequest 1.2.840.113549.1.9.14
    pub const EXTENSION_REQUEST: &[u8] = &[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x09, 0x0e];
    /// id-ce-subjectAltName 2.5.29.17
    pub const SUBJECT_ALT_NAME: &[u8] = &[0x55, 0x1d, 0x11];
}

/// X.520's upper bound on a common name.
const MAX_CN: usize = 64;

/// A tag, a definite length and `body`.
fn tlv(tag: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![tag];
    let n = body.len();
    if n < 0x80 {
        out.push(n as u8);
    } else {
        // Long form: the length's own big-endian bytes, without leading zeros.
        let bytes = n.to_be_bytes();
        let first = bytes
            .iter()
            .position(|&b| b != 0)
            .unwrap_or(bytes.len() - 1);
        let bytes = &bytes[first..];
        out.push(0x80 | bytes.len() as u8);
        out.extend_from_slice(bytes);
    }
    out.extend_from_slice(body);
    out
}

/// `tag` around the concatenation of `parts`.
fn seq_of(tag: u8, parts: &[Vec<u8>]) -> Vec<u8> {
    tlv(tag, &parts.concat())
}

/// `SubjectPublicKeyInfo` for an uncompressed P-256 point.
fn spki(point: &[u8; 65]) -> Vec<u8> {
    let alg = seq_of(
        SEQUENCE,
        &[tlv(OID, oid::EC_PUBLIC_KEY), tlv(OID, oid::P256)],
    );
    let mut bits = vec![0u8];
    bits.extend_from_slice(point);
    seq_of(SEQUENCE, &[alg, tlv(BIT_STRING, &bits)])
}

/// `Name ::= SEQUENCE { SET { SEQUENCE { commonName, UTF8String } } }`.
fn name(cn: &str) -> Vec<u8> {
    let atv = seq_of(
        SEQUENCE,
        &[tlv(OID, oid::CN), tlv(UTF8_STRING, cn.as_bytes())],
    );
    tlv(SEQUENCE, &tlv(SET, &atv))
}

/// The attributes of a request that asks for `dns` as its subjectAltName:
/// `[0] { SEQUENCE { extensionRequest, SET { SEQUENCE { Extension } } } }`.
/// With no names the attributes are present and empty, as RFC 2986 requires.
fn attributes(dns: &[String]) -> Vec<u8> {
    if dns.is_empty() {
        return tlv(ATTRIBUTES, &[]);
    }
    let names: Vec<Vec<u8>> = dns.iter().map(|n| tlv(DNS_NAME, n.as_bytes())).collect();
    let san = seq_of(SEQUENCE, &names);
    let extension = seq_of(
        SEQUENCE,
        &[tlv(OID, oid::SUBJECT_ALT_NAME), tlv(OCTET_STRING, &san)],
    );
    let attribute = seq_of(
        SEQUENCE,
        &[
            tlv(OID, oid::EXTENSION_REQUEST),
            tlv(SET, &tlv(SEQUENCE, &extension)),
        ],
    );
    tlv(ATTRIBUTES, &attribute)
}

/// `SEQUENCE { INTEGER r, INTEGER s }` from a signature's raw `r || s`.
fn der_signature(raw: &[u8; SIGNATURE_LEN]) -> Result<Vec<u8>, SignError> {
    let sig = p256::ecdsa::Signature::from_slice(raw)
        .map_err(|_| SignError::Token("the key's signature is not a P-256 signature".into()))?;
    Ok(sig.to_der().as_bytes().to_vec())
}

/// The uncompressed SEC1 point of a compressed one.
fn uncompressed(compressed: &[u8; P256_KEY_LEN]) -> Result<[u8; 65], SignError> {
    use p256::elliptic_curve::sec1::ToEncodedPoint;
    let key = p256::PublicKey::from_sec1_bytes(compressed)
        .map_err(|_| SignError::Token("the key's public key is not a P-256 point".into()))?;
    let mut out = [0u8; 65];
    out.copy_from_slice(key.to_encoded_point(false).as_bytes());
    Ok(out)
}

/// Why a request could not be made. A name that X.509 cannot carry is the
/// caller's mistake; everything else comes from the chip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CsrError {
    /// The common name is empty or longer than [`MAX_CN`] characters.
    Name(String),
    /// A requested DNS name is not one.
    Dns(String),
    /// The chip refused or failed.
    Chip(SignError),
}

impl fmt::Display for CsrError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CsrError::Name(cn) => write!(
                f,
                "'{cn}' is not a usable common name: 1 to {MAX_CN} characters, no control characters"
            ),
            CsrError::Dns(n) => write!(f, "'{n}' is not a DNS name"),
            CsrError::Chip(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for CsrError {}

impl From<CsrError> for Error {
    fn from(e: CsrError) -> Self {
        match e {
            CsrError::Chip(s) => Error::Sign(s),
            other => Error::Payload(other.to_string()),
        }
    }
}

/// A DNS name as a certificate may carry it: labels of letters, digits and
/// hyphens separated by dots, at most 253 characters. No wildcard: the mesh
/// names one router.
pub fn dns_name_ok(name: &str) -> bool {
    if name.is_empty() || name.len() > 253 || !name.is_ascii() {
        return false;
    }
    name.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    })
}

/// The request (DER) for `chip`'s device key, named `cn`, asking for `dns`
/// as its subject alternative names.
pub fn der<C: SecureChip<Error = SignError> + ?Sized>(
    chip: &mut C,
    cn: &str,
    dns: &[String],
) -> Result<Vec<u8>, CsrError> {
    if cn.is_empty() || cn.chars().count() > MAX_CN || cn.chars().any(char::is_control) {
        return Err(CsrError::Name(cn.to_owned()));
    }
    if let Some(bad) = dns.iter().find(|n| !dns_name_ok(n)) {
        return Err(CsrError::Dns(bad.clone()));
    }
    let point = chip
        .public_key(Slot::DEVICE)
        .and_then(|k| uncompressed(&k))
        .map_err(CsrError::Chip)?;
    let info = seq_of(
        SEQUENCE,
        &[tlv(INTEGER, &[0]), name(cn), spki(&point), attributes(dns)],
    );
    // The chip hashes the message itself, so what is signed is exactly what
    // goes on the wire.
    let raw = chip.sign(Slot::DEVICE, &info).map_err(CsrError::Chip)?;
    let mut bits = vec![0u8];
    bits.extend_from_slice(&der_signature(&raw).map_err(CsrError::Chip)?);
    let alg = seq_of(SEQUENCE, &[tlv(OID, oid::ECDSA_SHA256)]);
    Ok(seq_of(SEQUENCE, &[info, alg, tlv(BIT_STRING, &bits)]))
}

/// The request as PEM (`CERTIFICATE REQUEST`), ending in a newline.
pub fn pem<C: SecureChip<Error = SignError> + ?Sized>(
    chip: &mut C,
    cn: &str,
    dns: &[String],
) -> Result<String, CsrError> {
    Ok(pem_block("CERTIFICATE REQUEST", &der(chip, cn, dns)?))
}

/// `bytes` as a PEM block labelled `label`, base64 in 64-character lines.
fn pem_block(label: &str, bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut b64 = String::new();
    for chunk in bytes.chunks(3) {
        let mut n = 0u32;
        for (i, b) in chunk.iter().enumerate() {
            n |= u32::from(*b) << (16 - 8 * i);
        }
        for i in 0..4 {
            if i <= chunk.len() {
                b64.push(ALPHABET[(n >> (18 - 6 * i)) as usize & 0x3f] as char);
            } else {
                b64.push('=');
            }
        }
    }
    let mut out = format!("-----BEGIN {label}-----\n");
    for line in b64.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(line).unwrap_or_default());
        out.push('\n');
    }
    out.push_str(&format!("-----END {label}-----\n"));
    out
}

// ---------------------------------------------------------------------------
// A P-256 key in a file
// ---------------------------------------------------------------------------

/// A mesh identity key kept in a file on this machine, as a [`SecureChip`]:
/// the same trait the token backend implements, so one code path makes every
/// request. The file is a PEM P-256 private key, the form a TLS stack reads
/// (a board's `MW_ZENOH_TLS_DIR` and `mwctl --zenoh-tls-dir` hand their `key`
/// to rustls as it is).
///
/// A key file is not a secure chip: whoever can read the file has the key.
/// It is what a host without a TPM has, and the alternative is
/// `--pkcs11 <LABEL>`.
pub struct FileKey {
    path: PathBuf,
    key: p256::ecdsa::SigningKey,
}

impl fmt::Debug for FileKey {
    // Never the key itself.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "FileKey({})", self.path.display())
    }
}

impl FileKey {
    /// The key in the PEM file at `path`.
    pub fn read(path: &Path) -> Result<FileKey, Error> {
        let text = std::fs::read_to_string(path).map_err(Error::File)?;
        let key = parse_p256_pem(&text).ok_or_else(|| {
            let seed = text.len() == crate::sign::SEED_LEN;
            Error::Payload(format!(
                "{} is not a PEM P-256 private key{}",
                path.display(),
                if seed {
                    " (it is a 32-byte Ed25519 payload-signing seed, which the mesh does not use: \
                      make a mesh key with `mwctl key new --p256 <FILE>`)"
                } else {
                    " (make one with `mwctl key new --p256 <FILE>`)"
                }
            ))
        })?;
        Ok(FileKey {
            path: path.to_path_buf(),
            key,
        })
    }

    /// A new P-256 key in a file at `path`, mode 0600, which must not exist.
    /// Returns its public key, compressed, as `key pub` prints it.
    pub fn create(path: &Path) -> Result<(FileKey, [u8; P256_KEY_LEN]), Error> {
        use p256::pkcs8::EncodePrivateKey;
        let secret = random_p256()?;
        let pem = secret
            .to_pkcs8_pem(p256::pkcs8::LineEnding::LF)
            .map_err(|e| Error::Payload(format!("the new key could not be encoded: {e}")))?;
        write_private(path, pem.as_bytes())?;
        let key = p256::ecdsa::SigningKey::from(&secret);
        let mut public = [0u8; P256_KEY_LEN];
        public.copy_from_slice(key.verifying_key().to_encoded_point(true).as_bytes());
        Ok((
            FileKey {
                path: path.to_path_buf(),
                key,
            },
            public,
        ))
    }

    /// The key's public key, compressed.
    pub fn public(&self) -> [u8; P256_KEY_LEN] {
        let mut out = [0u8; P256_KEY_LEN];
        out.copy_from_slice(self.key.verifying_key().to_encoded_point(true).as_bytes());
        out
    }
}

/// A PKCS#8 or SEC1 PEM P-256 private key.
fn parse_p256_pem(text: &str) -> Option<p256::ecdsa::SigningKey> {
    use p256::pkcs8::DecodePrivateKey;
    p256::SecretKey::from_pkcs8_pem(text)
        .ok()
        .or_else(|| p256::SecretKey::from_sec1_pem(text).ok())
        .map(|s| p256::ecdsa::SigningKey::from(&s))
}

/// A P-256 secret key from the operating system's randomness. `/dev/urandom`
/// is read directly, as `key new` does for a signing seed; a draw outside
/// the curve's order (about one in four billion) is drawn again.
fn random_p256() -> Result<p256::SecretKey, Error> {
    use std::io::Read as _;
    let mut file = std::fs::File::open("/dev/urandom").map_err(Error::File)?;
    for _ in 0..8 {
        let mut bytes = [0u8; 32];
        file.read_exact(&mut bytes).map_err(Error::File)?;
        if let Ok(secret) = p256::SecretKey::from_slice(&bytes) {
            return Ok(secret);
        }
    }
    Err(Error::Payload(
        "/dev/urandom gave no usable P-256 scalar in eight tries".into(),
    ))
}

/// `bytes` in a new file at `path`, mode 0600 on unix, synced to disk. An
/// existing path is refused (`create_new`), a symlink included, so a key is
/// never written over and never written through a planted link.
pub(crate) fn write_private(path: &Path, bytes: &[u8]) -> Result<(), Error> {
    use std::io::Write as _;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut f = options.open(path).map_err(Error::File)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        f.set_permissions(std::fs::Permissions::from_mode(0o600))
            .map_err(Error::File)?;
    }
    f.write_all(bytes)
        .and_then(|()| f.sync_all())
        .map_err(Error::File)
}

impl SecureChip for FileKey {
    type Error = SignError;

    fn has_key(&mut self, slot: Slot) -> Result<bool, SignError> {
        Ok(slot == Slot::DEVICE)
    }

    fn generate_key(&mut self, _slot: Slot) -> Result<(), SignError> {
        Err(SignError::Token(
            "a key file is made by `mwctl key new --p256 <FILE>`, not on use".into(),
        ))
    }

    fn public_key(&mut self, slot: Slot) -> Result<[u8; P256_KEY_LEN], SignError> {
        if slot != Slot::DEVICE {
            return Err(SignError::Token("a key file holds one key".into()));
        }
        Ok(self.public())
    }

    fn sign(&mut self, slot: Slot, message: &[u8]) -> Result<[u8; SIGNATURE_LEN], SignError> {
        if slot != Slot::DEVICE {
            return Err(SignError::Token("a key file holds one key".into()));
        }
        use p256::ecdsa::signature::Signer as _;
        let sig: p256::ecdsa::Signature = self.key.sign(message);
        Ok(sig.to_bytes().into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use x509_parser::certification_request::X509CertificationRequest;
    use x509_parser::prelude::FromDer;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mwctl-csr-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn a_key(dir: &Path) -> FileKey {
        FileKey::create(&dir.join("id.key")).unwrap().0
    }

    fn parse(pem: &str) -> Vec<u8> {
        x509_parser::pem::parse_x509_pem(pem.as_bytes())
            .unwrap()
            .1
            .contents
    }

    /// The request's signature, checked against the key in the request
    /// itself, over exactly the bytes the parser saw as the signed part.
    /// (x509-parser's own `verify_signature` is behind a feature that pulls
    /// in a C build; p256 is already here.)
    fn signature_verifies(req: &X509CertificationRequest<'_>) -> bool {
        use p256::ecdsa::signature::Verifier as _;
        let info = &req.certification_request_info;
        let (Ok(vk), Ok(sig)) = (
            p256::ecdsa::VerifyingKey::from_sec1_bytes(&info.subject_pki.subject_public_key.data),
            p256::ecdsa::Signature::from_der(&req.signature_value.data),
        ) else {
            return false;
        };
        vk.verify(info.raw, &sig).is_ok()
    }

    #[test]
    fn a_request_carries_the_name_the_key_and_a_signature_over_both() {
        let dir = tmp("one");
        let mut key = a_key(&dir);
        let text = pem(&mut key, "kd240-0a1b2c3d4e5f6071", &[]).unwrap();
        assert!(text.starts_with("-----BEGIN CERTIFICATE REQUEST-----\n"));
        assert!(text.ends_with("-----END CERTIFICATE REQUEST-----\n"));
        let der = parse(&text);
        let (rest, req) = X509CertificationRequest::from_der(&der).unwrap();
        assert!(rest.is_empty(), "no trailing bytes");
        assert!(signature_verifies(&req), "signed by the key itself");
        let info = &req.certification_request_info;
        let cn: Vec<_> = info
            .subject
            .iter_common_name()
            .map(|a| a.as_str().unwrap())
            .collect();
        assert_eq!(cn, ["kd240-0a1b2c3d4e5f6071"]);
        assert_eq!(
            info.subject_pki.subject_public_key.data.len(),
            65,
            "the uncompressed P-256 point"
        );
        assert_eq!(
            info.subject_pki.subject_public_key.data[0], 0x04,
            "uncompressed"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_router_request_asks_for_its_dns_names() {
        let dir = tmp("dns");
        let mut key = a_key(&dir);
        let names = vec![
            "mesh.updates.vishnefske.com".to_owned(),
            "updates-zenohd.vishnefske.svc.cluster.local".to_owned(),
        ];
        let text = pem(&mut key, "mesh.updates.vishnefske.com", &names).unwrap();
        let der = parse(&text);
        let (_, req) = X509CertificationRequest::from_der(&der).unwrap();
        assert!(signature_verifies(&req), "signed by the key itself");
        let extensions = req
            .requested_extensions()
            .expect("an extensionRequest attribute")
            .collect::<Vec<_>>();
        let san = extensions
            .iter()
            .find_map(|e| match e {
                x509_parser::extensions::ParsedExtension::SubjectAlternativeName(s) => Some(s),
                _ => None,
            })
            .expect("a subjectAltName");
        let got: Vec<_> = san
            .general_names
            .iter()
            .filter_map(|n| match n {
                x509_parser::extensions::GeneralName::DNSName(d) => Some(*d),
                _ => None,
            })
            .collect();
        assert_eq!(got, names, "every name, in order");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_long_request_is_still_well_formed_der() {
        // 64-character name and eight names: past the 127-byte short form,
        // so the long-form length encoding is exercised.
        let dir = tmp("long");
        let mut key = a_key(&dir);
        let cn = format!("tool-{}", "a".repeat(59));
        assert_eq!(cn.len(), MAX_CN);
        let names: Vec<String> = (0..8)
            .map(|i| format!("r{i}.{}.example", "n".repeat(40)))
            .collect();
        let der = der(&mut key, &cn, &names).unwrap();
        assert!(der.len() > 400, "{} bytes", der.len());
        let (rest, req) = X509CertificationRequest::from_der(&der).unwrap();
        assert!(rest.is_empty());
        assert!(signature_verifies(&req), "signed by the key itself");
        assert_eq!(
            req.certification_request_info
                .subject
                .iter_common_name()
                .next()
                .unwrap()
                .as_str()
                .unwrap(),
            cn
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn names_that_x509_cannot_carry_are_refused_before_the_key_is_used() {
        let dir = tmp("names");
        let mut key = a_key(&dir);
        assert_eq!(
            der(&mut key, "", &[]),
            Err(CsrError::Name(String::new())),
            "an empty name"
        );
        let long = "a".repeat(MAX_CN + 1);
        assert!(matches!(der(&mut key, &long, &[]), Err(CsrError::Name(_))));
        assert!(matches!(
            der(&mut key, "kd240-x\ny", &[]),
            Err(CsrError::Name(_))
        ));
        for bad in [
            "",
            "-a.example",
            "a-.example",
            "a..example",
            "A.example",
            "*.example",
            "a_b.example",
            "a.example.",
        ] {
            assert!(!dns_name_ok(bad), "{bad}");
            assert!(matches!(
                der(&mut key, "tool-x", &[bad.to_owned()]),
                Err(CsrError::Dns(_))
            ));
        }
        for ok in ["a", "mesh.updates.vishnefske.com", "a-b.c-d.e"] {
            assert!(dns_name_ok(ok), "{ok}");
        }
        assert!(!dns_name_ok(&format!("{}.example", "a".repeat(64))));
        assert!(dns_name_ok(&format!("{}.example", "a".repeat(63))));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_key_file_is_private_never_overwritten_and_round_trips() {
        let dir = tmp("file");
        let path = dir.join("router.key");
        let (key, public) = FileKey::create(&path).unwrap();
        assert_eq!(public, key.public());
        assert_eq!(public.len(), P256_KEY_LEN);
        assert!(matches!(public[0], 0x02 | 0x03), "compressed SEC1");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text.starts_with("-----BEGIN PRIVATE KEY-----"),
            "PKCS#8 PEM"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        // The same key comes back, and a second create never replaces it.
        assert_eq!(FileKey::read(&path).unwrap().public(), public);
        assert!(FileKey::create(&path).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text, "untouched");
        // A key file is not printed, even in a debug dump.
        assert!(!format!("{key:?}").contains("PRIVATE"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_signing_seed_is_not_a_mesh_key_and_says_so() {
        let dir = tmp("seed");
        let seed = dir.join("payload.key");
        std::fs::write(&seed, [7u8; crate::sign::SEED_LEN]).unwrap();
        let e = FileKey::read(&seed).unwrap_err().to_string();
        assert!(e.contains("Ed25519") && e.contains("--p256"), "{e}");
        let text = dir.join("text.key");
        std::fs::write(&text, "hello").unwrap();
        let e = FileKey::read(&text).unwrap_err().to_string();
        assert!(e.contains("PEM P-256") && !e.contains("Ed25519"), "{e}");
        assert!(FileKey::read(&dir.join("absent")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_sec1_pem_key_is_read_too() {
        // What `openssl ecparam -genkey` writes, and what the CSRs made by
        // scripts/e2e-remote.sh were for.
        use p256::pkcs8::EncodePrivateKey;
        let dir = tmp("sec1");
        let secret = random_p256().unwrap();
        let sec1 = secret.to_sec1_pem(p256::pkcs8::LineEnding::LF).unwrap();
        assert!(sec1.starts_with("-----BEGIN EC PRIVATE KEY-----"));
        let path = dir.join("sec1.key");
        std::fs::write(&path, sec1.as_str()).unwrap();
        let pkcs8 = dir.join("pkcs8.key");
        std::fs::write(
            &pkcs8,
            secret
                .to_pkcs8_pem(p256::pkcs8::LineEnding::LF)
                .unwrap()
                .as_str(),
        )
        .unwrap();
        assert_eq!(
            FileKey::read(&path).unwrap().public(),
            FileKey::read(&pkcs8).unwrap().public(),
            "the same key either way"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn base64_follows_rfc_4648_and_wraps_at_64_characters() {
        assert!(pem_block("X", b"").starts_with("-----BEGIN X-----\n-----END X-----"));
        assert!(pem_block("X", b"f").contains("\nZg==\n"));
        assert!(pem_block("X", b"fo").contains("\nZm8=\n"));
        assert!(pem_block("X", b"foo").contains("\nZm9v\n"));
        assert!(pem_block("X", b"foob").contains("\nZm9vYg==\n"));
        assert!(pem_block("X", &[0xff, 0xef]).contains("\n/+8=\n"));
        let long = pem_block("X", &[0x41; 100]);
        let lines: Vec<_> = long
            .lines()
            .skip(1)
            .take_while(|l| !l.starts_with("---"))
            .collect();
        assert_eq!(lines[0].len(), 64);
        assert!(lines.len() == 3 && lines[2].len() <= 64, "{lines:?}");
    }
}
