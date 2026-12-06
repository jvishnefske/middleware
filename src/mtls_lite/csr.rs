//! A PKCS#10 certificate request (RFC 2986) for the board's own key, made
//! on the board: the subject is one common name, the key the chip's P-256
//! key, and the chip signs (ecdsa-with-SHA256). The request goes out as
//! PEM (`sys/cert/csr`); the private key never leaves the chip.

use super::der::{self, DerError};
use super::pem;
use super::x509::{OID_CN, OID_EC_PUBLIC_KEY, OID_ECDSA_SHA256, OID_P256};
use crate::secure_chip::{SecureChip, Slot};
use heapless::Vec;

/// The largest request: a P-256 key, a 64-character name and a signature
/// fit in under 400 bytes.
pub const MAX_DER: usize = 512;
pub const MAX_PEM: usize = 800;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CsrError<E> {
    Der(DerError),
    /// A name of no characters or more than 64 (X.520 ub-common-name).
    Name,
    /// The chip's public key is not a P-256 point.
    Key,
    Chip(E),
}

impl<E> From<DerError> for CsrError<E> {
    fn from(e: DerError) -> Self {
        CsrError::Der(e)
    }
}

/// SubjectPublicKeyInfo for an uncompressed P-256 point.
pub fn spki(point: &[u8; 65]) -> Result<Vec<u8, 128>, DerError> {
    let mut alg: Vec<u8, 32> = Vec::new();
    der::push(&mut alg, der::OID, OID_EC_PUBLIC_KEY)?;
    der::push(&mut alg, der::OID, OID_P256)?;
    let mut bits: Vec<u8, 66> = Vec::new();
    bits.push(0).map_err(|_| DerError::Full)?;
    bits.extend_from_slice(point).map_err(|_| DerError::Full)?;
    let mut body: Vec<u8, 128> = Vec::new();
    der::push(&mut body, der::SEQUENCE, &alg)?;
    der::push(&mut body, der::BIT_STRING, &bits)?;
    der::wrap(der::SEQUENCE, &body)
}

/// Name ::= SEQUENCE { SET { SEQUENCE { commonName, UTF8String } } }
fn name(cn: &str) -> Result<Vec<u8, 96>, DerError> {
    let mut atv: Vec<u8, 80> = Vec::new();
    der::push(&mut atv, der::OID, OID_CN)?;
    der::push(&mut atv, der::UTF8_STRING, cn.as_bytes())?;
    let atv: Vec<u8, 84> = der::wrap(der::SEQUENCE, &atv)?;
    let rdn: Vec<u8, 88> = der::wrap(der::SET, &atv)?;
    der::wrap(der::SEQUENCE, &rdn)
}

/// The uncompressed point of the chip's key in `slot`.
pub fn point<C: SecureChip>(chip: &mut C, slot: Slot) -> Result<[u8; 65], CsrError<C::Error>> {
    let compressed = chip.public_key(slot).map_err(CsrError::Chip)?;
    let key = p256::PublicKey::from_sec1_bytes(&compressed).map_err(|_| CsrError::Key)?;
    let mut out = [0u8; 65];
    out.copy_from_slice(p256::EncodedPoint::from(key).as_bytes());
    Ok(out)
}

/// The request, DER.
pub fn der<C: SecureChip>(
    chip: &mut C,
    slot: Slot,
    cn: &str,
) -> Result<Vec<u8, MAX_DER>, CsrError<C::Error>> {
    if cn.is_empty() || cn.chars().count() > 64 {
        return Err(CsrError::Name);
    }
    let point = point(chip, slot)?;
    // CertificationRequestInfo: version 0, subject, key, attributes [0] {}.
    let mut info: Vec<u8, MAX_DER> = Vec::new();
    der::push(&mut info, der::INTEGER, &[0])?;
    info.extend_from_slice(&name(cn)?)
        .map_err(|_| DerError::Full)?;
    info.extend_from_slice(&spki(&point)?)
        .map_err(|_| DerError::Full)?;
    der::push(&mut info, 0xa0, &[])?;
    let info: Vec<u8, MAX_DER> = der::wrap(der::SEQUENCE, &info)?;

    let raw = chip.sign(slot, &info).map_err(CsrError::Chip)?;
    let sig = p256::ecdsa::Signature::from_slice(&raw).map_err(|_| CsrError::Key)?;
    let sig_der = sig.to_der();
    let mut bits: Vec<u8, 80> = Vec::new();
    bits.push(0).map_err(|_| DerError::Full)?;
    bits.extend_from_slice(sig_der.as_bytes())
        .map_err(|_| DerError::Full)?;

    let mut alg: Vec<u8, 16> = Vec::new();
    der::push(&mut alg, der::OID, OID_ECDSA_SHA256)?;
    let mut body: Vec<u8, MAX_DER> = Vec::new();
    body.extend_from_slice(&info).map_err(|_| DerError::Full)?;
    der::push(&mut body, der::SEQUENCE, &alg)?;
    der::push(&mut body, der::BIT_STRING, &bits)?;
    Ok(der::wrap(der::SEQUENCE, &body)?)
}

/// The request, PEM ("CERTIFICATE REQUEST"), into `out`; its length.
pub fn pem<C: SecureChip>(
    chip: &mut C,
    slot: Slot,
    cn: &str,
    out: &mut [u8],
) -> Result<usize, CsrError<C::Error>> {
    let d = der(chip, slot, cn)?;
    pem::encode("CERTIFICATE REQUEST", &d, out).ok_or(CsrError::Der(DerError::Full))
}
