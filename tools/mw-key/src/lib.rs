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
//! The floor is CNSA 1.0 (CNSSP-15): AES-256, SHA-384, ECDH and ECDSA on
//! P-384 ([`suite`]).
//!
//! | WebCrypto | software | PKCS#11 |
//! |---|---|---|
//! | `generateKey` ECDSA P-384 | `p384` | `CKM_EC_KEY_PAIR_GEN`, `CKA_EC_PARAMS` secp384r1 |
//! | `generateKey` ECDH P-384 | `p384` | `CKM_EC_KEY_PAIR_GEN`, private `CKA_DERIVE` |
//! | `generateKey` AES-GCM, AES-KW (256) | `OsRng` | `CKM_AES_KEY_GEN`, `CKA_VALUE_LEN` |
//! | `generateKey` HMAC SHA-384 | `OsRng` | `CKM_GENERIC_SECRET_KEY_GEN` |
//! | `sign`/`verify` ECDSA P-384 SHA-384 | `p384::ecdsa` | SHA-384 on the host, then `CKM_ECDSA`; low S; verified before it is returned |
//! | `sign`/`verify` HMAC SHA-384 | `hmac` | `CKM_SHA384_HMAC` |
//! | `encrypt`/`decrypt` AES-GCM | `aes-gcm` | `CKM_AES_GCM` (`CK_GCM_PARAMS`) |
//! | `deriveKey` ECDH P-384 | `p384::ecdh` | `CKM_ECDH1_DERIVE`, `CKD_NULL`, `CKA_VALUE_LEN` |
//! | `deriveKey` HKDF SHA-384 | `hkdf` | `CKM_HKDF_DERIVE`, PRF `CKM_SHA384` (where the token has it) |
//! | `wrapKey`/`unwrapKey` AES-KW | `aes-kw` (RFC 3394) | `C_WrapKey`/`C_UnwrapKey` with `CKM_AES_KEY_WRAP` |
//! | `wrapKey`/`unwrapKey` AES-GCM | export + `aes-gcm` | `C_WrapKey`/`C_UnwrapKey` with `CKM_AES_GCM`, else (as WebCrypto defines it) export + `C_Encrypt`, `C_Decrypt` + import, for a key that also has `encrypt`/`decrypt`: a wrap-only AES-GCM key is `NotSupportedError` on such a token |
//! | `importKey`/`exportKey` raw, spki, pkcs8 | `p384`, `pkcs8` | `C_CreateObject`; export reads `CKA_EC_POINT` or `CKA_VALUE` and encodes on the host |
//!
//! Key properties map to attributes: `extractable` is `CKA_EXTRACTABLE`
//! (and `CKA_SENSITIVE` is its negation); the usages are `CKA_ENCRYPT`,
//! `CKA_DECRYPT`, `CKA_SIGN`, `CKA_VERIFY`, `CKA_WRAP`, `CKA_UNWRAP` and
//! `CKA_DERIVE` (for `deriveKey`), set to exactly the key's usages and
//! read back (by label) as no more than those; the algorithm is
//! also kept as `CKA_ALLOWED_MECHANISMS` where the token takes it, so a
//! token reads an AES-KW key back as AES-KW and an HMAC key with its
//! digest (a generic secret without it reads as HMAC SHA-384). A token
//! mechanism that is missing is a `NotSupportedError`, never a panic.
//!
//! Limits: AES-GCM takes a 96-bit IV and a 128-bit tag, there is no
//! P-521, no JWK, no `deriveBits` and no RSA.
//!
//! # Defaults
//!
//! [`Suite`] maps a [`Purpose`] to an algorithm, and [`DEFAULT_SUITE`]
//! (CNSA 1.0) is what callers without an opinion use:
//! `Suite::cnsa1().for_purpose(Purpose::Sign)` is ECDSA P-384, `Encrypt`
//! AES-256-GCM, `Wrap` AES-256-KW, `Agree` ECDH P-384, `Mac`
//! HMAC-SHA-384; [`Suite::generate`] makes such a key with its default
//! usages. `mw-key generate LABEL` with no algorithm uses it (`--for
//! PURPOSE`). Moving to CNSA 2.0 (ML-DSA-87, ML-KEM-1024, LMS/XMSS for
//! firmware) once tokens have it is a change to [`suite`] only.
//!
//! # Deprecated
//!
//! NSA's Cybersecurity Advisory of 2026-12-01, "Immediate Actions to Push
//! Toward Post-Quantum Cryptography"
//! (<https://media.defense.gov/2026/Dec/01/2004039413/-1/-1/0/CSA_Immediate_Actions_Push_Toward_PQC.PDF>),
//! makes CNSA 1.0 the baseline for systems not yet on CNSA 2.0 and flags
//! what is in neither. Deprecated here ([`suite::deprecated`]): ECDSA and
//! ECDH on P-256, Ed25519, AES-128 (GCM and KW), HMAC, HKDF and ECDSA
//! with SHA-256. [`rules`] refuses, for both backends alike, with a
//! `NotSupportedError` saying "deprecated: not in CNSA 1.0":
//!
//! * generating, importing (any format), deriving or unwrapping such a key;
//! * with an existing one (a token key made before the floor, found by
//!   label): `sign`, `encrypt`, `wrapKey`, `deriveKey`, exporting its
//!   private or secret material, and wrapping it. It may still `verify`,
//!   `decrypt`, `unwrapKey` (into a CNSA 1.0 key) and export a public key.
//!
//! There is no override. Listing and deleting token keys are unaffected.
//! The tests make such keys below the policy with
//! `test_support::import_deprecated_key` (feature `test-support`, which
//! only the tests enable).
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

mod app;
pub mod cli;
pub mod error;
pub mod material;
pub mod pkcs11;
pub mod rules;
pub mod soft;
mod subtle;
pub mod suite;
mod types;

/// Test support: keys of deprecated algorithms made below the CNSA 1.0
/// floor, as a token made before it holds them (`test-support` feature,
/// which only the tests turn on; the CLI never calls it).
#[cfg(feature = "test-support")]
pub mod test_support {
    pub use crate::subtle::import_deprecated_key;
}

pub use app::cli_main;
pub use error::{Error, Result};
pub use subtle::{Backend, SubtleCrypto};
pub use suite::{DEFAULT_SUITE, Purpose, Suite};
pub use types::{
    AesGcmParams, CipherAlgorithm, CryptoKey, CryptoKeyOrPair, CryptoKeyPair, DeriveAlgorithm,
    EcdhKeyDeriveParams, EcdsaParams, HashAlgorithm, HkdfParams, ImportAlgorithm, KeyAlgorithm,
    KeyFormat, KeyType, KeyUsage, KeyUsages, NamedCurve, SignAlgorithm, WrapAlgorithm,
};
