//! The [`SubtleCrypto`] trait and the shared implementation of it over a
//! [`Backend`].

use crate::error::{Result, invalid_access, operation};
use crate::material::{Curve, PrivateMaterial, PublicMaterial};
use crate::rules::{self, Generate};
use crate::types::{
    AesGcmParams, CipherAlgorithm, CryptoKey, CryptoKeyOrPair, CryptoKeyPair, DeriveAlgorithm,
    HkdfParams, ImportAlgorithm, KeyAlgorithm, KeyFormat, KeyType, KeyUsage, KeyUsages,
    SignAlgorithm, WrapAlgorithm,
};
use std::fmt;
use zeroize::Zeroizing;

/// WebCrypto's `SubtleCrypto`, synchronously.
///
/// The ten methods are `crypto.subtle`'s, in snake case, with the same
/// arguments in the same order: algorithm parameters, key(s), data,
/// `extractable`, usages. They block (a PKCS#11 call does); a browser
/// backend would wrap each in a `Promise` / `async fn` and keep the rest.
///
/// Every implementation in this crate goes through the same checks
/// ([`crate::rules`]) before the backend sees a call, so the refusals and
/// their [`crate::Error`] names do not depend on the backend.
pub trait SubtleCrypto {
    /// The backend's reference to key material: an `Arc` of the material
    /// in software, an object handle in a token.
    type Handle: Clone + fmt::Debug;

    /// `generateKey(algorithm, extractable, keyUsages)`: a secret key
    /// (AES, HMAC) or a key pair (ECDSA, ECDH, Ed25519). A pair's public
    /// key is always extractable; the usages are split as WebCrypto splits
    /// them (`verify` to the public key, `sign`/`deriveKey`/`deriveBits` to
    /// the private key).
    fn generate_key(
        &self,
        algorithm: &KeyAlgorithm,
        extractable: bool,
        key_usages: &[KeyUsage],
    ) -> Result<CryptoKeyOrPair<Self::Handle>>;

    /// `deriveKey(algorithm, baseKey, derivedKeyType, extractable,
    /// keyUsages)`: ECDH from a private key and the peer's public key, or
    /// HKDF from an HKDF key, into an AES, HMAC (or, from ECDH, HKDF) key.
    fn derive_key(
        &self,
        algorithm: &DeriveAlgorithm<'_, Self::Handle>,
        base_key: &CryptoKey<Self::Handle>,
        derived_key_type: &KeyAlgorithm,
        extractable: bool,
        key_usages: &[KeyUsage],
    ) -> Result<CryptoKey<Self::Handle>>;

    /// `importKey(format, keyData, algorithm, extractable, keyUsages)`.
    fn import_key(
        &self,
        format: KeyFormat,
        key_data: &[u8],
        algorithm: &ImportAlgorithm,
        extractable: bool,
        key_usages: &[KeyUsage],
    ) -> Result<CryptoKey<Self::Handle>>;

    /// `exportKey(format, key)`; zeroed when dropped.
    fn export_key(
        &self,
        format: KeyFormat,
        key: &CryptoKey<Self::Handle>,
    ) -> Result<Zeroizing<Vec<u8>>>;

    /// `wrapKey(format, key, wrappingKey, wrapAlgorithm)`: `key` exported
    /// in `format` and encrypted with `wrapping_key` (inside the token
    /// where it can).
    fn wrap_key(
        &self,
        format: KeyFormat,
        key: &CryptoKey<Self::Handle>,
        wrapping_key: &CryptoKey<Self::Handle>,
        wrap_algorithm: &WrapAlgorithm<'_>,
    ) -> Result<Vec<u8>>;

    /// `unwrapKey(format, wrappedKey, unwrappingKey, unwrapAlgorithm,
    /// unwrappedKeyAlgorithm, extractable, keyUsages)`.
    #[allow(clippy::too_many_arguments)] // WebCrypto's seven arguments.
    fn unwrap_key(
        &self,
        format: KeyFormat,
        wrapped_key: &[u8],
        unwrapping_key: &CryptoKey<Self::Handle>,
        unwrap_algorithm: &WrapAlgorithm<'_>,
        unwrapped_key_algorithm: &ImportAlgorithm,
        extractable: bool,
        key_usages: &[KeyUsage],
    ) -> Result<CryptoKey<Self::Handle>>;

    /// `encrypt(algorithm, key, data)`.
    fn encrypt(
        &self,
        algorithm: &CipherAlgorithm<'_>,
        key: &CryptoKey<Self::Handle>,
        data: &[u8],
    ) -> Result<Vec<u8>>;

    /// `decrypt(algorithm, key, data)`; a tag that does not verify is an
    /// `OperationError`.
    fn decrypt(
        &self,
        algorithm: &CipherAlgorithm<'_>,
        key: &CryptoKey<Self::Handle>,
        data: &[u8],
    ) -> Result<Vec<u8>>;

    /// `sign(algorithm, key, data)`. ECDSA signatures are `r || s` with a
    /// low S.
    fn sign(
        &self,
        algorithm: &SignAlgorithm,
        key: &CryptoKey<Self::Handle>,
        data: &[u8],
    ) -> Result<Vec<u8>>;

    /// `verify(algorithm, key, signature, data)`: `Ok(false)` for a
    /// signature that does not verify (of any length).
    fn verify(
        &self,
        algorithm: &SignAlgorithm,
        key: &CryptoKey<Self::Handle>,
        signature: &[u8],
        data: &[u8],
    ) -> Result<bool>;
}

/// The primitives a backend provides. [`SubtleCrypto`] is implemented for
/// every `Backend`, with the shared checks ([`crate::rules`]) and the
/// encodings ([`crate::material`]) in front: a backend sees only calls
/// that WebCrypto would allow, with parsed key material, and need not
/// repeat any check.
pub trait Backend {
    /// See [`SubtleCrypto::Handle`].
    type Handle: Clone + fmt::Debug;

    /// The label the keys this backend makes get ([`CryptoKey::label`]).
    fn label(&self) -> Option<String> {
        None
    }

    /// A key pair on `curve` for `algorithm`: `(public, private)`.
    fn generate_pair(
        &self,
        algorithm: &KeyAlgorithm,
        curve: Curve,
        extractable: bool,
        public: KeyUsages,
        private: KeyUsages,
    ) -> Result<(Self::Handle, Self::Handle)>;

    /// A random secret key of `len` bytes.
    fn generate_secret(
        &self,
        algorithm: &KeyAlgorithm,
        len: usize,
        extractable: bool,
        usages: KeyUsages,
    ) -> Result<Self::Handle>;

    /// A public key.
    fn import_public(
        &self,
        algorithm: &KeyAlgorithm,
        key: &PublicMaterial,
        usages: KeyUsages,
    ) -> Result<Self::Handle>;

    /// A private key.
    fn import_private(
        &self,
        algorithm: &KeyAlgorithm,
        key: &PrivateMaterial,
        extractable: bool,
        usages: KeyUsages,
    ) -> Result<Self::Handle>;

    /// A secret key.
    fn import_secret(
        &self,
        algorithm: &KeyAlgorithm,
        key: &[u8],
        extractable: bool,
        usages: KeyUsages,
    ) -> Result<Self::Handle>;

    /// A public key's material.
    fn export_public(&self, key: &CryptoKey<Self::Handle>) -> Result<PublicMaterial>;

    /// An (extractable) private key's material.
    fn export_private(&self, key: &CryptoKey<Self::Handle>) -> Result<PrivateMaterial>;

    /// An (extractable) secret key's bytes.
    fn export_secret(&self, key: &CryptoKey<Self::Handle>) -> Result<Zeroizing<Vec<u8>>>;

    /// The first `len` bytes of the ECDH shared secret as a `derived` key.
    #[allow(clippy::too_many_arguments)]
    fn derive_ecdh(
        &self,
        private: &CryptoKey<Self::Handle>,
        public: &CryptoKey<Self::Handle>,
        derived: &KeyAlgorithm,
        len: usize,
        extractable: bool,
        usages: KeyUsages,
    ) -> Result<Self::Handle>;

    /// `len` bytes of HKDF output as a `derived` key.
    #[allow(clippy::too_many_arguments)]
    fn derive_hkdf(
        &self,
        base: &CryptoKey<Self::Handle>,
        params: &HkdfParams<'_>,
        derived: &KeyAlgorithm,
        len: usize,
        extractable: bool,
        usages: KeyUsages,
    ) -> Result<Self::Handle>;

    /// AES-GCM; `encrypt` false decrypts (and checks the tag).
    fn aes_gcm(
        &self,
        encrypt: bool,
        key: &CryptoKey<Self::Handle>,
        params: &AesGcmParams<'_>,
        data: &[u8],
    ) -> Result<Vec<u8>>;

    /// AES-KW (RFC 3394) of bytes the host holds; `wrap` false unwraps.
    fn aes_kw(&self, wrap: bool, key: &CryptoKey<Self::Handle>, data: &[u8]) -> Result<Vec<u8>>;

    /// A signature (ECDSA `r || s` with low S, Ed25519, HMAC).
    fn sign(
        &self,
        algorithm: &SignAlgorithm,
        key: &CryptoKey<Self::Handle>,
        data: &[u8],
    ) -> Result<Vec<u8>>;

    /// Whether `signature` (of the right length) verifies.
    fn verify(
        &self,
        algorithm: &SignAlgorithm,
        key: &CryptoKey<Self::Handle>,
        signature: &[u8],
        data: &[u8],
    ) -> Result<bool>;

    /// Wraps `key` without the host seeing it (`C_WrapKey`); `None` falls
    /// back to export + encrypt.
    fn wrap_native(
        &self,
        _format: KeyFormat,
        _key: &CryptoKey<Self::Handle>,
        _wrapping_key: &CryptoKey<Self::Handle>,
        _algorithm: &WrapAlgorithm<'_>,
    ) -> Result<Option<Vec<u8>>> {
        Ok(None)
    }

    /// Unwraps a `kind` key without the host seeing it (`C_UnwrapKey`);
    /// `None` falls back to decrypt + import.
    #[allow(clippy::too_many_arguments)]
    fn unwrap_native(
        &self,
        _format: KeyFormat,
        _wrapped: &[u8],
        _unwrapping_key: &CryptoKey<Self::Handle>,
        _algorithm: &WrapAlgorithm<'_>,
        _kind: KeyType,
        _key_algorithm: &ImportAlgorithm,
        _extractable: bool,
        _usages: KeyUsages,
    ) -> Result<Option<(Self::Handle, KeyAlgorithm)>> {
        Ok(None)
    }
}

fn curve_of(algorithm: &KeyAlgorithm) -> Result<Curve> {
    Curve::of(algorithm).ok_or_else(|| operation(format!("{} has no curve", algorithm.name())))
}

impl<B: Backend> SubtleCrypto for B {
    type Handle = B::Handle;

    fn generate_key(
        &self,
        algorithm: &KeyAlgorithm,
        extractable: bool,
        key_usages: &[KeyUsage],
    ) -> Result<CryptoKeyOrPair<B::Handle>> {
        let label = self.label();
        match rules::check_generate(algorithm, key_usages)? {
            Generate::Pair { public, private } => {
                let curve = curve_of(algorithm)?;
                let (ph, sh) =
                    self.generate_pair(algorithm, curve, extractable, public, private)?;
                Ok(CryptoKeyOrPair::Pair(CryptoKeyPair {
                    public_key: CryptoKey::new(
                        KeyType::Public,
                        *algorithm,
                        true,
                        public,
                        ph,
                        label.clone(),
                    ),
                    private_key: CryptoKey::new(
                        KeyType::Private,
                        *algorithm,
                        extractable,
                        private,
                        sh,
                        label,
                    ),
                }))
            }
            Generate::Secret(usages) => {
                let len = rules::derived_length(algorithm)?
                    .ok_or_else(|| operation("a key without a length"))?;
                let h = self.generate_secret(algorithm, len, extractable, usages)?;
                Ok(CryptoKeyOrPair::Key(CryptoKey::new(
                    KeyType::Secret,
                    *algorithm,
                    extractable,
                    usages,
                    h,
                    label,
                )))
            }
        }
    }

    fn derive_key(
        &self,
        algorithm: &DeriveAlgorithm<'_, B::Handle>,
        base_key: &CryptoKey<B::Handle>,
        derived_key_type: &KeyAlgorithm,
        extractable: bool,
        key_usages: &[KeyUsage],
    ) -> Result<CryptoKey<B::Handle>> {
        rules::check_use(base_key, algorithm.name(), KeyUsage::DeriveKey)?;
        let len = rules::derived_length(derived_key_type)?;
        let usages = rules::check_derived(derived_key_type, extractable, key_usages)?;
        let h = match algorithm {
            DeriveAlgorithm::Ecdh(p) => {
                rules::check_kind(base_key, KeyType::Private)?;
                let public = p.public;
                if public.kind() != KeyType::Public || public.algorithm().name() != "ECDH" {
                    return Err(invalid_access(
                        "the ECDH public parameter is not an ECDH public key",
                    ));
                }
                if public.algorithm() != base_key.algorithm() {
                    return Err(invalid_access("the ECDH keys are on different curves"));
                }
                let len = len.unwrap_or(32);
                if len > 32 {
                    return Err(operation(format!(
                        "ECDH on P-256 gives 256 bits, not {}",
                        len * 8
                    )));
                }
                self.derive_ecdh(base_key, public, derived_key_type, len, extractable, usages)?
            }
            DeriveAlgorithm::Hkdf(p) => {
                let len = len.ok_or_else(|| operation("HKDF into an HKDF key has no length"))?;
                if len > 255 * 32 {
                    return Err(operation("HKDF-SHA-256 gives at most 8160 bytes"));
                }
                self.derive_hkdf(base_key, p, derived_key_type, len, extractable, usages)?
            }
        };
        Ok(CryptoKey::new(
            KeyType::Secret,
            *derived_key_type,
            extractable,
            usages,
            h,
            self.label(),
        ))
    }

    fn import_key(
        &self,
        format: KeyFormat,
        key_data: &[u8],
        algorithm: &ImportAlgorithm,
        extractable: bool,
        key_usages: &[KeyUsage],
    ) -> Result<CryptoKey<B::Handle>> {
        let (kind, usages) = rules::check_import(format, algorithm, extractable, key_usages)?;
        let (alg, h) = match kind {
            KeyType::Public | KeyType::Private => {
                let alg = rules::asymmetric_algorithm(algorithm)
                    .ok_or_else(|| operation("not a key-pair algorithm"))?;
                let curve = curve_of(&alg)?;
                let h = if kind == KeyType::Public {
                    let m = PublicMaterial::parse(curve, format, key_data)?;
                    self.import_public(&alg, &m, usages)?
                } else {
                    let m = PrivateMaterial::parse_pkcs8(curve, key_data)?;
                    self.import_private(&alg, &m, extractable, usages)?
                };
                (alg, h)
            }
            KeyType::Secret => {
                let alg = rules::secret_algorithm(algorithm, key_data.len())?;
                (
                    alg,
                    self.import_secret(&alg, key_data, extractable, usages)?,
                )
            }
        };
        Ok(CryptoKey::new(
            kind,
            alg,
            extractable,
            usages,
            h,
            self.label(),
        ))
    }

    fn export_key(
        &self,
        format: KeyFormat,
        key: &CryptoKey<B::Handle>,
    ) -> Result<Zeroizing<Vec<u8>>> {
        rules::check_export(format, key)?;
        match (key.kind(), format) {
            (KeyType::Secret, _) => self.export_secret(key),
            (KeyType::Public, KeyFormat::Raw) => Ok(Zeroizing::new(self.export_public(key)?.raw())),
            (KeyType::Public, _) => Ok(Zeroizing::new(self.export_public(key)?.spki()?)),
            (KeyType::Private, _) => self.export_private(key)?.pkcs8(),
        }
    }

    fn wrap_key(
        &self,
        format: KeyFormat,
        key: &CryptoKey<B::Handle>,
        wrapping_key: &CryptoKey<B::Handle>,
        wrap_algorithm: &WrapAlgorithm<'_>,
    ) -> Result<Vec<u8>> {
        rules::check_use(wrapping_key, wrap_algorithm.name(), KeyUsage::WrapKey)?;
        if let WrapAlgorithm::AesGcm(p) = wrap_algorithm {
            rules::check_gcm(p)?;
        }
        rules::check_export(format, key)?;
        if let Some(w) = self.wrap_native(format, key, wrapping_key, wrap_algorithm)? {
            return Ok(w);
        }
        let bytes = self.export_key(format, key)?;
        match wrap_algorithm {
            WrapAlgorithm::AesKw => {
                rules::check_kw_input(bytes.len())?;
                self.aes_kw(true, wrapping_key, &bytes)
            }
            WrapAlgorithm::AesGcm(p) => self.aes_gcm(true, wrapping_key, p, &bytes),
        }
    }

    fn unwrap_key(
        &self,
        format: KeyFormat,
        wrapped_key: &[u8],
        unwrapping_key: &CryptoKey<B::Handle>,
        unwrap_algorithm: &WrapAlgorithm<'_>,
        unwrapped_key_algorithm: &ImportAlgorithm,
        extractable: bool,
        key_usages: &[KeyUsage],
    ) -> Result<CryptoKey<B::Handle>> {
        rules::check_use(unwrapping_key, unwrap_algorithm.name(), KeyUsage::UnwrapKey)?;
        if let WrapAlgorithm::AesGcm(p) = unwrap_algorithm {
            rules::check_gcm(p)?;
        }
        let (kind, usages) =
            rules::check_import(format, unwrapped_key_algorithm, extractable, key_usages)?;
        if let Some((h, alg)) = self.unwrap_native(
            format,
            wrapped_key,
            unwrapping_key,
            unwrap_algorithm,
            kind,
            unwrapped_key_algorithm,
            extractable,
            usages,
        )? {
            return Ok(CryptoKey::new(
                kind,
                alg,
                extractable,
                usages,
                h,
                self.label(),
            ));
        }
        let bytes = Zeroizing::new(match unwrap_algorithm {
            WrapAlgorithm::AesKw => {
                if wrapped_key.len() < 24 || !wrapped_key.len().is_multiple_of(8) {
                    return Err(operation(
                        "an AES-KW output is a multiple of 8 bytes, at least 24",
                    ));
                }
                self.aes_kw(false, unwrapping_key, wrapped_key)?
            }
            WrapAlgorithm::AesGcm(p) => {
                if wrapped_key.len() < 16 {
                    return Err(operation("shorter than the AES-GCM tag"));
                }
                self.aes_gcm(false, unwrapping_key, p, wrapped_key)?
            }
        });
        self.import_key(
            format,
            &bytes,
            unwrapped_key_algorithm,
            extractable,
            key_usages,
        )
    }

    fn encrypt(
        &self,
        algorithm: &CipherAlgorithm<'_>,
        key: &CryptoKey<B::Handle>,
        data: &[u8],
    ) -> Result<Vec<u8>> {
        let CipherAlgorithm::AesGcm(p) = algorithm;
        rules::check_use(key, algorithm.name(), KeyUsage::Encrypt)?;
        rules::check_gcm(p)?;
        self.aes_gcm(true, key, p, data)
    }

    fn decrypt(
        &self,
        algorithm: &CipherAlgorithm<'_>,
        key: &CryptoKey<B::Handle>,
        data: &[u8],
    ) -> Result<Vec<u8>> {
        let CipherAlgorithm::AesGcm(p) = algorithm;
        rules::check_use(key, algorithm.name(), KeyUsage::Decrypt)?;
        rules::check_gcm(p)?;
        if data.len() < 16 {
            return Err(operation("shorter than the AES-GCM tag"));
        }
        self.aes_gcm(false, key, p, data)
    }

    fn sign(
        &self,
        algorithm: &SignAlgorithm,
        key: &CryptoKey<B::Handle>,
        data: &[u8],
    ) -> Result<Vec<u8>> {
        rules::check_use(key, algorithm.name(), KeyUsage::Sign)?;
        let want = if rules::is_asymmetric(algorithm.name()) {
            KeyType::Private
        } else {
            KeyType::Secret
        };
        rules::check_kind(key, want)?;
        Backend::sign(self, algorithm, key, data)
    }

    fn verify(
        &self,
        algorithm: &SignAlgorithm,
        key: &CryptoKey<B::Handle>,
        signature: &[u8],
        data: &[u8],
    ) -> Result<bool> {
        rules::check_use(key, algorithm.name(), KeyUsage::Verify)?;
        let (want, len) = match algorithm {
            SignAlgorithm::Ecdsa(_) | SignAlgorithm::Ed25519 => (KeyType::Public, 64),
            SignAlgorithm::Hmac => (KeyType::Secret, 32),
        };
        rules::check_kind(key, want)?;
        if signature.len() != len {
            return Ok(false);
        }
        Backend::verify(self, algorithm, key, signature, data)
    }
}
