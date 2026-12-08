//! Asymmetric key material and its encodings (raw, SPKI, PKCS#8), shared
//! by both backends: the token backend parses and builds the same DER
//! here, so the two cannot disagree on a format.

use crate::error::{Result, data, not_supported};
use crate::types::{KeyAlgorithm, KeyFormat, NamedCurve};
use ed25519_dalek::pkcs8::{DecodePrivateKey as _, DecodePublicKey as _};
use ed25519_dalek::pkcs8::{EncodePrivateKey as _, EncodePublicKey as _};
use std::fmt;
use zeroize::Zeroizing;

/// The curve family of an asymmetric algorithm.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Curve {
    /// NIST P-256 (ECDSA, ECDH; deprecated).
    P256,
    /// NIST P-384 (ECDSA, ECDH).
    P384,
    /// Edwards25519 (Ed25519; deprecated).
    Ed25519,
}

impl Curve {
    /// The curve of an asymmetric algorithm; `None` for secret-key ones.
    pub fn of(alg: &KeyAlgorithm) -> Option<Curve> {
        match alg {
            KeyAlgorithm::Ecdsa {
                named_curve: NamedCurve::P256,
            }
            | KeyAlgorithm::Ecdh {
                named_curve: NamedCurve::P256,
            } => Some(Curve::P256),
            KeyAlgorithm::Ecdsa {
                named_curve: NamedCurve::P384,
            }
            | KeyAlgorithm::Ecdh {
                named_curve: NamedCurve::P384,
            } => Some(Curve::P384),
            KeyAlgorithm::Ed25519 => Some(Curve::Ed25519),
            _ => None,
        }
    }
}

/// A public key.
#[derive(Clone, PartialEq, Eq)]
pub enum PublicMaterial {
    /// A P-256 point.
    P256(p256::PublicKey),
    /// A P-384 point.
    P384(p384::PublicKey),
    /// An Ed25519 key.
    Ed25519(ed25519_dalek::VerifyingKey),
}

impl fmt::Debug for PublicMaterial {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?} public {}", self.curve(), hex(&self.raw()))
    }
}

impl PublicMaterial {
    /// The curve.
    pub fn curve(&self) -> Curve {
        match self {
            PublicMaterial::P256(_) => Curve::P256,
            PublicMaterial::P384(_) => Curve::P384,
            PublicMaterial::Ed25519(_) => Curve::Ed25519,
        }
    }

    /// The raw form: uncompressed SEC1 (65 bytes on P-256, 97 on P-384) or
    /// the 32 Ed25519 bytes.
    pub fn raw(&self) -> Vec<u8> {
        match self {
            PublicMaterial::P256(k) => {
                use p256::elliptic_curve::sec1::ToEncodedPoint as _;
                k.to_encoded_point(false).as_bytes().to_vec()
            }
            PublicMaterial::P384(k) => {
                use p384::elliptic_curve::sec1::ToEncodedPoint as _;
                k.to_encoded_point(false).as_bytes().to_vec()
            }
            PublicMaterial::Ed25519(k) => k.as_bytes().to_vec(),
        }
    }

    /// DER `SubjectPublicKeyInfo`.
    pub fn spki(&self) -> Result<Vec<u8>> {
        let doc = match self {
            PublicMaterial::P256(k) => {
                use p256::pkcs8::EncodePublicKey as _;
                k.to_public_key_der()
            }
            PublicMaterial::P384(k) => {
                use p384::pkcs8::EncodePublicKey as _;
                k.to_public_key_der()
            }
            PublicMaterial::Ed25519(k) => k.to_public_key_der(),
        };
        doc.map(|d| d.as_bytes().to_vec())
            .map_err(|e| crate::error::operation(format!("encoding SPKI: {e}")))
    }

    /// Parses `bytes` as a `curve` public key in `format` (raw or SPKI).
    pub fn parse(curve: Curve, format: KeyFormat, bytes: &[u8]) -> Result<Self> {
        match (curve, format) {
            (Curve::P256, KeyFormat::Raw) => p256::PublicKey::from_sec1_bytes(bytes)
                .map(PublicMaterial::P256)
                .map_err(|_| data("not a P-256 point (SEC1)")),
            (Curve::P256, KeyFormat::Spki) => {
                use p256::pkcs8::DecodePublicKey as _;
                p256::PublicKey::from_public_key_der(bytes)
                    .map(PublicMaterial::P256)
                    .map_err(|_| data("not a P-256 SubjectPublicKeyInfo"))
            }
            (Curve::P384, KeyFormat::Raw) => p384::PublicKey::from_sec1_bytes(bytes)
                .map(PublicMaterial::P384)
                .map_err(|_| data("not a P-384 point (SEC1)")),
            (Curve::P384, KeyFormat::Spki) => {
                use p384::pkcs8::DecodePublicKey as _;
                p384::PublicKey::from_public_key_der(bytes)
                    .map(PublicMaterial::P384)
                    .map_err(|_| data("not a P-384 SubjectPublicKeyInfo"))
            }
            (Curve::Ed25519, KeyFormat::Raw) => <[u8; 32]>::try_from(bytes)
                .ok()
                .and_then(|b| ed25519_dalek::VerifyingKey::from_bytes(&b).ok())
                .map(PublicMaterial::Ed25519)
                .ok_or_else(|| data("not a 32-byte Ed25519 public key")),
            (Curve::Ed25519, KeyFormat::Spki) => {
                ed25519_dalek::VerifyingKey::from_public_key_der(bytes)
                    .map(PublicMaterial::Ed25519)
                    .map_err(|_| data("not an Ed25519 SubjectPublicKeyInfo"))
            }
            (_, KeyFormat::Pkcs8) => Err(not_supported("pkcs8 is a private key format")),
        }
    }
}

/// A private key; zeroed on drop (the inner types zeroize themselves).
#[derive(Clone)]
pub enum PrivateMaterial {
    /// A P-256 scalar.
    P256(p256::SecretKey),
    /// A P-384 scalar.
    P384(p384::SecretKey),
    /// An Ed25519 seed.
    Ed25519(ed25519_dalek::SigningKey),
}

impl fmt::Debug for PrivateMaterial {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?} private (hidden)", self.curve())
    }
}

impl PrivateMaterial {
    /// The curve.
    pub fn curve(&self) -> Curve {
        match self {
            PrivateMaterial::P256(_) => Curve::P256,
            PrivateMaterial::P384(_) => Curve::P384,
            PrivateMaterial::Ed25519(_) => Curve::Ed25519,
        }
    }

    /// The matching public key.
    pub fn public(&self) -> PublicMaterial {
        match self {
            PrivateMaterial::P256(k) => PublicMaterial::P256(k.public_key()),
            PrivateMaterial::P384(k) => PublicMaterial::P384(k.public_key()),
            PrivateMaterial::Ed25519(k) => PublicMaterial::Ed25519(k.verifying_key()),
        }
    }

    /// The scalar (32 or 48 bytes, big-endian) or the Ed25519 seed:
    /// `CKA_VALUE`.
    pub fn value(&self) -> Zeroizing<Vec<u8>> {
        Zeroizing::new(match self {
            PrivateMaterial::P256(k) => k.to_bytes().to_vec(),
            PrivateMaterial::P384(k) => k.to_bytes().to_vec(),
            PrivateMaterial::Ed25519(k) => k.to_bytes().to_vec(),
        })
    }

    /// From a `CKA_VALUE`: a big-endian scalar (leading zeros may be
    /// missing) or an Ed25519 seed, bare or in a DER OCTET STRING.
    pub fn from_value(curve: Curve, value: &[u8]) -> Result<Self> {
        match curve {
            Curve::P256 => {
                if value.len() > 32 {
                    return Err(data("a P-256 scalar is at most 32 bytes"));
                }
                let mut padded = Zeroizing::new([0u8; 32]);
                padded[32 - value.len()..].copy_from_slice(value);
                p256::SecretKey::from_bytes(&(*padded).into())
                    .map(PrivateMaterial::P256)
                    .map_err(|_| data("not a P-256 scalar"))
            }
            Curve::P384 => {
                if value.len() > 48 {
                    return Err(data("a P-384 scalar is at most 48 bytes"));
                }
                let mut padded = Zeroizing::new([0u8; 48]);
                padded[48 - value.len()..].copy_from_slice(value);
                p384::SecretKey::from_bytes(&(*padded).into())
                    .map(PrivateMaterial::P384)
                    .map_err(|_| data("not a P-384 scalar"))
            }
            Curve::Ed25519 => {
                let seed = unwrap_octet_string(value);
                let seed: [u8; 32] = seed
                    .try_into()
                    .map_err(|_| data("an Ed25519 private key is 32 bytes"))?;
                let seed = Zeroizing::new(seed);
                Ok(PrivateMaterial::Ed25519(
                    ed25519_dalek::SigningKey::from_bytes(&seed),
                ))
            }
        }
    }

    /// DER `PrivateKeyInfo`.
    pub fn pkcs8(&self) -> Result<Zeroizing<Vec<u8>>> {
        let doc = match self {
            PrivateMaterial::P256(k) => {
                use p256::pkcs8::EncodePrivateKey as _;
                k.to_pkcs8_der()
            }
            PrivateMaterial::P384(k) => {
                use p384::pkcs8::EncodePrivateKey as _;
                k.to_pkcs8_der()
            }
            // RFC 8410 v1, without the public key, as browsers export it
            // (48 bytes, so AES-KW can wrap it).
            PrivateMaterial::Ed25519(k) => ed25519_dalek::pkcs8::KeypairBytes {
                secret_key: k.to_bytes(),
                public_key: None,
            }
            .to_pkcs8_der(),
        };
        doc.map(|d| Zeroizing::new(d.as_bytes().to_vec()))
            .map_err(|e| crate::error::operation(format!("encoding PKCS#8: {e}")))
    }

    /// Parses a `curve` DER `PrivateKeyInfo`.
    pub fn parse_pkcs8(curve: Curve, bytes: &[u8]) -> Result<Self> {
        match curve {
            Curve::P256 => {
                use p256::pkcs8::DecodePrivateKey as _;
                p256::SecretKey::from_pkcs8_der(bytes)
                    .map(PrivateMaterial::P256)
                    .map_err(|_| data("not a P-256 PKCS#8 private key"))
            }
            Curve::P384 => {
                use p384::pkcs8::DecodePrivateKey as _;
                p384::SecretKey::from_pkcs8_der(bytes)
                    .map(PrivateMaterial::P384)
                    .map_err(|_| data("not a P-384 PKCS#8 private key"))
            }
            Curve::Ed25519 => ed25519_dalek::SigningKey::from_pkcs8_der(bytes)
                .map(PrivateMaterial::Ed25519)
                .map_err(|_| data("not an Ed25519 PKCS#8 private key")),
        }
    }
}

/// Strips the DER OCTET STRING wrapper some modules put around
/// `CKA_EC_POINT` or an EdDSA `CKA_VALUE` (PKCS#11 requires it on the
/// point; a few return the bare bytes). Short and one-byte long form
/// lengths (a P-384 point is 97 bytes; a long form is 0x81 n).
pub fn unwrap_octet_string(bytes: &[u8]) -> &[u8] {
    match bytes {
        [0x04, n, rest @ ..] if usize::from(*n) == rest.len() && *n < 0x80 => rest,
        [0x04, 0x81, n, rest @ ..] if usize::from(*n) == rest.len() && *n >= 0x80 => rest,
        _ => bytes,
    }
}

/// `bytes` as a DER OCTET STRING (`CKA_EC_POINT`).
pub fn octet_string(bytes: &[u8]) -> Vec<u8> {
    let mut der = vec![0x04];
    match bytes.len() {
        n @ 0..0x80 => der.push(n as u8),
        n @ 0x80..0x100 => der.extend_from_slice(&[0x81, n as u8]),
        n => der.extend_from_slice(&[0x82, (n >> 8) as u8, n as u8]),
    }
    der.extend_from_slice(bytes);
    der
}

/// Lower-case hex.
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Parses hex (whitespace ignored, either case).
pub fn unhex(s: &str) -> Option<Vec<u8>> {
    let digits: Vec<u8> = s.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if !digits.len().is_multiple_of(2) {
        return None;
    }
    digits
        .chunks(2)
        .map(|p| {
            let hi = (p[0] as char).to_digit(16)?;
            let lo = (p[1] as char).to_digit(16)?;
            Some((hi * 16 + lo) as u8)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_round_trips() {
        assert_eq!(hex(&[0, 0xab, 0x10]), "00ab10");
        assert_eq!(unhex("00 AB\n10").unwrap(), vec![0, 0xab, 0x10]);
        assert!(unhex("abc").is_none());
        assert!(unhex("zz").is_none());
    }

    #[test]
    fn p256_values_are_padded_and_ed25519_values_unwrapped() {
        let mut v = [0u8; 32];
        v[31] = 7;
        let a = PrivateMaterial::from_value(Curve::P256, &v).unwrap();
        let b = PrivateMaterial::from_value(Curve::P256, &[7]).unwrap();
        assert_eq!(a.value(), b.value());
        let mut wrapped = vec![0x04, 32];
        wrapped.extend_from_slice(&[9; 32]);
        let c = PrivateMaterial::from_value(Curve::Ed25519, &wrapped).unwrap();
        assert_eq!(*c.value(), vec![9; 32]);
        assert!(PrivateMaterial::from_value(Curve::Ed25519, &[1; 31]).is_err());
        assert!(PrivateMaterial::from_value(Curve::P256, &[0; 32]).is_err());
        let d = PrivateMaterial::from_value(Curve::P384, &[5]).unwrap();
        assert_eq!(d.value().len(), 48);
        assert!(PrivateMaterial::from_value(Curve::P384, &[1; 49]).is_err());
        assert!(!format!("{c:?}").contains("0909"));
    }

    #[test]
    fn encodings_round_trip() {
        for curve in [Curve::P256, Curve::P384, Curve::Ed25519] {
            let k = match curve {
                Curve::P256 => PrivateMaterial::from_value(curve, &[0x20; 32]).unwrap(),
                Curve::P384 => PrivateMaterial::from_value(curve, &[0x22; 48]).unwrap(),
                Curve::Ed25519 => PrivateMaterial::from_value(curve, &[0x21; 32]).unwrap(),
            };
            let p = k.public();
            for f in [KeyFormat::Raw, KeyFormat::Spki] {
                let bytes = if f == KeyFormat::Raw {
                    p.raw()
                } else {
                    p.spki().unwrap()
                };
                assert_eq!(PublicMaterial::parse(curve, f, &bytes).unwrap(), p);
            }
            let der = k.pkcs8().unwrap();
            let back = PrivateMaterial::parse_pkcs8(curve, &der).unwrap();
            assert_eq!(back.value(), k.value());
            assert_eq!(unwrap_octet_string(&octet_string(&p.raw())), p.raw());
        }
    }
}
