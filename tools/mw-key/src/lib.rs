//! `mw-key`: keys in an HSM or PKCS#11 token behind WebCrypto's
//! `SubtleCrypto`.
//!
//! [`SubtleCrypto`] has the ten methods of `crypto.subtle` that take or
//! make keys — `generateKey`, `deriveKey`, `importKey`, `exportKey`,
//! `wrapKey`, `unwrapKey`, `encrypt`, `decrypt`, `sign`, `verify` — in
//! snake case, with WebCrypto's arguments in WebCrypto's order and a
//! [`CryptoKey`] that carries `type`, `algorithm`, `extractable` and
//! `usages` as the browser's does. The trait is synchronous because
//! PKCS#11 is blocking; a browser backend would wrap each call in an
//! `async fn` (a `Promise`) and keep the types.
//!
//! Two backends:
//!
//! * [`soft::SoftCrypto`]: keys in memory (RustCrypto), zeroed on drop;
//! * [`pkcs11::Pkcs11Crypto`]: keys in a PKCS#11 token (an HSM, a TPM 2.0
//!   through `tpm2-pkcs11`, a smart card through OpenSC, SoftHSM2 in the
//!   tests), with `cryptoki`.
//!
//! Both implement [`Backend`]; [`SubtleCrypto`] is implemented once for
//! every backend, with WebCrypto's checks in front ([`rules`]): usages,
//! key types, extractability, algorithm and parameter support. A token key
//! and a software key refuse the same calls with the same [`Error`]
//! names, which are the `DOMException` names.
//!
//! # Algorithms and mechanisms
//!
//! | WebCrypto | software | PKCS#11 |
//! |---|---|---|
//! | `generateKey` ECDSA P-256 | `p256` | `CKM_EC_KEY_PAIR_GEN`, `CKA_EC_PARAMS` prime256v1 |
//! | `generateKey` ECDH P-256 | `p256` | `CKM_EC_KEY_PAIR_GEN`, private `CKA_DERIVE` |
//! | `generateKey` Ed25519 | `ed25519-dalek` | `CKM_EC_EDWARDS_KEY_PAIR_GEN`, id-Ed25519 |
//! | `generateKey` AES-GCM, AES-KW (128, 256) | `OsRng` | `CKM_AES_KEY_GEN`, `CKA_VALUE_LEN` |
//! | `generateKey` HMAC SHA-256 | `OsRng` | `CKM_GENERIC_SECRET_KEY_GEN` |
//! | `sign`/`verify` ECDSA SHA-256 | `p256::ecdsa` | SHA-256 on the host, then `CKM_ECDSA`; low S; verified before it is returned |
//! | `sign`/`verify` Ed25519 | `ed25519-dalek` (`verify_strict`) | `CKM_EDDSA` (pure) |
//! | `sign`/`verify` HMAC | `hmac` | `CKM_SHA256_HMAC` |
//! | `encrypt`/`decrypt` AES-GCM | `aes-gcm` | `CKM_AES_GCM` (`CK_GCM_PARAMS`) |
//! | `deriveKey` ECDH | `p256::ecdh` | `CKM_ECDH1_DERIVE`, `CKD_NULL`, `CKA_VALUE_LEN` |
//! | `deriveKey` HKDF SHA-256 | `hkdf` | `CKM_HKDF_DERIVE` (where the token has it) |
//! | `wrapKey`/`unwrapKey` AES-KW | `aes-kw` (RFC 3394) | `C_WrapKey`/`C_UnwrapKey` with `CKM_AES_KEY_WRAP` |
//! | `wrapKey`/`unwrapKey` AES-GCM | export + `aes-gcm` | `C_WrapKey`/`C_UnwrapKey` with `CKM_AES_GCM`, else (as WebCrypto defines it) export + `C_Encrypt`, `C_Decrypt` + import, for a key that also has `encrypt`/`decrypt`: a wrap-only AES-GCM key is `NotSupportedError` on such a token |
//! | `importKey`/`exportKey` raw, spki, pkcs8 | `p256`, `ed25519-dalek`, `pkcs8` | `C_CreateObject`; export reads `CKA_EC_POINT` or `CKA_VALUE` and encodes on the host |
//!
//! Key properties map to attributes: `extractable` is `CKA_EXTRACTABLE`
//! (and `CKA_SENSITIVE` is its negation); the usages are `CKA_ENCRYPT`,
//! `CKA_DECRYPT`, `CKA_SIGN`, `CKA_VERIFY`, `CKA_WRAP`, `CKA_UNWRAP` and
//! `CKA_DERIVE` (for `deriveKey`), set to exactly the key's usages and
//! read back (by label) as no more than those; the algorithm is
//! also kept as `CKA_ALLOWED_MECHANISMS` where the token takes it, so a
//! token reads an AES-KW key back as AES-KW. A token mechanism that is
//! missing is a `NotSupportedError`, never a panic.
//!
//! Limits: P-256 is the only ECDSA/ECDH curve, SHA-256 the only digest,
//! AES-GCM takes a 96-bit IV and a 128-bit tag, there is no JWK, no
//! `deriveBits` and no RSA.
//!
//! # PINs
//!
//! [`pkcs11`] reads the module, token and PINs from `PKCS11_MODULE`,
//! `PKCS11_TOKEN`, `PKCS11_PIN` and `PKCS11_SO_PIN`, in the environment or
//! as `NAME=value` lines of `~/.env`, as `mwctl` does. A PIN is held in a
//! zeroing `AuthPin` and never printed, logged, put on a command line or
//! put in an error.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod cli;
pub mod error;
pub mod material;
pub mod pkcs11;
pub mod rules;
pub mod soft;
mod subtle;
mod types;

pub use error::{Error, Result};
pub use subtle::{Backend, SubtleCrypto};
pub use types::{
    AesGcmParams, CipherAlgorithm, CryptoKey, CryptoKeyOrPair, CryptoKeyPair, DeriveAlgorithm,
    EcdhKeyDeriveParams, EcdsaParams, HashAlgorithm, HkdfParams, ImportAlgorithm, KeyAlgorithm,
    KeyFormat, KeyType, KeyUsage, KeyUsages, NamedCurve, SignAlgorithm, WrapAlgorithm,
};
