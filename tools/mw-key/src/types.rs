//! The WebCrypto dictionaries and the `CryptoKey` object.

use std::fmt;

/// A key usage (`KeyUsage` in WebCrypto).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyUsage {
    /// `"encrypt"`
    Encrypt,
    /// `"decrypt"`
    Decrypt,
    /// `"sign"`
    Sign,
    /// `"verify"`
    Verify,
    /// `"deriveKey"`
    DeriveKey,
    /// `"deriveBits"`
    DeriveBits,
    /// `"wrapKey"`
    WrapKey,
    /// `"unwrapKey"`
    UnwrapKey,
}

impl KeyUsage {
    /// Every usage, in WebCrypto's order.
    pub const ALL: [KeyUsage; 8] = [
        KeyUsage::Encrypt,
        KeyUsage::Decrypt,
        KeyUsage::Sign,
        KeyUsage::Verify,
        KeyUsage::DeriveKey,
        KeyUsage::DeriveBits,
        KeyUsage::WrapKey,
        KeyUsage::UnwrapKey,
    ];

    /// The WebCrypto string, e.g. `"deriveKey"`.
    pub fn name(self) -> &'static str {
        match self {
            KeyUsage::Encrypt => "encrypt",
            KeyUsage::Decrypt => "decrypt",
            KeyUsage::Sign => "sign",
            KeyUsage::Verify => "verify",
            KeyUsage::DeriveKey => "deriveKey",
            KeyUsage::DeriveBits => "deriveBits",
            KeyUsage::WrapKey => "wrapKey",
            KeyUsage::UnwrapKey => "unwrapKey",
        }
    }

    /// The usage named `s` (the WebCrypto string).
    pub fn parse(s: &str) -> Option<KeyUsage> {
        KeyUsage::ALL.into_iter().find(|u| u.name() == s)
    }

    fn bit(self) -> u8 {
        1 << (self as u8)
    }
}

/// A set of [`KeyUsage`]s (a `CryptoKey`'s `usages`).
#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct KeyUsages(u8);

impl KeyUsages {
    /// No usage.
    pub const EMPTY: KeyUsages = KeyUsages(0);

    /// The set of `usages` (duplicates collapse).
    pub fn of(usages: &[KeyUsage]) -> Self {
        KeyUsages(usages.iter().fold(0, |acc, u| acc | u.bit()))
    }

    /// Whether `u` is in the set.
    pub fn contains(self, u: KeyUsage) -> bool {
        self.0 & u.bit() != 0
    }

    /// Whether the set is empty.
    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// The usages in both sets.
    pub fn intersect(self, other: KeyUsages) -> KeyUsages {
        KeyUsages(self.0 & other.0)
    }

    /// Whether every usage here is also in `other`.
    pub fn is_subset_of(self, other: KeyUsages) -> bool {
        self.0 & !other.0 == 0
    }

    /// The usages, in WebCrypto's order.
    pub fn iter(self) -> impl Iterator<Item = KeyUsage> {
        KeyUsage::ALL.into_iter().filter(move |u| self.contains(*u))
    }

    /// The usages as a vector.
    pub fn to_vec(self) -> Vec<KeyUsage> {
        self.iter().collect()
    }
}

impl fmt::Debug for KeyUsages {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list()
            .entries(self.iter().map(KeyUsage::name))
            .finish()
    }
}

impl fmt::Display for KeyUsages {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names: Vec<_> = self.iter().map(KeyUsage::name).collect();
        f.write_str(&names.join(","))
    }
}

/// A key's encoding for import and export (`KeyFormat`; JWK is not
/// supported).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyFormat {
    /// `"raw"`: the secret bytes, or an EC public point (uncompressed SEC1
    /// on export; compressed also accepted on import) or the 32 bytes of
    /// an Ed25519 public key.
    Raw,
    /// `"spki"`: DER `SubjectPublicKeyInfo` of a public key.
    Spki,
    /// `"pkcs8"`: DER `PrivateKeyInfo` of a private key.
    Pkcs8,
}

impl KeyFormat {
    /// The WebCrypto string.
    pub fn name(self) -> &'static str {
        match self {
            KeyFormat::Raw => "raw",
            KeyFormat::Spki => "spki",
            KeyFormat::Pkcs8 => "pkcs8",
        }
    }

    /// The format named `s`.
    pub fn parse(s: &str) -> Option<KeyFormat> {
        [KeyFormat::Raw, KeyFormat::Spki, KeyFormat::Pkcs8]
            .into_iter()
            .find(|f| f.name() == s)
    }
}

/// A key's type (`KeyType`: `CryptoKey.type`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyType {
    /// `"public"`
    Public,
    /// `"private"`
    Private,
    /// `"secret"`
    Secret,
}

impl KeyType {
    /// The WebCrypto string.
    pub fn name(self) -> &'static str {
        match self {
            KeyType::Public => "public",
            KeyType::Private => "private",
            KeyType::Secret => "secret",
        }
    }
}

/// An EC curve (`NamedCurve`): P-384 (CNSA 1.0), or P-256 for keys made
/// before the CNSA 1.0 floor (deprecated, see [`crate::suite::deprecated`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NamedCurve {
    /// `"P-256"` (secp256r1, prime256v1). Deprecated.
    P256,
    /// `"P-384"` (secp384r1).
    P384,
}

impl NamedCurve {
    /// The WebCrypto string.
    pub fn name(self) -> &'static str {
        match self {
            NamedCurve::P256 => "P-256",
            NamedCurve::P384 => "P-384",
        }
    }

    /// The digest ECDSA uses on this curve here (SHA-256 on P-256,
    /// SHA-384 on P-384; other pairs are `NotSupportedError`).
    pub fn hash(self) -> HashAlgorithm {
        match self {
            NamedCurve::P256 => HashAlgorithm::Sha256,
            NamedCurve::P384 => HashAlgorithm::Sha384,
        }
    }

    /// The length in bytes of a scalar, of an ECDH secret and of each
    /// half of an ECDSA signature.
    pub fn size(self) -> usize {
        match self {
            NamedCurve::P256 => 32,
            NamedCurve::P384 => 48,
        }
    }
}

/// A digest (`HashAlgorithmIdentifier`): SHA-384 (CNSA 1.0), or SHA-256 for
/// keys made before the floor (deprecated).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HashAlgorithm {
    /// `"SHA-256"`. Deprecated.
    Sha256,
    /// `"SHA-384"`.
    Sha384,
}

impl HashAlgorithm {
    /// The WebCrypto string.
    pub fn name(self) -> &'static str {
        match self {
            HashAlgorithm::Sha256 => "SHA-256",
            HashAlgorithm::Sha384 => "SHA-384",
        }
    }

    /// The digest's length in bytes.
    pub fn output_len(self) -> usize {
        match self {
            HashAlgorithm::Sha256 => 32,
            HashAlgorithm::Sha384 => 48,
        }
    }

    /// The block length in bits: WebCrypto's default HMAC key length.
    pub fn block_bits(self) -> u16 {
        match self {
            HashAlgorithm::Sha256 => 512,
            HashAlgorithm::Sha384 => 1024,
        }
    }
}

/// A key's algorithm (`CryptoKey.algorithm`), and the parameters of
/// `generateKey` (`EcKeyGenParams`, `AesKeyGenParams`, `HmacKeyGenParams`)
/// and of `deriveKey`'s `derivedKeyType`.
///
/// AES lengths are in bits (256, or 128 for a deprecated key; 0 for a token
/// key whose token does not report `CKA_VALUE_LEN`); HMAC lengths in bits,
/// a multiple of 8.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyAlgorithm {
    /// `{name: "ECDSA", namedCurve}`
    Ecdsa {
        /// The curve.
        named_curve: NamedCurve,
    },
    /// `{name: "ECDH", namedCurve}`
    Ecdh {
        /// The curve.
        named_curve: NamedCurve,
    },
    /// `{name: "Ed25519"}`
    Ed25519,
    /// `{name: "AES-GCM", length}`
    AesGcm {
        /// Key length in bits.
        length: u16,
    },
    /// `{name: "AES-KW", length}`
    AesKw {
        /// Key length in bits.
        length: u16,
    },
    /// `{name: "HMAC", hash, length}`
    Hmac {
        /// The digest.
        hash: HashAlgorithm,
        /// Key length in bits.
        length: u16,
    },
    /// `{name: "HKDF"}` (import and derive only; never generated).
    Hkdf,
}

impl KeyAlgorithm {
    /// ECDSA on P-384 (CNSA 1.0).
    pub const ECDSA_P384: KeyAlgorithm = KeyAlgorithm::Ecdsa {
        named_curve: NamedCurve::P384,
    };
    /// ECDH on P-384 (CNSA 1.0).
    pub const ECDH_P384: KeyAlgorithm = KeyAlgorithm::Ecdh {
        named_curve: NamedCurve::P384,
    };
    /// HMAC-SHA-384 with WebCrypto's default key length (the 1024-bit
    /// block).
    pub const HMAC_SHA384: KeyAlgorithm = KeyAlgorithm::Hmac {
        hash: HashAlgorithm::Sha384,
        length: 1024,
    };
    /// ECDSA on P-256. Deprecated: not in CNSA 1.0.
    pub const ECDSA_P256: KeyAlgorithm = KeyAlgorithm::Ecdsa {
        named_curve: NamedCurve::P256,
    };
    /// ECDH on P-256. Deprecated: not in CNSA 1.0.
    pub const ECDH_P256: KeyAlgorithm = KeyAlgorithm::Ecdh {
        named_curve: NamedCurve::P256,
    };
    /// HMAC-SHA-256 with WebCrypto's default key length (the 512-bit
    /// block). Deprecated: not in CNSA 1.0.
    pub const HMAC_SHA256: KeyAlgorithm = KeyAlgorithm::Hmac {
        hash: HashAlgorithm::Sha256,
        length: 512,
    };

    /// The algorithm name, e.g. `"AES-GCM"`.
    pub fn name(&self) -> &'static str {
        match self {
            KeyAlgorithm::Ecdsa { .. } => "ECDSA",
            KeyAlgorithm::Ecdh { .. } => "ECDH",
            KeyAlgorithm::Ed25519 => "Ed25519",
            KeyAlgorithm::AesGcm { .. } => "AES-GCM",
            KeyAlgorithm::AesKw { .. } => "AES-KW",
            KeyAlgorithm::Hmac { .. } => "HMAC",
            KeyAlgorithm::Hkdf => "HKDF",
        }
    }

    /// The import parameters that name the same algorithm.
    pub fn import_algorithm(&self) -> ImportAlgorithm {
        match *self {
            KeyAlgorithm::Ecdsa { named_curve } => ImportAlgorithm::Ecdsa { named_curve },
            KeyAlgorithm::Ecdh { named_curve } => ImportAlgorithm::Ecdh { named_curve },
            KeyAlgorithm::Ed25519 => ImportAlgorithm::Ed25519,
            KeyAlgorithm::AesGcm { .. } => ImportAlgorithm::AesGcm,
            KeyAlgorithm::AesKw { .. } => ImportAlgorithm::AesKw,
            KeyAlgorithm::Hmac { hash, length } => ImportAlgorithm::Hmac {
                hash,
                length: Some(length),
            },
            KeyAlgorithm::Hkdf => ImportAlgorithm::Hkdf,
        }
    }
}

impl fmt::Display for KeyAlgorithm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            KeyAlgorithm::Ecdsa { named_curve } | KeyAlgorithm::Ecdh { named_curve } => {
                write!(f, "{} {}", self.name(), named_curve.name())
            }
            KeyAlgorithm::AesGcm { length: 0 } | KeyAlgorithm::AesKw { length: 0 } => {
                f.write_str(self.name())
            }
            KeyAlgorithm::AesGcm { length } | KeyAlgorithm::AesKw { length } => {
                write!(f, "{}-{length}", self.name())
            }
            KeyAlgorithm::Hmac { hash, length } => {
                write!(f, "HMAC {} ({length} bits)", hash.name())
            }
            KeyAlgorithm::Ed25519 | KeyAlgorithm::Hkdf => f.write_str(self.name()),
        }
    }
}

/// `importKey`'s and `unwrapKey`'s algorithm (`EcKeyImportParams`,
/// `HmacImportParams`, or a bare name: the AES length comes from the data).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportAlgorithm {
    /// `{name: "ECDSA", namedCurve}`
    Ecdsa {
        /// The curve.
        named_curve: NamedCurve,
    },
    /// `{name: "ECDH", namedCurve}`
    Ecdh {
        /// The curve.
        named_curve: NamedCurve,
    },
    /// `{name: "Ed25519"}`
    Ed25519,
    /// `{name: "AES-GCM"}`
    AesGcm,
    /// `{name: "AES-KW"}`
    AesKw,
    /// `{name: "HMAC", hash, length?}`
    Hmac {
        /// The digest.
        hash: HashAlgorithm,
        /// Key length in bits; the data's length when `None`.
        length: Option<u16>,
    },
    /// `{name: "HKDF"}`
    Hkdf,
}

impl ImportAlgorithm {
    /// The algorithm name.
    pub fn name(&self) -> &'static str {
        match self {
            ImportAlgorithm::Ecdsa { .. } => "ECDSA",
            ImportAlgorithm::Ecdh { .. } => "ECDH",
            ImportAlgorithm::Ed25519 => "Ed25519",
            ImportAlgorithm::AesGcm => "AES-GCM",
            ImportAlgorithm::AesKw => "AES-KW",
            ImportAlgorithm::Hmac { .. } => "HMAC",
            ImportAlgorithm::Hkdf => "HKDF",
        }
    }
}

/// `EcdsaParams` (`sign`/`verify` with ECDSA). Signatures are IEEE P1363
/// `r || s` (96 bytes for P-384, 64 for P-256), as in WebCrypto.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EcdsaParams {
    /// The digest of the message.
    pub hash: HashAlgorithm,
}

/// `AesGcmParams`. The output of `encrypt` is the ciphertext followed by
/// the tag, as in WebCrypto.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AesGcmParams<'a> {
    /// The IV. Only 96-bit (12-byte) IVs are supported.
    pub iv: &'a [u8],
    /// Additional authenticated data (`additionalData`).
    pub additional_data: &'a [u8],
    /// Tag length in bits (`tagLength`). Only 128 is supported.
    pub tag_length: u16,
}

impl<'a> AesGcmParams<'a> {
    /// `iv`, no additional data, a 128-bit tag.
    pub fn new(iv: &'a [u8]) -> Self {
        AesGcmParams {
            iv,
            additional_data: &[],
            tag_length: 128,
        }
    }
}

/// `HkdfParams` (`deriveKey` from an HKDF key).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HkdfParams<'a> {
    /// The PRF's digest (SHA-384; SHA-256 is deprecated and refused).
    pub hash: HashAlgorithm,
    /// The salt (empty: HashLen zero bytes, as RFC 5869).
    pub salt: &'a [u8],
    /// The info.
    pub info: &'a [u8],
}

/// `EcdhKeyDeriveParams` (`deriveKey` from an ECDH private key).
#[derive(Debug, Clone, Copy)]
pub struct EcdhKeyDeriveParams<'a, H> {
    /// The peer's ECDH public key.
    pub public: &'a CryptoKey<H>,
}

/// `sign`'s and `verify`'s algorithm.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignAlgorithm {
    /// `{name: "ECDSA", hash}`
    Ecdsa(EcdsaParams),
    /// `{name: "Ed25519"}`
    Ed25519,
    /// `{name: "HMAC"}` (the hash is the key's).
    Hmac,
}

impl SignAlgorithm {
    /// ECDSA with SHA-384 (CNSA 1.0, P-384 keys).
    pub const ECDSA_SHA384: SignAlgorithm = SignAlgorithm::Ecdsa(EcdsaParams {
        hash: HashAlgorithm::Sha384,
    });
    /// ECDSA with SHA-256 (P-256 keys; deprecated, verify only).
    pub const ECDSA_SHA256: SignAlgorithm = SignAlgorithm::Ecdsa(EcdsaParams {
        hash: HashAlgorithm::Sha256,
    });

    /// The algorithm name.
    pub fn name(&self) -> &'static str {
        match self {
            SignAlgorithm::Ecdsa(_) => "ECDSA",
            SignAlgorithm::Ed25519 => "Ed25519",
            SignAlgorithm::Hmac => "HMAC",
        }
    }
}

/// `encrypt`'s and `decrypt`'s algorithm.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CipherAlgorithm<'a> {
    /// `{name: "AES-GCM", iv, additionalData, tagLength}`
    AesGcm(AesGcmParams<'a>),
}

impl CipherAlgorithm<'_> {
    /// The algorithm name.
    pub fn name(&self) -> &'static str {
        "AES-GCM"
    }
}

/// `wrapKey`'s and `unwrapKey`'s algorithm.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WrapAlgorithm<'a> {
    /// `{name: "AES-KW"}` (RFC 3394; the key's encoding must be a multiple
    /// of 8 bytes, at least 16).
    AesKw,
    /// `{name: "AES-GCM", ...}`
    AesGcm(AesGcmParams<'a>),
}

impl WrapAlgorithm<'_> {
    /// The algorithm name.
    pub fn name(&self) -> &'static str {
        match self {
            WrapAlgorithm::AesKw => "AES-KW",
            WrapAlgorithm::AesGcm(_) => "AES-GCM",
        }
    }
}

/// `deriveKey`'s algorithm.
#[derive(Debug, Clone, Copy)]
pub enum DeriveAlgorithm<'a, H> {
    /// `{name: "ECDH", public}`: the leftmost bits of the shared x
    /// coordinate.
    Ecdh(EcdhKeyDeriveParams<'a, H>),
    /// `{name: "HKDF", hash, salt, info}`
    Hkdf(HkdfParams<'a>),
}

impl<H> DeriveAlgorithm<'_, H> {
    /// The algorithm name.
    pub fn name(&self) -> &'static str {
        match self {
            DeriveAlgorithm::Ecdh(_) => "ECDH",
            DeriveAlgorithm::Hkdf(_) => "HKDF",
        }
    }
}

/// A key (`CryptoKey`): its type, algorithm, extractability and usages,
/// fixed when it is made, and the backend's handle to the material.
///
/// The handle never prints key material; a token handle is an object
/// handle.
#[derive(Clone)]
pub struct CryptoKey<H> {
    kind: KeyType,
    algorithm: KeyAlgorithm,
    extractable: bool,
    usages: KeyUsages,
    handle: H,
    label: Option<String>,
}

impl<H> CryptoKey<H> {
    /// A key with these properties. Only this crate makes keys, after the
    /// shared checks ([`crate::rules`]): a caller cannot wrap a handle in
    /// a key with more usages or a different `extractable`.
    pub(crate) fn new(
        kind: KeyType,
        algorithm: KeyAlgorithm,
        extractable: bool,
        usages: KeyUsages,
        handle: H,
        label: Option<String>,
    ) -> Self {
        CryptoKey {
            kind,
            algorithm,
            extractable,
            usages,
            handle,
            label,
        }
    }

    /// `type`: public, private or secret.
    pub fn kind(&self) -> KeyType {
        self.kind
    }

    /// `algorithm`.
    pub fn algorithm(&self) -> KeyAlgorithm {
        self.algorithm
    }

    /// `extractable`.
    pub fn extractable(&self) -> bool {
        self.extractable
    }

    /// `usages`.
    pub fn usages(&self) -> KeyUsages {
        self.usages
    }

    /// The backend's handle.
    pub fn handle(&self) -> &H {
        &self.handle
    }

    /// The label of a token object (`CKA_LABEL`, also its `CKA_ID`);
    /// `None` for software keys and token session objects.
    pub fn label(&self) -> Option<&str> {
        self.label.as_deref()
    }
}

impl<H: fmt::Debug> fmt::Debug for CryptoKey<H> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CryptoKey")
            .field("type", &self.kind.name())
            .field("algorithm", &format_args!("{}", self.algorithm))
            .field("extractable", &self.extractable)
            .field("usages", &self.usages)
            .field("label", &self.label)
            .field("handle", &self.handle)
            .finish()
    }
}

/// `CryptoKeyPair`.
#[derive(Debug, Clone)]
pub struct CryptoKeyPair<H> {
    /// `publicKey` (always extractable).
    pub public_key: CryptoKey<H>,
    /// `privateKey`.
    pub private_key: CryptoKey<H>,
}

/// What `generateKey` returns: a secret key or a key pair.
#[derive(Debug, Clone)]
pub enum CryptoKeyOrPair<H> {
    /// A secret key (AES, HMAC), or a lone public or private key found in
    /// a token.
    Key(CryptoKey<H>),
    /// A key pair (ECDSA, ECDH, Ed25519).
    Pair(CryptoKeyPair<H>),
}

impl<H> CryptoKeyOrPair<H> {
    /// The secret key, if this is one.
    pub fn into_key(self) -> Option<CryptoKey<H>> {
        match self {
            CryptoKeyOrPair::Key(k) => Some(k),
            CryptoKeyOrPair::Pair(_) => None,
        }
    }

    /// The key pair, if this is one.
    pub fn into_pair(self) -> Option<CryptoKeyPair<H>> {
        match self {
            CryptoKeyOrPair::Pair(p) => Some(p),
            CryptoKeyOrPair::Key(_) => None,
        }
    }
}
