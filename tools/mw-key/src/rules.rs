//! WebCrypto's checks, in one place both backends go through.
//!
//! The [`crate::SubtleCrypto`] implementation over a [`crate::Backend`]
//! calls these before it reaches the backend, so a software key and a
//! token key refuse the same calls with the same `DOMException` names:
//!
//! * usages the algorithm does not allow, or none for a secret or private
//!   key: `SyntaxError`;
//! * a key used for an operation outside its usages, by another
//!   algorithm, or of the wrong type (a public key asked to sign):
//!   `InvalidAccessError`;
//! * exporting or wrapping a key that is not extractable:
//!   `InvalidAccessError`;
//! * an algorithm, format, length or parameter value this crate does not
//!   implement: `NotSupportedError`;
//! * malformed key data: `DataError`.

use crate::error::{Result, data, invalid_access, not_supported, operation, syntax};
use crate::types::{
    AesGcmParams, CryptoKey, ImportAlgorithm, KeyAlgorithm, KeyFormat, KeyType, KeyUsage, KeyUsages,
};

/// The usages a key of algorithm `name` and type `kind` may have.
pub fn usages_for(name: &str, kind: KeyType) -> KeyUsages {
    use KeyUsage::*;
    match (name, kind) {
        ("ECDSA" | "Ed25519", KeyType::Public) => KeyUsages::of(&[Verify]),
        ("ECDSA" | "Ed25519", KeyType::Private) => KeyUsages::of(&[Sign]),
        ("ECDH", KeyType::Public) => KeyUsages::EMPTY,
        ("ECDH", KeyType::Private) => KeyUsages::of(&[DeriveKey, DeriveBits]),
        ("AES-GCM", KeyType::Secret) => KeyUsages::of(&[Encrypt, Decrypt, WrapKey, UnwrapKey]),
        ("AES-KW", KeyType::Secret) => KeyUsages::of(&[WrapKey, UnwrapKey]),
        ("HMAC", KeyType::Secret) => KeyUsages::of(&[Sign, Verify]),
        ("HKDF", KeyType::Secret) => KeyUsages::of(&[DeriveKey, DeriveBits]),
        _ => KeyUsages::EMPTY,
    }
}

/// Whether `name` is a key-pair algorithm.
pub fn is_asymmetric(name: &str) -> bool {
    matches!(name, "ECDSA" | "ECDH" | "Ed25519")
}

/// What `generateKey` will make, with the usages of each key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Generate {
    /// A key pair; WebCrypto splits the requested usages between the keys.
    Pair {
        /// The public key's usages.
        public: KeyUsages,
        /// The private key's usages.
        private: KeyUsages,
    },
    /// A secret key.
    Secret(KeyUsages),
}

/// An AES key length in bits: 128 or 256 (192 is valid WebCrypto but not
/// implemented here).
pub fn aes_length(length: u16) -> Result<usize> {
    match length {
        128 | 256 => Ok(usize::from(length / 8)),
        192 => Err(not_supported("AES-192 is not supported (use 128 or 256)")),
        _ => Err(operation(format!(
            "AES key length {length} is not 128, 192 or 256"
        ))),
    }
}

/// An HMAC key length in bits: whole bytes, more than zero.
pub fn hmac_length(length: u16) -> Result<usize> {
    if length == 0 {
        return Err(operation("an HMAC key length of 0"));
    }
    if !length.is_multiple_of(8) {
        return Err(not_supported("HMAC key lengths that are not whole bytes"));
    }
    Ok(usize::from(length / 8))
}

/// Checks `generateKey(algorithm, _, usages)`.
pub fn check_generate(algorithm: &KeyAlgorithm, usages: &[KeyUsage]) -> Result<Generate> {
    let name = algorithm.name();
    match algorithm {
        KeyAlgorithm::AesGcm { length } | KeyAlgorithm::AesKw { length } => {
            aes_length(*length)?;
        }
        KeyAlgorithm::Hmac { length, .. } => {
            hmac_length(*length)?;
        }
        KeyAlgorithm::Hkdf => {
            return Err(not_supported("HKDF keys are imported, not generated"));
        }
        KeyAlgorithm::Ecdsa { .. } | KeyAlgorithm::Ecdh { .. } | KeyAlgorithm::Ed25519 => {}
    }
    let requested = KeyUsages::of(usages);
    if is_asymmetric(name) {
        let public = requested.intersect(usages_for(name, KeyType::Public));
        let private = requested.intersect(usages_for(name, KeyType::Private));
        let allowed = KeyUsages::of(
            &usages_for(name, KeyType::Public)
                .iter()
                .chain(usages_for(name, KeyType::Private).iter())
                .collect::<Vec<_>>(),
        );
        if !requested.is_subset_of(allowed) {
            return Err(syntax(format!(
                "{name} keys allow only the usages {allowed}"
            )));
        }
        if private.is_empty() {
            return Err(syntax(format!(
                "a {name} private key needs one of the usages {}",
                usages_for(name, KeyType::Private)
            )));
        }
        Ok(Generate::Pair { public, private })
    } else {
        check_secret_usages(name, requested)?;
        Ok(Generate::Secret(requested))
    }
}

fn check_secret_usages(name: &str, requested: KeyUsages) -> Result<()> {
    let allowed = usages_for(name, KeyType::Secret);
    if !requested.is_subset_of(allowed) {
        return Err(syntax(format!(
            "{name} keys allow only the usages {allowed}"
        )));
    }
    if requested.is_empty() {
        return Err(syntax(format!("a {name} key needs at least one usage")));
    }
    Ok(())
}

/// The key type `format` imports for `algorithm`.
pub fn import_kind(format: KeyFormat, algorithm: &ImportAlgorithm) -> Result<KeyType> {
    let name = algorithm.name();
    match (is_asymmetric(name), format) {
        (true, KeyFormat::Raw | KeyFormat::Spki) => Ok(KeyType::Public),
        (true, KeyFormat::Pkcs8) => Ok(KeyType::Private),
        (false, KeyFormat::Raw) => Ok(KeyType::Secret),
        (false, _) => Err(not_supported(format!(
            "{name} keys are imported and exported raw, not as {}",
            format.name()
        ))),
    }
}

/// Checks `importKey(format, _, algorithm, extractable, usages)` (and the
/// key half of `unwrapKey`); returns the key's type and usages.
pub fn check_import(
    format: KeyFormat,
    algorithm: &ImportAlgorithm,
    extractable: bool,
    usages: &[KeyUsage],
) -> Result<(KeyType, KeyUsages)> {
    let name = algorithm.name();
    let kind = import_kind(format, algorithm)?;
    let requested = KeyUsages::of(usages);
    let allowed = usages_for(name, kind);
    if !requested.is_subset_of(allowed) {
        return Err(syntax(format!(
            "a {} {name} key allows only the usages [{allowed}]",
            kind.name()
        )));
    }
    if kind != KeyType::Public && requested.is_empty() {
        return Err(syntax(format!(
            "a {} {name} key needs at least one usage",
            kind.name()
        )));
    }
    if name == "HKDF" && extractable {
        return Err(syntax("HKDF keys cannot be extractable"));
    }
    Ok((kind, requested))
}

/// The algorithm of an asymmetric import.
pub fn asymmetric_algorithm(algorithm: &ImportAlgorithm) -> Option<KeyAlgorithm> {
    match *algorithm {
        ImportAlgorithm::Ecdsa { named_curve } => Some(KeyAlgorithm::Ecdsa { named_curve }),
        ImportAlgorithm::Ecdh { named_curve } => Some(KeyAlgorithm::Ecdh { named_curve }),
        ImportAlgorithm::Ed25519 => Some(KeyAlgorithm::Ed25519),
        _ => None,
    }
}

/// The algorithm of a raw secret of `len` bytes imported as `algorithm`.
pub fn secret_algorithm(algorithm: &ImportAlgorithm, len: usize) -> Result<KeyAlgorithm> {
    match *algorithm {
        ImportAlgorithm::AesGcm | ImportAlgorithm::AesKw => {
            let length = match len {
                16 => 128,
                32 => 256,
                24 => return Err(not_supported("AES-192 is not supported")),
                _ => return Err(data(format!("an AES key of {len} bytes"))),
            };
            Ok(if *algorithm == ImportAlgorithm::AesGcm {
                KeyAlgorithm::AesGcm { length }
            } else {
                KeyAlgorithm::AesKw { length }
            })
        }
        ImportAlgorithm::Hmac { hash, length } => {
            if len == 0 {
                return Err(data("an empty HMAC key"));
            }
            let bits = u16::try_from(len * 8).map_err(|_| data("an HMAC key over 8 KiB"))?;
            match length {
                None => {}
                Some(l) if l == bits => {}
                Some(l) if l > bits || l + 8 <= bits => {
                    return Err(data(format!("HMAC length {l} does not fit {len} bytes")));
                }
                Some(_) => return Err(not_supported("HMAC key lengths that are not whole bytes")),
            }
            Ok(KeyAlgorithm::Hmac { hash, length: bits })
        }
        ImportAlgorithm::Hkdf => {
            if len == 0 {
                return Err(data("an empty HKDF key"));
            }
            Ok(KeyAlgorithm::Hkdf)
        }
        ImportAlgorithm::Ecdsa { .. } | ImportAlgorithm::Ecdh { .. } | ImportAlgorithm::Ed25519 => {
            Err(not_supported(format!(
                "{} keys are not raw secrets",
                algorithm.name()
            )))
        }
    }
}

/// Checks that `key` is an `algorithm` key with `usage`.
pub fn check_use<H>(key: &CryptoKey<H>, algorithm: &str, usage: KeyUsage) -> Result<()> {
    if key.algorithm().name() != algorithm {
        return Err(invalid_access(format!(
            "the key is {}, not {algorithm}",
            key.algorithm().name()
        )));
    }
    if !key.usages().contains(usage) {
        return Err(invalid_access(format!(
            "the {} key's usages [{}] do not include {}",
            key.kind().name(),
            key.usages(),
            usage.name()
        )));
    }
    Ok(())
}

/// Checks that `key` is of type `kind`.
pub fn check_kind<H>(key: &CryptoKey<H>, kind: KeyType) -> Result<()> {
    if key.kind() != kind {
        return Err(invalid_access(format!(
            "the key is {}, not {}",
            key.kind().name(),
            kind.name()
        )));
    }
    Ok(())
}

/// Checks `exportKey(format, key)` (and the key half of `wrapKey`).
pub fn check_export<H>(format: KeyFormat, key: &CryptoKey<H>) -> Result<()> {
    let name = key.algorithm().name();
    if !is_asymmetric(name) && format != KeyFormat::Raw {
        return Err(not_supported(format!(
            "{name} keys are exported raw, not as {}",
            format.name()
        )));
    }
    if !key.extractable() {
        return Err(invalid_access("the key is not extractable"));
    }
    let fits = match format {
        KeyFormat::Raw => key.kind() != KeyType::Private,
        KeyFormat::Spki => key.kind() == KeyType::Public,
        KeyFormat::Pkcs8 => key.kind() == KeyType::Private,
    };
    if !fits {
        return Err(invalid_access(format!(
            "a {} key is not exported as {}",
            key.kind().name(),
            format.name()
        )));
    }
    Ok(())
}

/// Checks AES-GCM parameters: a 96-bit IV and a 128-bit tag (other valid
/// WebCrypto values are `NotSupportedError` here).
pub fn check_gcm(params: &AesGcmParams<'_>) -> Result<()> {
    match params.tag_length {
        128 => {}
        32 | 64 | 96 | 104 | 112 | 120 => {
            return Err(not_supported("AES-GCM tags shorter than 128 bits"));
        }
        t => return Err(operation(format!("AES-GCM tag length {t}"))),
    }
    match params.iv.len() {
        12 => Ok(()),
        0 => Err(operation("an empty AES-GCM IV")),
        n => Err(not_supported(format!(
            "AES-GCM IVs of {n} bytes (only 12 are supported)"
        ))),
    }
}

/// Checks an AES-KW input: a multiple of 8 bytes, at least 16.
pub fn check_kw_input(len: usize) -> Result<()> {
    if len < 16 || !len.is_multiple_of(8) {
        return Err(operation(format!(
            "AES-KW wraps a multiple of 8 bytes, at least 16, not {len}"
        )));
    }
    Ok(())
}

/// The length in bytes of a key `deriveKey` makes as `derived`; `None`
/// for an HKDF key (all the input).
pub fn derived_length(derived: &KeyAlgorithm) -> Result<Option<usize>> {
    match derived {
        KeyAlgorithm::AesGcm { length } | KeyAlgorithm::AesKw { length } => {
            aes_length(*length).map(Some)
        }
        KeyAlgorithm::Hmac { length, .. } => hmac_length(*length).map(Some),
        KeyAlgorithm::Hkdf => Ok(None),
        KeyAlgorithm::Ecdsa { .. } | KeyAlgorithm::Ecdh { .. } | KeyAlgorithm::Ed25519 => {
            Err(not_supported(format!("deriving a {} key", derived.name())))
        }
    }
}

/// Checks the usages and `extractable` of a derived `derived` key.
pub fn check_derived(
    derived: &KeyAlgorithm,
    extractable: bool,
    usages: &[KeyUsage],
) -> Result<KeyUsages> {
    let requested = KeyUsages::of(usages);
    check_secret_usages(derived.name(), requested)?;
    if *derived == KeyAlgorithm::Hkdf && extractable {
        return Err(syntax("HKDF keys cannot be extractable"));
    }
    Ok(requested)
}

#[cfg(test)]
mod tests {
    use super::*;
    use KeyUsage::*;

    #[test]
    fn pairs_split_their_usages_as_webcrypto() {
        assert_eq!(
            check_generate(&KeyAlgorithm::ECDSA_P256, &[Sign, Verify]).unwrap(),
            Generate::Pair {
                public: KeyUsages::of(&[Verify]),
                private: KeyUsages::of(&[Sign]),
            }
        );
        assert_eq!(
            check_generate(&KeyAlgorithm::ECDH_P256, &[DeriveKey]).unwrap(),
            Generate::Pair {
                public: KeyUsages::EMPTY,
                private: KeyUsages::of(&[DeriveKey]),
            }
        );
        let e = check_generate(&KeyAlgorithm::ECDSA_P256, &[Verify]).unwrap_err();
        assert_eq!(e.name(), "SyntaxError");
        let e = check_generate(&KeyAlgorithm::Ed25519, &[Sign, Encrypt]).unwrap_err();
        assert_eq!(e.name(), "SyntaxError");
    }

    #[test]
    fn secret_generation_checks_lengths_and_usages() {
        let gcm = |length| KeyAlgorithm::AesGcm { length };
        assert!(check_generate(&gcm(128), &[Encrypt]).is_ok());
        assert_eq!(
            check_generate(&gcm(192), &[Encrypt]).unwrap_err().name(),
            "NotSupportedError"
        );
        assert_eq!(
            check_generate(&gcm(100), &[Encrypt]).unwrap_err().name(),
            "OperationError"
        );
        assert_eq!(
            check_generate(&gcm(256), &[]).unwrap_err().name(),
            "SyntaxError"
        );
        assert_eq!(
            check_generate(&KeyAlgorithm::AesKw { length: 256 }, &[Encrypt])
                .unwrap_err()
                .name(),
            "SyntaxError"
        );
        assert_eq!(
            check_generate(&KeyAlgorithm::Hkdf, &[DeriveKey])
                .unwrap_err()
                .name(),
            "NotSupportedError"
        );
    }

    #[test]
    fn imports_check_formats_usages_and_hkdf_extractability() {
        let ecdsa = ImportAlgorithm::Ecdsa {
            named_curve: crate::NamedCurve::P256,
        };
        assert_eq!(
            check_import(KeyFormat::Spki, &ecdsa, true, &[Verify])
                .unwrap()
                .0,
            KeyType::Public
        );
        assert_eq!(
            check_import(KeyFormat::Spki, &ecdsa, true, &[Sign])
                .unwrap_err()
                .name(),
            "SyntaxError"
        );
        assert_eq!(
            check_import(KeyFormat::Pkcs8, &ecdsa, false, &[])
                .unwrap_err()
                .name(),
            "SyntaxError"
        );
        let ecdh = ImportAlgorithm::Ecdh {
            named_curve: crate::NamedCurve::P256,
        };
        assert!(check_import(KeyFormat::Raw, &ecdh, true, &[]).is_ok());
        assert_eq!(
            check_import(KeyFormat::Raw, &ecdh, true, &[DeriveKey])
                .unwrap_err()
                .name(),
            "SyntaxError"
        );
        assert_eq!(
            check_import(KeyFormat::Spki, &ImportAlgorithm::AesGcm, true, &[Encrypt])
                .unwrap_err()
                .name(),
            "NotSupportedError"
        );
        assert_eq!(
            check_import(KeyFormat::Raw, &ImportAlgorithm::Hkdf, true, &[DeriveKey])
                .unwrap_err()
                .name(),
            "SyntaxError"
        );
        assert!(check_import(KeyFormat::Raw, &ImportAlgorithm::Hkdf, false, &[DeriveKey]).is_ok());
    }

    #[test]
    fn raw_secret_lengths() {
        assert_eq!(
            secret_algorithm(&ImportAlgorithm::AesKw, 32).unwrap(),
            KeyAlgorithm::AesKw { length: 256 }
        );
        assert_eq!(
            secret_algorithm(&ImportAlgorithm::AesGcm, 15)
                .unwrap_err()
                .name(),
            "DataError"
        );
        let hmac = |length| ImportAlgorithm::Hmac {
            hash: crate::HashAlgorithm::Sha256,
            length,
        };
        assert_eq!(
            secret_algorithm(&hmac(None), 64).unwrap(),
            KeyAlgorithm::HMAC_SHA256
        );
        assert_eq!(
            secret_algorithm(&hmac(Some(256)), 64).unwrap_err().name(),
            "DataError"
        );
        assert_eq!(
            secret_algorithm(&hmac(Some(510)), 64).unwrap_err().name(),
            "NotSupportedError"
        );
    }

    #[test]
    fn gcm_parameters() {
        let iv = [0u8; 12];
        assert!(check_gcm(&AesGcmParams::new(&iv)).is_ok());
        assert_eq!(
            check_gcm(&AesGcmParams {
                tag_length: 96,
                ..AesGcmParams::new(&iv)
            })
            .unwrap_err()
            .name(),
            "NotSupportedError"
        );
        assert_eq!(
            check_gcm(&AesGcmParams {
                tag_length: 100,
                ..AesGcmParams::new(&iv)
            })
            .unwrap_err()
            .name(),
            "OperationError"
        );
        assert_eq!(
            check_gcm(&AesGcmParams::new(&[0; 16])).unwrap_err().name(),
            "NotSupportedError"
        );
        assert_eq!(
            check_gcm(&AesGcmParams::new(&[])).unwrap_err().name(),
            "OperationError"
        );
        assert!(check_kw_input(16).is_ok());
        assert!(check_kw_input(20).is_err() && check_kw_input(8).is_err());
    }
}
