//! The parts of an X.509 certificate (RFC 5280) this module needs, read
//! from its DER: the signed part, the issuer and subject, the subject's
//! common name and P-256 key, whether it is a CA, and its extended key
//! usages, and a check of its ECDSA-SHA256 signature by an issuer's key.
//! Only P-256 keys and ecdsa-with-SHA256 signatures are taken: what the
//! mesh CA (`mw-pki`) issues.

use super::der::{self, DerError, Tlv};

/// 1.2.840.10045.2.1 id-ecPublicKey
pub const OID_EC_PUBLIC_KEY: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
/// 1.2.840.10045.3.1.7 prime256v1
pub const OID_P256: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];
/// 1.2.840.10045.4.3.2 ecdsa-with-SHA256
pub const OID_ECDSA_SHA256: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02];
/// 2.5.4.3 commonName
pub const OID_CN: &[u8] = &[0x55, 0x04, 0x03];
const OID_BASIC_CONSTRAINTS: &[u8] = &[0x55, 0x1d, 0x13];
const OID_EXT_KEY_USAGE: &[u8] = &[0x55, 0x1d, 0x25];
/// 1.3.6.1.5.5.7.3.1 / .2
const OID_SERVER_AUTH: &[u8] = &[0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x01];
const OID_CLIENT_AUTH: &[u8] = &[0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x02];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CertError {
    Der(DerError),
    /// Not a P-256 key, or not an ecdsa-with-SHA256 signature.
    Algorithm,
    /// The signature does not verify against the issuer's key.
    Signature,
}

impl From<DerError> for CertError {
    fn from(e: DerError) -> Self {
        CertError::Der(e)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Cert<'a> {
    pub raw: &'a [u8],
    pub tbs: &'a [u8],
    pub issuer: &'a [u8],
    pub subject: &'a [u8],
    /// The uncompressed SEC1 point, 65 bytes.
    pub public_key: &'a [u8],
    /// The signature, DER (ECDSA-Sig-Value).
    pub signature: &'a [u8],
    pub is_ca: bool,
    pub server_auth: bool,
    pub client_auth: bool,
    /// Whether the certificate has an extended key usage extension at all.
    pub has_eku: bool,
}

fn algorithm<'a>(t: &Tlv<'a>) -> Result<(&'a [u8], Option<&'a [u8]>), CertError> {
    if t.tag != der::SEQUENCE {
        return Err(DerError::Unexpected.into());
    }
    let (oid, rest) = der::expect(t.content, der::OID)?;
    let param = if rest.is_empty() {
        None
    } else {
        Some(der::read(rest)?.0.content)
    };
    Ok((oid.content, param))
}

/// The subject's common name, if the Name has one.
pub fn common_name(name: &[u8]) -> Result<Option<&str>, CertError> {
    let (seq, _) = der::expect(name, der::SEQUENCE)?;
    for rdn in der::Elements(seq.content) {
        let rdn = rdn?;
        for atv in der::Elements(rdn.content) {
            let (oid, rest) = der::expect(atv?.content, der::OID)?;
            if oid.content == OID_CN {
                let (v, _) = der::read(rest)?;
                if !matches!(
                    v.tag,
                    der::UTF8_STRING | der::PRINTABLE_STRING | der::IA5_STRING
                ) {
                    return Err(DerError::Unexpected.into());
                }
                return core::str::from_utf8(v.content)
                    .map(Some)
                    .map_err(|_| DerError::Unexpected.into());
            }
        }
    }
    Ok(None)
}

fn next<'a>(it: &mut der::Elements<'a>) -> Result<Tlv<'a>, CertError> {
    Ok(it.next().ok_or(DerError::Truncated)??)
}

pub fn parse(raw: &[u8]) -> Result<Cert<'_>, CertError> {
    let (cert, rest) = der::expect(raw, der::SEQUENCE)?;
    if !rest.is_empty() {
        return Err(DerError::Unexpected.into());
    }
    let (tbs, rest) = der::expect(cert.content, der::SEQUENCE)?;
    let (sig_alg, rest) = der::read(rest)?;
    let (sig, _) = der::read(rest)?;
    if algorithm(&sig_alg)?.0 != OID_ECDSA_SHA256 {
        return Err(CertError::Algorithm);
    }
    let signature = der::bits(&sig)?;

    // TBSCertificate: [0] version, serial, signature, issuer, validity,
    // subject, subjectPublicKeyInfo, [1] [2] unique ids, [3] extensions.
    let mut it = der::Elements(tbs.content);
    let mut t = next(&mut it)?;
    if t.tag == 0xa0 {
        t = next(&mut it)?; // the version; the serial follows
    }
    if t.tag != der::INTEGER {
        return Err(DerError::Unexpected.into());
    }
    let _sig_inner = next(&mut it)?;
    let issuer = next(&mut it)?;
    let _validity = next(&mut it)?;
    let subject = next(&mut it)?;
    let spki = next(&mut it)?;
    if issuer.tag != der::SEQUENCE || subject.tag != der::SEQUENCE || spki.tag != der::SEQUENCE {
        return Err(DerError::Unexpected.into());
    }
    let (alg, rest) = der::read(spki.content)?;
    let (key, _) = der::read(rest)?;
    if algorithm(&alg)? != (OID_EC_PUBLIC_KEY, Some(OID_P256)) {
        return Err(CertError::Algorithm);
    }
    let public_key = der::bits(&key)?;
    if public_key.len() != 65 || public_key[0] != 0x04 {
        return Err(CertError::Algorithm);
    }

    let (mut is_ca, mut server_auth, mut client_auth, mut has_eku) = (false, false, false, false);
    for t in it {
        let t = t?;
        if t.tag != 0xa3 {
            continue;
        }
        let (exts, _) = der::expect(t.content, der::SEQUENCE)?;
        for ext in der::Elements(exts.content) {
            let (oid, mut rest) = der::expect(ext?.content, der::OID)?;
            let (mut v, r) = der::read(rest)?;
            if v.tag == der::BOOLEAN {
                rest = r; // critical
                v = der::read(rest)?.0;
            }
            if v.tag != der::OCTET_STRING {
                return Err(DerError::Unexpected.into());
            }
            if oid.content == OID_BASIC_CONSTRAINTS {
                let (bc, _) = der::expect(v.content, der::SEQUENCE)?;
                if let Some(first) = der::Elements(bc.content).next() {
                    let first = first?;
                    is_ca = first.tag == der::BOOLEAN && first.content == [0xff];
                }
            } else if oid.content == OID_EXT_KEY_USAGE {
                has_eku = true;
                let (seq, _) = der::expect(v.content, der::SEQUENCE)?;
                for p in der::Elements(seq.content) {
                    let p = p?;
                    server_auth |= p.content == OID_SERVER_AUTH;
                    client_auth |= p.content == OID_CLIENT_AUTH;
                }
            }
        }
    }
    Ok(Cert {
        raw,
        tbs: tbs.raw,
        issuer: issuer.raw,
        subject: subject.raw,
        public_key,
        signature,
        is_ca,
        server_auth,
        client_auth,
        has_eku,
    })
}

impl Cert<'_> {
    /// Whether `issuer` signed this certificate: names chained, and the
    /// signature verifies against the issuer's key.
    pub fn signed_by(&self, issuer: &Cert<'_>) -> Result<(), CertError> {
        use p256::ecdsa::signature::Verifier;
        if self.issuer != issuer.subject {
            return Err(CertError::Signature);
        }
        let key = p256::ecdsa::VerifyingKey::from_sec1_bytes(issuer.public_key)
            .map_err(|_| CertError::Algorithm)?;
        let sig =
            p256::ecdsa::Signature::from_der(self.signature).map_err(|_| CertError::Signature)?;
        key.verify(self.tbs, &sig).map_err(|_| CertError::Signature)
    }

    pub fn common_name(&self) -> Result<Option<&str>, CertError> {
        common_name(self.subject)
    }
}
