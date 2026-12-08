//! The algorithm policy, in one place: what each purpose gets by default
//! ([`DEFAULT_SUITE`]) and which algorithms are deprecated
//! ([`deprecated`], [`DEPRECATED`]).
//!
//! The floor is CNSA 1.0 (CNSSP-15): AES-256, SHA-384, ECDH and ECDSA on
//! P-384. NSA's Cybersecurity Advisory of 2026-12-01, "Immediate Actions to
//! Push Toward Post-Quantum Cryptography"
//! (<https://media.defense.gov/2026/Dec/01/2004039413/-1/-1/0/CSA_Immediate_Actions_Push_Toward_PQC.PDF>),
//! makes CNSA 1.0 the baseline for systems not yet on CNSA 2.0 and asks
//! owners to flag what is in neither: curves other than P-384 or P-521 for
//! ECDH/ECDSA, EdDSA, and so on. Those algorithms are deprecated here:
//! nothing new is made with them, and a key that already exists (a token
//! key made before the floor) may only verify, decrypt and unwrap
//! ([`crate::rules`] enforces it for both backends).
//!
//! This module is the one place to change when moving to CNSA 2.0
//! (ML-DSA-87 for signatures, ML-KEM-1024 for key establishment, LMS/XMSS
//! for firmware signing) once tokens support them: add the suite, point
//! [`DEFAULT_SUITE`] at it, and add what it retires to [`deprecated`].

use crate::error::Result;
use crate::subtle::SubtleCrypto;
use crate::types::{
    CryptoKeyOrPair, EcdsaParams, HashAlgorithm, KeyAlgorithm, KeyType, KeyUsages, NamedCurve,
    SignAlgorithm,
};

/// What a key is for; each purpose has one default algorithm.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    /// Signatures (`sign`/`verify`).
    Sign,
    /// Authenticated encryption (`encrypt`/`decrypt`).
    Encrypt,
    /// Key wrapping (`wrapKey`/`unwrapKey`).
    Wrap,
    /// Key agreement (`deriveKey` from a key pair).
    Agree,
    /// Message authentication codes.
    Mac,
}

impl Purpose {
    /// Every purpose.
    pub const ALL: [Purpose; 5] = [
        Purpose::Sign,
        Purpose::Encrypt,
        Purpose::Wrap,
        Purpose::Agree,
        Purpose::Mac,
    ];

    /// The CLI's name (`--for NAME`).
    pub fn name(self) -> &'static str {
        match self {
            Purpose::Sign => "sign",
            Purpose::Encrypt => "encrypt",
            Purpose::Wrap => "wrap",
            Purpose::Agree => "agree",
            Purpose::Mac => "mac",
        }
    }

    /// The purpose named `s` (`derive` is `agree`).
    pub fn parse(s: &str) -> Option<Purpose> {
        match s {
            "derive" => Some(Purpose::Agree),
            _ => Purpose::ALL.into_iter().find(|p| p.name() == s),
        }
    }
}

/// A suite: the algorithm each purpose gets, and the digest for HKDF.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Suite {
    /// The suite's name.
    pub name: &'static str,
    sign: KeyAlgorithm,
    encrypt: KeyAlgorithm,
    wrap: KeyAlgorithm,
    agree: KeyAlgorithm,
    mac: KeyAlgorithm,
    hash: HashAlgorithm,
}

/// CNSA 1.0: ECDSA P-384 with SHA-384, AES-256-GCM, AES-256-KW, ECDH
/// P-384, HMAC-SHA-384, HKDF-SHA-384.
const CNSA1: Suite = Suite {
    name: "CNSA 1.0",
    sign: KeyAlgorithm::ECDSA_P384,
    encrypt: KeyAlgorithm::AesGcm { length: 256 },
    wrap: KeyAlgorithm::AesKw { length: 256 },
    agree: KeyAlgorithm::ECDH_P384,
    mac: KeyAlgorithm::HMAC_SHA384,
    hash: HashAlgorithm::Sha384,
};

/// The suite the CLI and callers without an opinion use.
pub const DEFAULT_SUITE: Suite = CNSA1;

impl Suite {
    /// CNSA 1.0.
    pub const fn cnsa1() -> Suite {
        CNSA1
    }

    /// The algorithm for `purpose`.
    pub fn for_purpose(&self, purpose: Purpose) -> KeyAlgorithm {
        match purpose {
            Purpose::Sign => self.sign,
            Purpose::Encrypt => self.encrypt,
            Purpose::Wrap => self.wrap,
            Purpose::Agree => self.agree,
            Purpose::Mac => self.mac,
        }
    }

    /// The digest (ECDSA on the sign curve, HKDF).
    pub fn hash(&self) -> HashAlgorithm {
        self.hash
    }

    /// Every usage the algorithm for `purpose` allows (both halves of a
    /// pair): what a key made for it gets by default.
    pub fn usages(&self, purpose: Purpose) -> KeyUsages {
        let name = self.for_purpose(purpose).name();
        let all: Vec<_> = [KeyType::Public, KeyType::Private, KeyType::Secret]
            .into_iter()
            .flat_map(|k| crate::rules::usages_for(name, k).iter())
            .collect();
        KeyUsages::of(&all)
    }

    /// The `sign`/`verify` algorithm for keys made for [`Purpose::Sign`]
    /// (ECDSA with the curve's digest).
    pub fn sign_algorithm(&self) -> SignAlgorithm {
        match self.sign {
            KeyAlgorithm::Ecdsa { named_curve } => SignAlgorithm::Ecdsa(EcdsaParams {
                hash: named_curve.hash(),
            }),
            KeyAlgorithm::Hmac { .. } => SignAlgorithm::Hmac,
            _ => SignAlgorithm::Ecdsa(EcdsaParams { hash: self.hash }),
        }
    }

    /// `generateKey` of the algorithm for `purpose` with its default
    /// [`Suite::usages`]: a key pair (sign, agree) or a secret key
    /// (encrypt, wrap, mac). `extractable` false keeps a private or secret
    /// key in the backend (in a token, `CKA_SENSITIVE`).
    pub fn generate<T: SubtleCrypto>(
        &self,
        backend: &T,
        purpose: Purpose,
        extractable: bool,
    ) -> Result<CryptoKeyOrPair<T::Handle>> {
        backend.generate_key(
            &self.for_purpose(purpose),
            extractable,
            &self.usages(purpose).to_vec(),
        )
    }
}

/// The deprecated algorithms, as the CLI names them (for help and docs;
/// [`deprecated`] decides).
pub const DEPRECATED: [&str; 8] = [
    "ecdsa-p256",
    "ecdh-p256",
    "ed25519",
    "aes-gcm-128",
    "aes-kw-128",
    "hmac-sha256",
    "hkdf-sha256",
    "sha-256 (ECDSA, HMAC, HKDF)",
];

/// Why a key of `algorithm` is deprecated (not in CNSA 1.0), or `None`.
/// An AES key of unknown length (`length` 0: a token that does not report
/// `CKA_VALUE_LEN`) is not taken as deprecated: it cannot be told apart.
pub fn deprecated(algorithm: &KeyAlgorithm) -> Option<String> {
    let why = match *algorithm {
        KeyAlgorithm::Ecdsa {
            named_curve: NamedCurve::P256,
        }
        | KeyAlgorithm::Ecdh {
            named_curve: NamedCurve::P256,
        } => "a curve other than P-384 or P-521",
        KeyAlgorithm::Ed25519 => "EdDSA",
        KeyAlgorithm::AesGcm { length: 128 } | KeyAlgorithm::AesKw { length: 128 } => {
            "AES with a key shorter than 256 bits"
        }
        KeyAlgorithm::Hmac { hash, .. } if deprecated_hash(hash) => "a digest other than SHA-384",
        _ => return None,
    };
    Some(format!(
        "{algorithm} is deprecated: not in CNSA 1.0 ({why}; NSA CSA 2026-12-01)"
    ))
}

/// Whether `hash` is deprecated (SHA-256: CNSA 1.0 is SHA-384).
pub fn deprecated_hash(hash: HashAlgorithm) -> bool {
    hash != HashAlgorithm::Sha384
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_suite_is_cnsa1_and_not_deprecated() {
        let s = Suite::cnsa1();
        assert_eq!(DEFAULT_SUITE, s);
        assert_eq!(s.for_purpose(Purpose::Sign), KeyAlgorithm::ECDSA_P384);
        assert_eq!(
            s.for_purpose(Purpose::Encrypt),
            KeyAlgorithm::AesGcm { length: 256 }
        );
        assert_eq!(
            s.for_purpose(Purpose::Wrap),
            KeyAlgorithm::AesKw { length: 256 }
        );
        assert_eq!(s.for_purpose(Purpose::Agree), KeyAlgorithm::ECDH_P384);
        assert_eq!(s.for_purpose(Purpose::Mac), KeyAlgorithm::HMAC_SHA384);
        assert_eq!(s.hash(), HashAlgorithm::Sha384);
        for p in Purpose::ALL {
            assert_eq!(deprecated(&s.for_purpose(p)), None, "{p:?}");
            assert_eq!(Purpose::parse(p.name()), Some(p));
        }
        assert_eq!(Purpose::parse("derive"), Some(Purpose::Agree));
        use crate::KeyUsage::*;
        assert_eq!(s.usages(Purpose::Sign), KeyUsages::of(&[Sign, Verify]));
        assert_eq!(
            s.usages(Purpose::Encrypt),
            KeyUsages::of(&[Encrypt, Decrypt, WrapKey, UnwrapKey])
        );
        assert_eq!(
            s.usages(Purpose::Wrap),
            KeyUsages::of(&[WrapKey, UnwrapKey])
        );
        assert_eq!(
            s.usages(Purpose::Agree),
            KeyUsages::of(&[DeriveKey, DeriveBits])
        );
        assert_eq!(s.usages(Purpose::Mac), KeyUsages::of(&[Sign, Verify]));
        assert_eq!(s.sign_algorithm(), SignAlgorithm::ECDSA_SHA384);
        assert_eq!(Purpose::parse("frob"), None);
    }

    #[test]
    fn the_pre_cnsa_algorithms_are_deprecated() {
        for a in [
            KeyAlgorithm::ECDSA_P256,
            KeyAlgorithm::ECDH_P256,
            KeyAlgorithm::Ed25519,
            KeyAlgorithm::AesGcm { length: 128 },
            KeyAlgorithm::AesKw { length: 128 },
            KeyAlgorithm::HMAC_SHA256,
        ] {
            let why = deprecated(&a).unwrap_or_else(|| panic!("{a}"));
            assert!(why.contains("deprecated: not in CNSA 1.0"), "{why}");
        }
        assert_eq!(deprecated(&KeyAlgorithm::Hkdf), None);
        assert_eq!(deprecated(&KeyAlgorithm::AesGcm { length: 0 }), None);
        assert!(deprecated_hash(HashAlgorithm::Sha256));
        assert!(!deprecated_hash(HashAlgorithm::Sha384));
    }
}
