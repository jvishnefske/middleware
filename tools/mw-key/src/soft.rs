//! [`SoftCrypto`]: keys in this process's memory, with RustCrypto.
//!
//! For tests, for the interop checks against a token, and for callers
//! that need WebCrypto semantics without a token. Secret material is
//! zeroed when the last [`SoftHandle`] to it drops.

use crate::error::{Result, data, not_supported, operation};
use crate::material::{Curve, PrivateMaterial, PublicMaterial};
use crate::subtle::Backend;
use crate::types::{AesGcmParams, CryptoKey, HkdfParams, KeyAlgorithm, KeyUsages, SignAlgorithm};
use aes_gcm::aead::{Aead as _, KeyInit as _, Payload};
use hmac::Mac as _;
use rand_core::{OsRng, RngCore as _};
use std::fmt;
use std::sync::Arc;
use zeroize::Zeroizing;

enum SoftKey {
    Public(PublicMaterial),
    Private(PrivateMaterial),
    Secret(Zeroizing<Vec<u8>>),
}

/// A software key's material, shared by the clones of its `CryptoKey`.
/// Its `Debug` shows only what kind of key it is.
#[derive(Clone)]
pub struct SoftHandle(Arc<SoftKey>);

impl fmt::Debug for SoftHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let what = match &*self.0 {
            SoftKey::Public(_) => "public",
            SoftKey::Private(_) => "private",
            SoftKey::Secret(_) => "secret",
        };
        write!(f, "SoftHandle({what})")
    }
}

impl SoftHandle {
    fn public(&self) -> Result<&PublicMaterial> {
        match &*self.0 {
            SoftKey::Public(p) => Ok(p),
            _ => Err(operation("not a public key")),
        }
    }

    fn private(&self) -> Result<&PrivateMaterial> {
        match &*self.0 {
            SoftKey::Private(p) => Ok(p),
            _ => Err(operation("not a private key")),
        }
    }

    fn secret(&self) -> Result<&[u8]> {
        match &*self.0 {
            SoftKey::Secret(s) => Ok(s),
            _ => Err(operation("not a secret key")),
        }
    }
}

/// The software backend. Stateless: every key lives in its handle.
#[derive(Debug, Clone, Copy, Default)]
pub struct SoftCrypto;

impl SoftCrypto {
    /// The backend.
    pub fn new() -> Self {
        SoftCrypto
    }
}

fn handle(k: SoftKey) -> SoftHandle {
    SoftHandle(Arc::new(k))
}

fn kek(key: &[u8]) -> Result<KekAny> {
    match key.len() {
        16 => Ok(KekAny::A128(Box::new(aes_kw::KekAes128::from(
            <[u8; 16]>::try_from(key).map_err(|_| operation("AES-KW key"))?,
        )))),
        32 => Ok(KekAny::A256(Box::new(aes_kw::KekAes256::from(
            <[u8; 32]>::try_from(key).map_err(|_| operation("AES-KW key"))?,
        )))),
        n => Err(not_supported(format!("AES-KW with a {n}-byte key"))),
    }
}

enum KekAny {
    A128(Box<aes_kw::KekAes128>),
    A256(Box<aes_kw::KekAes256>),
}

impl Backend for SoftCrypto {
    type Handle = SoftHandle;

    fn generate_pair(
        &self,
        _algorithm: &KeyAlgorithm,
        curve: Curve,
        _extractable: bool,
        _public: KeyUsages,
        _private: KeyUsages,
    ) -> Result<(SoftHandle, SoftHandle)> {
        let private = match curve {
            Curve::P256 => PrivateMaterial::P256(p256::SecretKey::random(&mut OsRng)),
            Curve::Ed25519 => {
                PrivateMaterial::Ed25519(ed25519_dalek::SigningKey::generate(&mut OsRng))
            }
        };
        Ok((
            handle(SoftKey::Public(private.public())),
            handle(SoftKey::Private(private)),
        ))
    }

    fn generate_secret(
        &self,
        _algorithm: &KeyAlgorithm,
        len: usize,
        _extractable: bool,
        _usages: KeyUsages,
    ) -> Result<SoftHandle> {
        let mut key = Zeroizing::new(vec![0u8; len]);
        OsRng.fill_bytes(&mut key);
        Ok(handle(SoftKey::Secret(key)))
    }

    fn import_public(
        &self,
        _algorithm: &KeyAlgorithm,
        key: &PublicMaterial,
        _usages: KeyUsages,
    ) -> Result<SoftHandle> {
        Ok(handle(SoftKey::Public(key.clone())))
    }

    fn import_private(
        &self,
        _algorithm: &KeyAlgorithm,
        key: &PrivateMaterial,
        _extractable: bool,
        _usages: KeyUsages,
    ) -> Result<SoftHandle> {
        Ok(handle(SoftKey::Private(key.clone())))
    }

    fn import_secret(
        &self,
        _algorithm: &KeyAlgorithm,
        key: &[u8],
        _extractable: bool,
        _usages: KeyUsages,
    ) -> Result<SoftHandle> {
        Ok(handle(SoftKey::Secret(Zeroizing::new(key.to_vec()))))
    }

    fn export_public(&self, key: &CryptoKey<SoftHandle>) -> Result<PublicMaterial> {
        key.handle().public().cloned()
    }

    fn export_private(&self, key: &CryptoKey<SoftHandle>) -> Result<PrivateMaterial> {
        key.handle().private().cloned()
    }

    fn export_secret(&self, key: &CryptoKey<SoftHandle>) -> Result<Zeroizing<Vec<u8>>> {
        Ok(Zeroizing::new(key.handle().secret()?.to_vec()))
    }

    fn derive_ecdh(
        &self,
        private: &CryptoKey<SoftHandle>,
        public: &CryptoKey<SoftHandle>,
        _derived: &KeyAlgorithm,
        len: usize,
        _extractable: bool,
        _usages: KeyUsages,
    ) -> Result<SoftHandle> {
        let (PrivateMaterial::P256(sk), PublicMaterial::P256(pk)) =
            (private.handle().private()?, public.handle().public()?)
        else {
            return Err(not_supported("ECDH on a curve other than P-256"));
        };
        let shared = p256::ecdh::diffie_hellman(sk.to_nonzero_scalar(), pk.as_affine());
        let bytes = shared.raw_secret_bytes();
        Ok(handle(SoftKey::Secret(Zeroizing::new(
            bytes[..len].to_vec(),
        ))))
    }

    fn derive_hkdf(
        &self,
        base: &CryptoKey<SoftHandle>,
        params: &HkdfParams<'_>,
        _derived: &KeyAlgorithm,
        len: usize,
        _extractable: bool,
        _usages: KeyUsages,
    ) -> Result<SoftHandle> {
        let salt = (!params.salt.is_empty()).then_some(params.salt);
        let hk = hkdf::Hkdf::<sha2::Sha256>::new(salt, base.handle().secret()?);
        let mut out = Zeroizing::new(vec![0u8; len]);
        hk.expand(params.info, &mut out)
            .map_err(|_| operation("HKDF output too long"))?;
        Ok(handle(SoftKey::Secret(out)))
    }

    fn aes_gcm(
        &self,
        encrypt: bool,
        key: &CryptoKey<SoftHandle>,
        params: &AesGcmParams<'_>,
        data: &[u8],
    ) -> Result<Vec<u8>> {
        let key = key.handle().secret()?;
        let nonce = aes_gcm::Nonce::from_slice(params.iv);
        let payload = Payload {
            msg: data,
            aad: params.additional_data,
        };
        let out = match key.len() {
            16 => {
                let c = aes_gcm::Aes128Gcm::new_from_slice(key)
                    .map_err(|_| operation("AES-128 key"))?;
                if encrypt {
                    c.encrypt(nonce, payload)
                } else {
                    c.decrypt(nonce, payload)
                }
            }
            32 => {
                let c = aes_gcm::Aes256Gcm::new_from_slice(key)
                    .map_err(|_| operation("AES-256 key"))?;
                if encrypt {
                    c.encrypt(nonce, payload)
                } else {
                    c.decrypt(nonce, payload)
                }
            }
            n => return Err(not_supported(format!("AES-GCM with a {n}-byte key"))),
        };
        out.map_err(|_| {
            operation(if encrypt {
                "AES-GCM encryption failed"
            } else {
                "AES-GCM: the tag does not verify"
            })
        })
    }

    fn aes_kw(&self, wrap: bool, key: &CryptoKey<SoftHandle>, input: &[u8]) -> Result<Vec<u8>> {
        let kek = kek(key.handle().secret()?)?;
        let out = match (&kek, wrap) {
            (KekAny::A128(k), true) => k.wrap_vec(input),
            (KekAny::A256(k), true) => k.wrap_vec(input),
            (KekAny::A128(k), false) => k.unwrap_vec(input),
            (KekAny::A256(k), false) => k.unwrap_vec(input),
        };
        out.map_err(|_| {
            operation(if wrap {
                "AES-KW wrap failed"
            } else {
                "AES-KW: the integrity check fails"
            })
        })
    }

    fn sign(
        &self,
        algorithm: &SignAlgorithm,
        key: &CryptoKey<SoftHandle>,
        data: &[u8],
    ) -> Result<Vec<u8>> {
        match (algorithm, key.handle().0.as_ref()) {
            (SignAlgorithm::Ecdsa(_), SoftKey::Private(PrivateMaterial::P256(sk))) => {
                use p256::ecdsa::signature::Signer as _;
                let sig: p256::ecdsa::Signature = p256::ecdsa::SigningKey::from(sk).sign(data);
                let sig = sig.normalize_s().unwrap_or(sig);
                Ok(sig.to_bytes().to_vec())
            }
            (SignAlgorithm::Ed25519, SoftKey::Private(PrivateMaterial::Ed25519(sk))) => {
                use ed25519_dalek::Signer as _;
                Ok(sk.sign(data).to_bytes().to_vec())
            }
            (SignAlgorithm::Hmac, SoftKey::Secret(k)) => {
                let mut mac = <hmac::Hmac<sha2::Sha256> as hmac::Mac>::new_from_slice(k)
                    .map_err(|_| operation("HMAC key"))?;
                mac.update(data);
                Ok(mac.finalize().into_bytes().to_vec())
            }
            _ => Err(operation("the key's material does not match the algorithm")),
        }
    }

    fn verify(
        &self,
        algorithm: &SignAlgorithm,
        key: &CryptoKey<SoftHandle>,
        signature: &[u8],
        data: &[u8],
    ) -> Result<bool> {
        match (algorithm, key.handle().0.as_ref()) {
            (SignAlgorithm::Ecdsa(_), SoftKey::Public(PublicMaterial::P256(pk))) => {
                use p256::ecdsa::signature::Verifier as _;
                let Ok(sig) = p256::ecdsa::Signature::from_slice(signature) else {
                    return Ok(false);
                };
                Ok(p256::ecdsa::VerifyingKey::from(pk)
                    .verify(data, &sig)
                    .is_ok())
            }
            (SignAlgorithm::Ed25519, SoftKey::Public(PublicMaterial::Ed25519(pk))) => {
                let sig =
                    ed25519_dalek::Signature::from_slice(signature).map_err(|_| data_err())?;
                Ok(pk.verify_strict(data, &sig).is_ok())
            }
            (SignAlgorithm::Hmac, SoftKey::Secret(k)) => {
                let mut mac = <hmac::Hmac<sha2::Sha256> as hmac::Mac>::new_from_slice(k)
                    .map_err(|_| operation("HMAC key"))?;
                mac.update(data);
                Ok(mac.verify_slice(signature).is_ok())
            }
            _ => Err(operation("the key's material does not match the algorithm")),
        }
    }
}

fn data_err() -> crate::Error {
    data("not a 64-byte Ed25519 signature")
}
