//! One conformance suite, generic over `T: SubtleCrypto`, run against the
//! software backend and against a SoftHSM2 token; then the two against
//! each other (a signature, an ECDH secret, a wrapped key made in one and
//! used in the other).
//!
//! Each token test runs in a child test process with `SOFTHSM2_CONF`
//! pointing at a fresh token directory (the crate forbids `unsafe`, so
//! the variable cannot be set in this process); without SoftHSM2 the
//! token tests are skipped with a note, unless `MW_KEY_REQUIRE_SOFTHSM` is
//! set. A mechanism the token lacks prints `NOT SUPPORTED: ...` and ends
//! that part of the suite; the software backend must support everything.

use mw_key::pkcs11::{AuthPin, Listed, Location, Pkcs11Crypto, init_token};
use mw_key::soft::SoftCrypto;
use mw_key::{
    AesGcmParams, CipherAlgorithm, CryptoKey, CryptoKeyPair, DeriveAlgorithm, EcdhKeyDeriveParams,
    Error, HashAlgorithm, HkdfParams, ImportAlgorithm, KeyAlgorithm, KeyFormat, KeyType,
    KeyUsage::*, KeyUsages, NamedCurve, Result, SignAlgorithm, SubtleCrypto, WrapAlgorithm,
};
use std::path::PathBuf;

const P256: NamedCurve = NamedCurve::P256;
const ECDSA_IMPORT: ImportAlgorithm = ImportAlgorithm::Ecdsa { named_curve: P256 };
const ECDH_IMPORT: ImportAlgorithm = ImportAlgorithm::Ecdh { named_curve: P256 };
const IV: [u8; 12] = [7; 12];

fn unhex(s: &str) -> Vec<u8> {
    mw_key::material::unhex(s).unwrap()
}

/// `Some(v)`, or `None` after a note when the backend lacks the feature
/// and `strict` is off; any other error fails the test.
fn ok<T>(strict: bool, what: &str, r: Result<T>) -> Option<T> {
    match r {
        Ok(v) => Some(v),
        Err(Error::NotSupportedError(m)) if !strict => {
            println!("NOT SUPPORTED: {what}: {m}");
            None
        }
        Err(e) => panic!("{what}: {e}"),
    }
}

macro_rules! need {
    ($strict:expr, $what:expr, $e:expr) => {
        match ok($strict, $what, $e) {
            Some(v) => v,
            None => return,
        }
    };
}

fn name<T: std::fmt::Debug>(r: Result<T>) -> &'static str {
    r.expect_err("the call should fail").name()
}

fn pair<T: SubtleCrypto>(
    c: &T,
    strict: bool,
    alg: KeyAlgorithm,
    extractable: bool,
    usages: &[mw_key::KeyUsage],
) -> Option<CryptoKeyPair<T::Handle>> {
    ok(
        strict,
        &format!("generate {alg}"),
        c.generate_key(&alg, extractable, usages),
    )
    .map(|k| k.into_pair().expect("a key pair"))
}

fn secret<T: SubtleCrypto>(
    c: &T,
    strict: bool,
    alg: KeyAlgorithm,
    extractable: bool,
    usages: &[mw_key::KeyUsage],
) -> Option<CryptoKey<T::Handle>> {
    ok(
        strict,
        &format!("generate {alg}"),
        c.generate_key(&alg, extractable, usages),
    )
    .map(|k| k.into_key().expect("a secret key"))
}

fn gcm(iv: &[u8]) -> CipherAlgorithm<'_> {
    CipherAlgorithm::AesGcm(AesGcmParams::new(iv))
}

// ---- the suites ----

fn ecdsa<T: SubtleCrypto>(c: &T, strict: bool) {
    let Some(p) = pair(c, strict, KeyAlgorithm::ECDSA_P256, false, &[Sign, Verify]) else {
        return;
    };
    assert_eq!(p.public_key.kind(), KeyType::Public);
    assert_eq!(p.private_key.kind(), KeyType::Private);
    assert_eq!(p.public_key.usages(), KeyUsages::of(&[Verify]));
    assert_eq!(p.private_key.usages(), KeyUsages::of(&[Sign]));
    assert!(
        p.public_key.extractable(),
        "a public key is always extractable"
    );
    assert!(!p.private_key.extractable());

    let msg = b"firmware image digest";
    let alg = SignAlgorithm::ECDSA_SHA256;
    for _ in 0..4 {
        let sig = need!(strict, "ECDSA sign", c.sign(&alg, &p.private_key, msg));
        assert_eq!(sig.len(), 64);
        let s = p256::ecdsa::Signature::from_slice(&sig).unwrap();
        assert!(s.normalize_s().is_none(), "low S");
        assert!(c.verify(&alg, &p.public_key, &sig, msg).unwrap());
        assert!(!c.verify(&alg, &p.public_key, &sig, b"other").unwrap());
        let mut bad = sig.clone();
        bad[10] ^= 1;
        assert!(!c.verify(&alg, &p.public_key, &bad, msg).unwrap());
        assert!(!c.verify(&alg, &p.public_key, &sig[..63], msg).unwrap());
    }

    let sig = c.sign(&alg, &p.private_key, msg).unwrap();
    let raw = c.export_key(KeyFormat::Raw, &p.public_key).unwrap();
    assert_eq!((raw.len(), raw[0]), (65, 4), "uncompressed SEC1");
    let spki = c.export_key(KeyFormat::Spki, &p.public_key).unwrap();
    for (f, bytes) in [(KeyFormat::Raw, &raw), (KeyFormat::Spki, &spki)] {
        let k = c
            .import_key(f, bytes, &ECDSA_IMPORT, true, &[Verify])
            .unwrap();
        assert!(c.verify(&alg, &k, &sig, msg).unwrap(), "{f:?}");
    }
    // A compressed point imports too.
    let pk = p256::PublicKey::from_sec1_bytes(&raw).unwrap();
    use p256::elliptic_curve::sec1::ToEncodedPoint as _;
    let compressed = pk.to_encoded_point(true);
    let k = c
        .import_key(
            KeyFormat::Raw,
            compressed.as_bytes(),
            &ECDSA_IMPORT,
            true,
            &[Verify],
        )
        .unwrap();
    assert!(c.verify(&alg, &k, &sig, msg).unwrap());
}

fn ed25519<T: SubtleCrypto>(c: &T, strict: bool) {
    let Some(p) = pair(c, strict, KeyAlgorithm::Ed25519, true, &[Sign, Verify]) else {
        return;
    };
    let alg = SignAlgorithm::Ed25519;
    let msg = b"control request";
    let sig = need!(strict, "Ed25519 sign", c.sign(&alg, &p.private_key, msg));
    assert_eq!(sig.len(), 64);
    assert_eq!(
        sig,
        c.sign(&alg, &p.private_key, msg).unwrap(),
        "deterministic"
    );
    assert!(c.verify(&alg, &p.public_key, &sig, msg).unwrap());
    assert!(!c.verify(&alg, &p.public_key, &sig, b"x").unwrap());
    let raw = c.export_key(KeyFormat::Raw, &p.public_key).unwrap();
    assert_eq!(raw.len(), 32);
    let spki = c.export_key(KeyFormat::Spki, &p.public_key).unwrap();
    let k = c
        .import_key(
            KeyFormat::Spki,
            &spki,
            &ImportAlgorithm::Ed25519,
            true,
            &[Verify],
        )
        .unwrap();
    assert!(c.verify(&alg, &k, &sig, msg).unwrap());
    // Extractable private: PKCS#8 out and back in, same signatures.
    let der = need!(
        strict,
        "Ed25519 pkcs8 export",
        c.export_key(KeyFormat::Pkcs8, &p.private_key)
    );
    let again = need!(
        strict,
        "Ed25519 pkcs8 import",
        c.import_key(
            KeyFormat::Pkcs8,
            &der,
            &ImportAlgorithm::Ed25519,
            false,
            &[Sign]
        )
    );
    assert_eq!(c.sign(&alg, &again, msg).unwrap(), sig);
}

fn hmac<T: SubtleCrypto>(c: &T, strict: bool) {
    // RFC 4231 test case 6.
    let key = [0xaa; 131];
    let data = b"Test Using Larger Than Block-Size Key - Hash Key First";
    let want = unhex("60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54");
    let alg = ImportAlgorithm::Hmac {
        hash: HashAlgorithm::Sha256,
        length: None,
    };
    let k = need!(
        strict,
        "HMAC import",
        c.import_key(KeyFormat::Raw, &key, &alg, false, &[Sign, Verify])
    );
    assert_eq!(
        k.algorithm(),
        KeyAlgorithm::Hmac {
            hash: HashAlgorithm::Sha256,
            length: 1048
        }
    );
    let mac = need!(strict, "HMAC sign", c.sign(&SignAlgorithm::Hmac, &k, data));
    assert_eq!(mac, want);
    assert!(c.verify(&SignAlgorithm::Hmac, &k, &mac, data).unwrap());
    assert!(!c.verify(&SignAlgorithm::Hmac, &k, &mac, b"other").unwrap());

    let g = secret(c, strict, KeyAlgorithm::HMAC_SHA256, true, &[Sign, Verify]).unwrap();
    let raw = c.export_key(KeyFormat::Raw, &g).unwrap();
    assert_eq!(raw.len(), 64);
    let mac = c.sign(&SignAlgorithm::Hmac, &g, data).unwrap();
    let k2 = c
        .import_key(KeyFormat::Raw, &raw, &alg, false, &[Verify])
        .unwrap();
    assert!(c.verify(&SignAlgorithm::Hmac, &k2, &mac, data).unwrap());
}

fn aes_gcm<T: SubtleCrypto>(c: &T, strict: bool) {
    // The GCM paper's test case 2: zero key and IV, 16 zero bytes.
    let k = need!(
        strict,
        "AES-GCM import",
        c.import_key(
            KeyFormat::Raw,
            &[0; 16],
            &ImportAlgorithm::AesGcm,
            false,
            &[Encrypt, Decrypt]
        )
    );
    let ct = need!(
        strict,
        "AES-GCM encrypt",
        c.encrypt(&gcm(&[0; 12]), &k, &[0; 16])
    );
    assert_eq!(
        ct,
        unhex("0388dace60b6a392f328c2b971b2fe78ab6e47d42cec13bdf53a67b21257bddf")
    );
    assert_eq!(c.decrypt(&gcm(&[0; 12]), &k, &ct).unwrap(), vec![0; 16]);

    for length in [128, 256] {
        let k = secret(
            c,
            strict,
            KeyAlgorithm::AesGcm { length },
            false,
            &[Encrypt, Decrypt],
        )
        .unwrap();
        let params = AesGcmParams {
            iv: &IV,
            additional_data: b"header",
            tag_length: 128,
        };
        let alg = CipherAlgorithm::AesGcm(params);
        let plain = b"a payload of some length, not a block multiple";
        let ct = c.encrypt(&alg, &k, plain).unwrap();
        assert_eq!(ct.len(), plain.len() + 16);
        assert_eq!(c.decrypt(&alg, &k, &ct).unwrap(), plain);
        let mut tampered = ct.clone();
        *tampered.last_mut().unwrap() ^= 1;
        assert_eq!(
            name(c.decrypt(&alg, &k, &tampered)),
            "OperationError",
            "a tampered tag"
        );
        let other_aad = CipherAlgorithm::AesGcm(AesGcmParams {
            additional_data: b"HEADER",
            ..params
        });
        assert_eq!(
            name(c.decrypt(&other_aad, &k, &ct)),
            "OperationError",
            "other AAD"
        );
        assert_eq!(
            name(c.decrypt(&alg, &k, &ct[..15])),
            "OperationError",
            "shorter than a tag"
        );
    }
}

fn ecdh<T: SubtleCrypto>(c: &T, strict: bool) {
    let Some(a) = pair(
        c,
        strict,
        KeyAlgorithm::ECDH_P256,
        false,
        &[DeriveKey, DeriveBits],
    ) else {
        return;
    };
    let b = pair(c, strict, KeyAlgorithm::ECDH_P256, false, &[DeriveKey]).unwrap();
    assert!(
        a.public_key.usages().is_empty(),
        "an ECDH public key has no usages"
    );
    assert_eq!(
        a.private_key.usages(),
        KeyUsages::of(&[DeriveKey, DeriveBits])
    );
    let aes = KeyAlgorithm::AesGcm { length: 256 };
    let ab = need!(
        strict,
        "ECDH derive",
        c.derive_key(
            &DeriveAlgorithm::Ecdh(EcdhKeyDeriveParams {
                public: &b.public_key
            }),
            &a.private_key,
            &aes,
            true,
            &[Encrypt, Decrypt],
        )
    );
    let ba = c
        .derive_key(
            &DeriveAlgorithm::Ecdh(EcdhKeyDeriveParams {
                public: &a.public_key,
            }),
            &b.private_key,
            &aes,
            true,
            &[Encrypt, Decrypt],
        )
        .unwrap();
    assert_eq!(
        *c.export_key(KeyFormat::Raw, &ab).unwrap(),
        *c.export_key(KeyFormat::Raw, &ba).unwrap(),
        "both sides agree"
    );
    let ct = c.encrypt(&gcm(&IV), &ab, b"hello").unwrap();
    assert_eq!(c.decrypt(&gcm(&IV), &ba, &ct).unwrap(), b"hello");

    // A shorter AES-KW key from the same agreement: its first 128 bits.
    let kw = c
        .derive_key(
            &DeriveAlgorithm::Ecdh(EcdhKeyDeriveParams {
                public: &b.public_key,
            }),
            &a.private_key,
            &KeyAlgorithm::AesKw { length: 128 },
            true,
            &[WrapKey],
        )
        .unwrap();
    assert_eq!(
        *c.export_key(KeyFormat::Raw, &kw).unwrap(),
        c.export_key(KeyFormat::Raw, &ab).unwrap()[..16]
    );
    // The public key round-trips and still derives.
    let spki = c.export_key(KeyFormat::Spki, &b.public_key).unwrap();
    let b_pub = c
        .import_key(KeyFormat::Spki, &spki, &ECDH_IMPORT, true, &[])
        .unwrap();
    let again = c
        .derive_key(
            &DeriveAlgorithm::Ecdh(EcdhKeyDeriveParams { public: &b_pub }),
            &a.private_key,
            &aes,
            true,
            &[Encrypt],
        )
        .unwrap();
    assert_eq!(
        *c.export_key(KeyFormat::Raw, &again).unwrap(),
        *c.export_key(KeyFormat::Raw, &ab).unwrap()
    );
    // Too long for P-256.
    let e = c.derive_key(
        &DeriveAlgorithm::Ecdh(EcdhKeyDeriveParams {
            public: &b.public_key,
        }),
        &a.private_key,
        &KeyAlgorithm::Hmac {
            hash: HashAlgorithm::Sha256,
            length: 512,
        },
        true,
        &[Sign],
    );
    assert_eq!(name(e), "OperationError");
}

fn hkdf<T: SubtleCrypto>(c: &T, strict: bool) {
    // RFC 5869 test case 1.
    let ikm = [0x0b; 22];
    let salt = unhex("000102030405060708090a0b0c");
    let info = unhex("f0f1f2f3f4f5f6f7f8f9");
    let okm = unhex(
        "3cb25f25faacd57a90434f64d0362f2a2d2d0a90cf1a5a4c5db02d56ecc4c5bf34007208d5b887185865",
    );
    assert_eq!(
        name(c.import_key(
            KeyFormat::Raw,
            &ikm,
            &ImportAlgorithm::Hkdf,
            true,
            &[DeriveKey]
        )),
        "SyntaxError",
        "an HKDF key is never extractable"
    );
    let base = need!(
        strict,
        "HKDF import",
        c.import_key(
            KeyFormat::Raw,
            &ikm,
            &ImportAlgorithm::Hkdf,
            false,
            &[DeriveKey]
        )
    );
    let params = HkdfParams {
        hash: HashAlgorithm::Sha256,
        salt: &salt,
        info: &info,
    };
    let derived = need!(
        strict,
        "HKDF derive",
        c.derive_key(
            &DeriveAlgorithm::Hkdf(params),
            &base,
            &KeyAlgorithm::Hmac {
                hash: HashAlgorithm::Sha256,
                length: 42 * 8
            },
            true,
            &[Sign],
        )
    );
    assert_eq!(*c.export_key(KeyFormat::Raw, &derived).unwrap(), okm);
    assert_eq!(
        name(c.export_key(KeyFormat::Raw, &base)),
        "InvalidAccessError",
        "HKDF keys are not extractable"
    );
}

fn import_export<T: SubtleCrypto>(c: &T, strict: bool) {
    // Extractable private keys go out as PKCS#8 and come back.
    for alg in [KeyAlgorithm::ECDSA_P256, KeyAlgorithm::ECDH_P256] {
        let usages: &[_] = if alg == KeyAlgorithm::ECDSA_P256 {
            &[Sign, Verify]
        } else {
            &[DeriveKey]
        };
        let Some(p) = pair(c, strict, alg, true, usages) else {
            return;
        };
        let der = need!(
            strict,
            "pkcs8 export",
            c.export_key(KeyFormat::Pkcs8, &p.private_key)
        );
        assert_eq!(
            name(c.export_key(KeyFormat::Raw, &p.private_key)),
            "InvalidAccessError"
        );
        assert_eq!(
            name(c.export_key(KeyFormat::Spki, &p.private_key)),
            "InvalidAccessError"
        );
        assert_eq!(
            name(c.export_key(KeyFormat::Pkcs8, &p.public_key)),
            "InvalidAccessError"
        );
        let ia = alg.import_algorithm();
        let back = need!(
            strict,
            "pkcs8 import",
            c.import_key(KeyFormat::Pkcs8, &der, &ia, true, &usages[..1])
        );
        assert_eq!(back.kind(), KeyType::Private);
        assert_eq!(
            *c.export_key(KeyFormat::Pkcs8, &back).unwrap(),
            *der,
            "the same key comes back out"
        );
        if alg == KeyAlgorithm::ECDSA_P256 {
            let sig = c.sign(&SignAlgorithm::ECDSA_SHA256, &back, b"m").unwrap();
            assert!(
                c.verify(&SignAlgorithm::ECDSA_SHA256, &p.public_key, &sig, b"m")
                    .unwrap()
            );
        }
    }
    let k = secret(
        c,
        strict,
        KeyAlgorithm::AesKw { length: 128 },
        true,
        &[WrapKey, UnwrapKey],
    )
    .unwrap();
    let raw = c.export_key(KeyFormat::Raw, &k).unwrap();
    assert_eq!(raw.len(), 16);
    let back = c
        .import_key(
            KeyFormat::Raw,
            &raw,
            &ImportAlgorithm::AesKw,
            true,
            &[WrapKey],
        )
        .unwrap();
    assert_eq!(back.algorithm(), KeyAlgorithm::AesKw { length: 128 });
    assert_eq!(*c.export_key(KeyFormat::Raw, &back).unwrap(), *raw);
    assert_eq!(
        name(c.import_key(
            KeyFormat::Raw,
            &[1; 17],
            &ImportAlgorithm::AesGcm,
            true,
            &[Encrypt]
        )),
        "DataError"
    );
    assert_eq!(
        name(c.import_key(KeyFormat::Spki, b"not der", &ECDSA_IMPORT, true, &[Verify])),
        "DataError"
    );
    assert_eq!(
        name(c.import_key(KeyFormat::Raw, &[4; 65], &ECDSA_IMPORT, true, &[Verify])),
        "DataError",
        "not on the curve"
    );
}

fn wrap_unwrap<T: SubtleCrypto>(c: &T, strict: bool) {
    // RFC 3394 4.1: a 128-bit key under a 128-bit KEK.
    let kek = need!(
        strict,
        "AES-KW import",
        c.import_key(
            KeyFormat::Raw,
            &unhex("000102030405060708090A0B0C0D0E0F"),
            &ImportAlgorithm::AesKw,
            false,
            &[WrapKey, UnwrapKey],
        )
    );
    let key = c
        .import_key(
            KeyFormat::Raw,
            &unhex("00112233445566778899AABBCCDDEEFF"),
            &ImportAlgorithm::AesGcm,
            true,
            &[Encrypt, Decrypt],
        )
        .unwrap();
    let wrapped = need!(
        strict,
        "AES-KW wrap",
        c.wrap_key(KeyFormat::Raw, &key, &kek, &WrapAlgorithm::AesKw)
    );
    assert_eq!(
        wrapped,
        unhex("1FA68B0A8112B447AEF34BD8FB5A7B829D3E862371D2CFE5")
    );
    let back = need!(
        strict,
        "AES-KW unwrap",
        c.unwrap_key(
            KeyFormat::Raw,
            &wrapped,
            &kek,
            &WrapAlgorithm::AesKw,
            &ImportAlgorithm::AesGcm,
            false,
            &[Decrypt],
        )
    );
    assert_eq!(back.algorithm(), KeyAlgorithm::AesGcm { length: 128 });
    assert!(!back.extractable());
    let ct = c
        .encrypt(&gcm(&IV), &key, b"under the unwrapped key")
        .unwrap();
    assert_eq!(
        c.decrypt(&gcm(&IV), &back, &ct).unwrap(),
        b"under the unwrapped key"
    );
    let mut bad = wrapped.clone();
    bad[3] ^= 1;
    let e = c.unwrap_key(
        KeyFormat::Raw,
        &bad,
        &kek,
        &WrapAlgorithm::AesKw,
        &ImportAlgorithm::AesGcm,
        false,
        &[Decrypt],
    );
    assert_eq!(name(e), "OperationError", "a corrupt wrapped key");

    // AES-GCM wrapping a PKCS#8 private key and an SPKI public key.
    let wk = secret(
        c,
        strict,
        KeyAlgorithm::AesGcm { length: 256 },
        false,
        // encrypt/decrypt too: a token without native AES-GCM wrapping
        // wraps by export + C_Encrypt (see gcm_wrap_only_keys).
        &[Encrypt, Decrypt, WrapKey, UnwrapKey],
    )
    .unwrap();
    let p = pair(c, strict, KeyAlgorithm::ECDSA_P256, true, &[Sign, Verify]).unwrap();
    let alg = WrapAlgorithm::AesGcm(AesGcmParams::new(&IV));
    let w = need!(
        strict,
        "AES-GCM wrap pkcs8",
        c.wrap_key(KeyFormat::Pkcs8, &p.private_key, &wk, &alg)
    );
    let private = need!(
        strict,
        "AES-GCM unwrap pkcs8",
        c.unwrap_key(
            KeyFormat::Pkcs8,
            &w,
            &wk,
            &alg,
            &ECDSA_IMPORT,
            false,
            &[Sign]
        )
    );
    let sig = c
        .sign(&SignAlgorithm::ECDSA_SHA256, &private, b"m")
        .unwrap();
    assert!(
        c.verify(&SignAlgorithm::ECDSA_SHA256, &p.public_key, &sig, b"m")
            .unwrap()
    );
    let w = c
        .wrap_key(KeyFormat::Spki, &p.public_key, &wk, &alg)
        .unwrap();
    let public = c
        .unwrap_key(
            KeyFormat::Spki,
            &w,
            &wk,
            &alg,
            &ECDSA_IMPORT,
            true,
            &[Verify],
        )
        .unwrap();
    assert!(
        c.verify(&SignAlgorithm::ECDSA_SHA256, &public, &sig, b"m")
            .unwrap()
    );
    let other_iv = WrapAlgorithm::AesGcm(AesGcmParams::new(&[1; 12]));
    let e = c.unwrap_key(
        KeyFormat::Spki,
        &w,
        &wk,
        &other_iv,
        &ECDSA_IMPORT,
        true,
        &[Verify],
    );
    assert_eq!(name(e), "OperationError", "another IV");

    // AES-KW of a PKCS#8 key works when the encoding is a multiple of 8
    // bytes (Ed25519's is 48); P-256's (138 bytes here) is an
    // OperationError, as in a browser.
    let kek = secret(
        c,
        strict,
        KeyAlgorithm::AesKw { length: 256 },
        false,
        &[WrapKey, UnwrapKey],
    )
    .unwrap();
    let r = c.wrap_key(
        KeyFormat::Pkcs8,
        &p.private_key,
        &kek,
        &WrapAlgorithm::AesKw,
    );
    println!(
        "INFO: AES-KW of a P-256 PKCS#8 key: {:?}",
        r.map(|w| w.len()).map_err(|e| e.to_string())
    );
    let ed = pair(c, strict, KeyAlgorithm::Ed25519, true, &[Sign, Verify]).unwrap();
    let w = need!(
        strict,
        "AES-KW wrap Ed25519 pkcs8",
        c.wrap_key(
            KeyFormat::Pkcs8,
            &ed.private_key,
            &kek,
            &WrapAlgorithm::AesKw
        )
    );
    let back = need!(
        strict,
        "AES-KW unwrap Ed25519 pkcs8",
        c.unwrap_key(
            KeyFormat::Pkcs8,
            &w,
            &kek,
            &WrapAlgorithm::AesKw,
            &ImportAlgorithm::Ed25519,
            false,
            &[Sign]
        )
    );
    assert_eq!(
        c.sign(&SignAlgorithm::Ed25519, &back, b"m").unwrap(),
        c.sign(&SignAlgorithm::Ed25519, &ed.private_key, b"m")
            .unwrap()
    );
    let r = c.wrap_key(KeyFormat::Spki, &ed.public_key, &kek, &WrapAlgorithm::AesKw);
    println!(
        "INFO: AES-KW of an Ed25519 SPKI key: {:?}",
        r.map(|w| w.len()).map_err(|e| e.to_string())
    );
}

fn refusals<T: SubtleCrypto>(c: &T, strict: bool) {
    let Some(k) = secret(
        c,
        strict,
        KeyAlgorithm::AesGcm { length: 128 },
        false,
        &[Encrypt],
    ) else {
        return;
    };
    let ct = c.encrypt(&gcm(&IV), &k, b"x").unwrap();
    assert_eq!(
        name(c.decrypt(&gcm(&IV), &k, &ct)),
        "InvalidAccessError",
        "no decrypt usage"
    );
    assert_eq!(
        name(c.export_key(KeyFormat::Raw, &k)),
        "InvalidAccessError",
        "not extractable"
    );
    assert_eq!(
        name(c.export_key(KeyFormat::Spki, &k)),
        "NotSupportedError",
        "AES as SPKI"
    );
    assert_eq!(
        name(c.encrypt(&gcm(&[0; 16]), &k, b"x")),
        "NotSupportedError",
        "a 128-bit IV"
    );
    let kek = secret(
        c,
        strict,
        KeyAlgorithm::AesKw { length: 256 },
        false,
        &[WrapKey],
    )
    .unwrap();
    assert_eq!(
        name(c.wrap_key(KeyFormat::Raw, &k, &kek, &WrapAlgorithm::AesKw)),
        "InvalidAccessError",
        "wrapping a key that is not extractable"
    );
    assert_eq!(
        name(c.encrypt(&gcm(&IV), &kek, b"x")),
        "InvalidAccessError",
        "AES-KW cannot encrypt"
    );
    let e = c.unwrap_key(
        KeyFormat::Raw,
        &[0; 24],
        &kek,
        &WrapAlgorithm::AesKw,
        &ImportAlgorithm::AesGcm,
        false,
        &[Encrypt],
    );
    assert_eq!(name(e), "InvalidAccessError", "no unwrapKey usage");
    let x = secret(
        c,
        strict,
        KeyAlgorithm::AesGcm { length: 128 },
        true,
        &[Encrypt],
    )
    .unwrap();
    assert_eq!(
        name(c.wrap_key(
            KeyFormat::Raw,
            &x,
            &k,
            &WrapAlgorithm::AesGcm(AesGcmParams::new(&IV))
        )),
        "InvalidAccessError",
        "a wrapping key without wrapKey"
    );

    let p = pair(c, strict, KeyAlgorithm::ECDSA_P256, false, &[Sign, Verify]).unwrap();
    let alg = SignAlgorithm::ECDSA_SHA256;
    assert_eq!(
        name(c.sign(&alg, &p.public_key, b"m")),
        "InvalidAccessError",
        "a public key signs"
    );
    assert_eq!(
        name(c.sign(&SignAlgorithm::Ed25519, &p.private_key, b"m")),
        "InvalidAccessError"
    );
    let sig = c.sign(&alg, &p.private_key, b"m").unwrap();
    assert_eq!(
        name(c.verify(&alg, &p.private_key, &sig, b"m")),
        "InvalidAccessError"
    );
    assert_eq!(
        name(c.export_key(KeyFormat::Pkcs8, &p.private_key)),
        "InvalidAccessError"
    );
    assert_eq!(
        name(c.wrap_key(
            KeyFormat::Pkcs8,
            &p.private_key,
            &kek,
            &WrapAlgorithm::AesKw
        )),
        "InvalidAccessError"
    );
    let e = c.derive_key(
        &DeriveAlgorithm::Ecdh(EcdhKeyDeriveParams {
            public: &p.public_key,
        }),
        &p.private_key,
        &KeyAlgorithm::AesGcm { length: 128 },
        false,
        &[Encrypt],
    );
    assert_eq!(name(e), "InvalidAccessError", "ECDH with an ECDSA key");

    let g = |alg: KeyAlgorithm, u: &[mw_key::KeyUsage]| c.generate_key(&alg, false, u).map(|_| ());
    assert_eq!(name(g(KeyAlgorithm::ECDSA_P256, &[Encrypt])), "SyntaxError");
    assert_eq!(
        name(g(KeyAlgorithm::ECDSA_P256, &[Verify])),
        "SyntaxError",
        "no private usage"
    );
    assert_eq!(
        name(g(KeyAlgorithm::AesGcm { length: 128 }, &[])),
        "SyntaxError"
    );
    assert_eq!(
        name(g(KeyAlgorithm::AesGcm { length: 192 }, &[Encrypt])),
        "NotSupportedError"
    );
    assert_eq!(
        name(g(KeyAlgorithm::Hkdf, &[DeriveKey])),
        "NotSupportedError"
    );
}

/// A wrap-only AES-GCM key either wraps (software; a token with native
/// `CKM_AES_GCM` wrapping) or is refused with `NotSupportedError` (a token
/// that would need `CKA_ENCRYPT` for it): never a key whose token flags
/// allow more than its usages.
fn gcm_wrap_only_keys<T: SubtleCrypto>(c: &T, strict: bool) {
    let alg = KeyAlgorithm::AesGcm { length: 256 };
    match c.generate_key(&alg, false, &[WrapKey, UnwrapKey]) {
        Ok(k) => {
            let k = k.into_key().unwrap();
            assert_eq!(k.usages(), KeyUsages::of(&[WrapKey, UnwrapKey]));
            assert_eq!(name(c.encrypt(&gcm(&IV), &k, b"x")), "InvalidAccessError");
            let data = secret(
                c,
                strict,
                KeyAlgorithm::AesKw { length: 128 },
                true,
                &[WrapKey],
            )
            .unwrap();
            let wa = WrapAlgorithm::AesGcm(AesGcmParams::new(&IV));
            let w = c.wrap_key(KeyFormat::Raw, &data, &k, &wa).unwrap();
            c.unwrap_key(
                KeyFormat::Raw,
                &w,
                &k,
                &wa,
                &ImportAlgorithm::AesKw,
                false,
                &[WrapKey],
            )
            .unwrap();
        }
        Err(Error::NotSupportedError(m)) if !strict => {
            println!("NOT SUPPORTED: a wrap-only AES-GCM key: {m}");
        }
        Err(e) => panic!("wrap-only AES-GCM key: {e}"),
    }
    for u in [&[WrapKey][..], &[UnwrapKey], &[Encrypt, UnwrapKey]] {
        let r = c.import_key(KeyFormat::Raw, &[1; 16], &ImportAlgorithm::AesGcm, false, u);
        if strict {
            r.unwrap();
        } else if let Err(e) = r {
            assert_eq!(e.name(), "NotSupportedError", "{u:?}: {e}");
        }
    }
}

macro_rules! suite {
    ($($name:ident),* $(,)?) => {$(
        mod $name {
            #[test]
            fn soft() {
                super::$name(&mw_key::soft::SoftCrypto, true);
            }
            #[test]
            fn softhsm() {
                super::in_softhsm(concat!(stringify!($name), "::softhsm_child"));
            }
            #[test]
            #[ignore = "run by softhsm with SOFTHSM2_CONF set"]
            fn softhsm_child() {
                super::$name(&super::token(), false);
            }
        }
    )*};
}

suite!(
    gcm_wrap_only_keys,
    ecdsa,
    ed25519,
    hmac,
    aes_gcm,
    ecdh,
    hkdf,
    import_export,
    wrap_unwrap,
    refusals
);

// ---- the two backends against each other ----

fn interop(soft: &SoftCrypto, hsm: &Pkcs11Crypto) {
    let alg = SignAlgorithm::ECDSA_SHA256;
    let msg = b"signed in one, verified in the other";
    // ECDSA: the token signs, software verifies; and back.
    let t = hsm
        .generate_key(&KeyAlgorithm::ECDSA_P256, false, &[Sign, Verify])
        .unwrap()
        .into_pair()
        .unwrap();
    let s = soft
        .generate_key(&KeyAlgorithm::ECDSA_P256, false, &[Sign, Verify])
        .unwrap()
        .into_pair()
        .unwrap();
    let t_pub = soft
        .import_key(
            KeyFormat::Spki,
            &hsm.export_key(KeyFormat::Spki, &t.public_key).unwrap(),
            &ECDSA_IMPORT,
            true,
            &[Verify],
        )
        .unwrap();
    let s_pub = hsm
        .import_key(
            KeyFormat::Raw,
            &soft.export_key(KeyFormat::Raw, &s.public_key).unwrap(),
            &ECDSA_IMPORT,
            true,
            &[Verify],
        )
        .unwrap();
    assert!(
        soft.verify(
            &alg,
            &t_pub,
            &hsm.sign(&alg, &t.private_key, msg).unwrap(),
            msg
        )
        .unwrap()
    );
    assert!(
        hsm.verify(
            &alg,
            &s_pub,
            &soft.sign(&alg, &s.private_key, msg).unwrap(),
            msg
        )
        .unwrap()
    );
    assert!(
        !hsm.verify(
            &alg,
            &s_pub,
            &soft.sign(&alg, &s.private_key, b"x").unwrap(),
            msg
        )
        .unwrap()
    );

    // Ed25519, where the token has it: the same key gives the same signature.
    let ed = soft
        .generate_key(&KeyAlgorithm::Ed25519, true, &[Sign, Verify])
        .unwrap()
        .into_pair()
        .unwrap();
    let der = soft.export_key(KeyFormat::Pkcs8, &ed.private_key).unwrap();
    if let Some(ed_t) = ok(
        false,
        "Ed25519 pkcs8 into the token",
        hsm.import_key(
            KeyFormat::Pkcs8,
            &der,
            &ImportAlgorithm::Ed25519,
            false,
            &[Sign],
        ),
    ) {
        let sig = hsm.sign(&SignAlgorithm::Ed25519, &ed_t, msg).unwrap();
        assert_eq!(
            sig,
            soft.sign(&SignAlgorithm::Ed25519, &ed.private_key, msg)
                .unwrap()
        );
        let ed_pub = hsm
            .import_key(
                KeyFormat::Spki,
                &soft.export_key(KeyFormat::Spki, &ed.public_key).unwrap(),
                &ImportAlgorithm::Ed25519,
                true,
                &[Verify],
            )
            .unwrap();
        assert!(
            hsm.verify(&SignAlgorithm::Ed25519, &ed_pub, &sig, msg)
                .unwrap()
        );
    }

    // ECDH: each side derives with its private key and the other's public
    // key; the keys agree and decrypt each other's messages.
    let ta = hsm
        .generate_key(&KeyAlgorithm::ECDH_P256, false, &[DeriveKey])
        .unwrap()
        .into_pair()
        .unwrap();
    let sb = soft
        .generate_key(&KeyAlgorithm::ECDH_P256, false, &[DeriveKey])
        .unwrap()
        .into_pair()
        .unwrap();
    let sb_in_t = hsm
        .import_key(
            KeyFormat::Spki,
            &soft.export_key(KeyFormat::Spki, &sb.public_key).unwrap(),
            &ECDH_IMPORT,
            true,
            &[],
        )
        .unwrap();
    let ta_in_s = soft
        .import_key(
            KeyFormat::Raw,
            &hsm.export_key(KeyFormat::Raw, &ta.public_key).unwrap(),
            &ECDH_IMPORT,
            true,
            &[],
        )
        .unwrap();
    let aes = KeyAlgorithm::AesGcm { length: 256 };
    let kt = hsm
        .derive_key(
            &DeriveAlgorithm::Ecdh(EcdhKeyDeriveParams { public: &sb_in_t }),
            &ta.private_key,
            &aes,
            true,
            &[Encrypt, Decrypt],
        )
        .unwrap();
    let ks = soft
        .derive_key(
            &DeriveAlgorithm::Ecdh(EcdhKeyDeriveParams { public: &ta_in_s }),
            &sb.private_key,
            &aes,
            true,
            &[Encrypt, Decrypt],
        )
        .unwrap();
    assert_eq!(
        *hsm.export_key(KeyFormat::Raw, &kt).unwrap(),
        *soft.export_key(KeyFormat::Raw, &ks).unwrap()
    );
    let ct = hsm.encrypt(&gcm(&IV), &kt, b"from the token").unwrap();
    assert_eq!(
        soft.decrypt(&gcm(&IV), &ks, &ct).unwrap(),
        b"from the token"
    );
    let ct = soft.encrypt(&gcm(&IV), &ks, b"from software").unwrap();
    assert_eq!(hsm.decrypt(&gcm(&IV), &kt, &ct).unwrap(), b"from software");

    // One KEK in both: wrap in one, unwrap in the other.
    let kek_s = soft
        .generate_key(
            &KeyAlgorithm::AesKw { length: 256 },
            true,
            &[WrapKey, UnwrapKey],
        )
        .unwrap()
        .into_key()
        .unwrap();
    let kek_t = hsm
        .import_key(
            KeyFormat::Raw,
            &soft.export_key(KeyFormat::Raw, &kek_s).unwrap(),
            &ImportAlgorithm::AesKw,
            false,
            &[WrapKey, UnwrapKey],
        )
        .unwrap();
    let data_t = hsm
        .generate_key(
            &KeyAlgorithm::AesGcm { length: 128 },
            true,
            &[Encrypt, Decrypt],
        )
        .unwrap()
        .into_key()
        .unwrap();
    let w = hsm
        .wrap_key(KeyFormat::Raw, &data_t, &kek_t, &WrapAlgorithm::AesKw)
        .unwrap();
    let data_s = soft
        .unwrap_key(
            KeyFormat::Raw,
            &w,
            &kek_s,
            &WrapAlgorithm::AesKw,
            &ImportAlgorithm::AesGcm,
            false,
            &[Decrypt],
        )
        .unwrap();
    let ct = hsm.encrypt(&gcm(&IV), &data_t, b"wrapped across").unwrap();
    assert_eq!(
        soft.decrypt(&gcm(&IV), &data_s, &ct).unwrap(),
        b"wrapped across"
    );
    let w = soft
        .wrap_key(
            KeyFormat::Raw,
            &soft
                .import_key(
                    KeyFormat::Raw,
                    &[9; 32],
                    &ImportAlgorithm::AesGcm,
                    true,
                    &[Encrypt],
                )
                .unwrap(),
            &kek_s,
            &WrapAlgorithm::AesKw,
        )
        .unwrap();
    let k = hsm
        .unwrap_key(
            KeyFormat::Raw,
            &w,
            &kek_t,
            &WrapAlgorithm::AesKw,
            &ImportAlgorithm::AesGcm,
            true,
            &[Encrypt, Decrypt],
        )
        .unwrap();
    assert_eq!(*hsm.export_key(KeyFormat::Raw, &k).unwrap(), vec![9; 32]);

    // A software ECDSA key wrapped with AES-GCM, unwrapped into the token
    // (not extractable there), signs what software verifies.
    let gk_s = soft
        .generate_key(
            &KeyAlgorithm::AesGcm { length: 256 },
            true,
            &[WrapKey, UnwrapKey],
        )
        .unwrap()
        .into_key()
        .unwrap();
    let gk_t = hsm
        .import_key(
            KeyFormat::Raw,
            &soft.export_key(KeyFormat::Raw, &gk_s).unwrap(),
            &ImportAlgorithm::AesGcm,
            false,
            &[Encrypt, Decrypt, WrapKey, UnwrapKey],
        )
        .unwrap();
    let galg = WrapAlgorithm::AesGcm(AesGcmParams::new(&IV));
    let e = soft
        .generate_key(&KeyAlgorithm::ECDSA_P256, true, &[Sign, Verify])
        .unwrap()
        .into_pair()
        .unwrap();
    let w = soft
        .wrap_key(KeyFormat::Pkcs8, &e.private_key, &gk_s, &galg)
        .unwrap();
    let in_t = hsm
        .unwrap_key(
            KeyFormat::Pkcs8,
            &w,
            &gk_t,
            &galg,
            &ECDSA_IMPORT,
            false,
            &[Sign],
        )
        .unwrap();
    assert_eq!(
        name(hsm.export_key(KeyFormat::Pkcs8, &in_t)),
        "InvalidAccessError"
    );
    let sig = hsm.sign(&alg, &in_t, msg).unwrap();
    assert!(soft.verify(&alg, &e.public_key, &sig, msg).unwrap());

    // HMAC and AES-GCM: one key, the same output.
    let hk = [0x5a; 32];
    let h_alg = ImportAlgorithm::Hmac {
        hash: HashAlgorithm::Sha256,
        length: None,
    };
    let hs = soft
        .import_key(KeyFormat::Raw, &hk, &h_alg, false, &[Sign])
        .unwrap();
    let ht = hsm
        .import_key(KeyFormat::Raw, &hk, &h_alg, false, &[Sign])
        .unwrap();
    assert_eq!(
        soft.sign(&SignAlgorithm::Hmac, &hs, msg).unwrap(),
        hsm.sign(&SignAlgorithm::Hmac, &ht, msg).unwrap()
    );
}

#[test]
fn softhsm_interop() {
    in_softhsm("softhsm_interop_child");
}

#[test]
#[ignore = "run by softhsm_interop with SOFTHSM2_CONF set"]
fn softhsm_interop_child() {
    interop(&SoftCrypto, &token());
}

/// Labelled keys are token objects: found again by label in a new
/// session, listed, refused a second time, and deleted.
#[test]
fn softhsm_labelled_keys() {
    in_softhsm("softhsm_labelled_keys_child");
}

#[test]
#[ignore = "run by softhsm_labelled_keys with SOFTHSM2_CONF set"]
fn softhsm_labelled_keys_child() {
    let t = token();
    let signer = t.with_label("mw-key-sign");
    let p = signer
        .generate_key(&KeyAlgorithm::ECDSA_P256, false, &[Sign, Verify])
        .unwrap()
        .into_pair()
        .unwrap();
    assert_eq!(p.private_key.label(), Some("mw-key-sign"));
    let again = signer
        .generate_key(&KeyAlgorithm::ECDSA_P256, false, &[Sign])
        .unwrap_err();
    assert!(again.message().contains("already"), "{again}");
    let kek = t.with_label("mw-key-kek");
    kek.generate_key(
        &KeyAlgorithm::AesKw { length: 256 },
        false,
        &[WrapKey, UnwrapKey],
    )
    .unwrap();
    let ecdh = t.with_label("mw-key-ecdh");
    ecdh.generate_key(&KeyAlgorithm::ECDH_P256, false, &[DeriveKey])
        .unwrap();
    let ses = t
        .generate_key(&KeyAlgorithm::AesGcm { length: 128 }, false, &[Encrypt])
        .unwrap()
        .into_key()
        .unwrap();
    assert_eq!(ses.label(), None, "an unlabelled key is a session object");

    // A new session (as the CLI opens one per run) finds the token objects.
    let t2 = token_again();
    let found = t2.find("mw-key-sign").unwrap().into_pair().expect("a pair");
    assert_eq!(found.private_key.algorithm(), KeyAlgorithm::ECDSA_P256);
    assert_eq!(found.private_key.usages(), KeyUsages::of(&[Sign]));
    assert_eq!(found.public_key.usages(), KeyUsages::of(&[Verify]));
    assert!(!found.private_key.extractable());
    let sig = t2
        .sign(&SignAlgorithm::ECDSA_SHA256, &found.private_key, b"m")
        .unwrap();
    assert!(
        t.verify(&SignAlgorithm::ECDSA_SHA256, &p.public_key, &sig, b"m")
            .unwrap()
    );
    let k = t2.find("mw-key-kek").unwrap().into_key().unwrap();
    assert_eq!(k.algorithm(), KeyAlgorithm::AesKw { length: 256 });
    assert_eq!(k.usages(), KeyUsages::of(&[WrapKey, UnwrapKey]));
    let e = t2.find("mw-key-ecdh").unwrap().into_pair().unwrap();
    assert_eq!(e.private_key.algorithm(), KeyAlgorithm::ECDH_P256);
    assert!(e.public_key.usages().is_empty());
    assert_eq!(
        e.private_key.usages(),
        KeyUsages::of(&[DeriveKey]),
        "read back with the usages it was made with, no more"
    );
    assert_eq!(t2.find("nope").unwrap_err().name(), "NotFoundError");

    // No usage escalation through the token's flags: a wrap-only AES-GCM
    // key is refused where wrapping would need CKA_ENCRYPT, or else reads
    // back without encrypt/decrypt; a key with encrypt and wrapKey reads
    // back with exactly those.
    let gcm_alg = KeyAlgorithm::AesGcm { length: 256 };
    match t
        .with_label("mw-key-gcm-wrap")
        .generate_key(&gcm_alg, false, &[WrapKey, UnwrapKey])
    {
        Err(e) => {
            assert_eq!(e.name(), "NotSupportedError", "{e}");
            assert_eq!(
                token_again().find("mw-key-gcm-wrap").unwrap_err().name(),
                "NotFoundError",
                "nothing was left on the token"
            );
        }
        Ok(_) => {
            let k = token_again()
                .find("mw-key-gcm-wrap")
                .unwrap()
                .into_key()
                .unwrap();
            assert_eq!(k.usages(), KeyUsages::of(&[WrapKey, UnwrapKey]));
        }
    }
    t.with_label("mw-key-gcm-ew")
        .generate_key(&gcm_alg, false, &[Encrypt, WrapKey])
        .unwrap();
    let k = token_again()
        .find("mw-key-gcm-ew")
        .unwrap()
        .into_key()
        .unwrap();
    assert_eq!(k.usages(), KeyUsages::of(&[Encrypt, WrapKey]));
    assert_eq!(
        name(token_again().decrypt(&gcm(&IV), &k, &[0; 32])),
        "InvalidAccessError"
    );

    let labels: Vec<String> = t2
        .list()
        .unwrap()
        .into_iter()
        .filter_map(|l| match l {
            Listed::Key(k) => k.label().map(str::to_owned),
            Listed::Other { .. } => None,
        })
        .collect();
    for l in ["mw-key-sign", "mw-key-kek", "mw-key-ecdh"] {
        assert!(labels.iter().any(|x| x == l), "{l} in {labels:?}");
    }
    assert_eq!(t2.delete("mw-key-sign").unwrap(), 2);
    assert_eq!(t2.find("mw-key-sign").unwrap_err().name(), "NotFoundError");
    assert_eq!(
        t2.delete("mw-key-sign").unwrap_err().name(),
        "NotFoundError"
    );
    // A labelled import and a labelled derive are token objects too.
    let imported = t
        .with_label("mw-key-imported")
        .import_key(
            KeyFormat::Raw,
            &[3; 16],
            &ImportAlgorithm::AesGcm,
            false,
            &[Encrypt],
        )
        .unwrap();
    assert_eq!(imported.label(), Some("mw-key-imported"));
    assert!(token_again().find("mw-key-imported").is_ok());
    // A key unwrapped inside the token (C_UnwrapKey) reads back too, even
    // where the token does not report its length.
    let kek = token_again()
        .find("mw-key-kek")
        .unwrap()
        .into_key()
        .unwrap();
    let data = t
        .import_key(
            KeyFormat::Raw,
            &[4; 16],
            &ImportAlgorithm::AesGcm,
            true,
            &[Encrypt],
        )
        .unwrap();
    let w = t
        .wrap_key(KeyFormat::Raw, &data, &kek, &WrapAlgorithm::AesKw)
        .unwrap();
    t.with_label("mw-key-unwrapped")
        .unwrap_key(
            KeyFormat::Raw,
            &w,
            &kek,
            &WrapAlgorithm::AesKw,
            &ImportAlgorithm::AesGcm,
            false,
            &[Encrypt, Decrypt],
        )
        .unwrap();
    let u = token_again()
        .find("mw-key-unwrapped")
        .unwrap()
        .into_key()
        .unwrap();
    assert_eq!(u.algorithm().name(), "AES-GCM");
    assert_eq!(u.usages(), KeyUsages::of(&[Encrypt, Decrypt]));
    let ct = t.encrypt(&gcm(&IV), &data, b"z").unwrap();
    assert_eq!(t2.decrypt(&gcm(&IV), &u, &ct).unwrap(), b"z");
}

// ---- SoftHSM plumbing ----

const SO_PIN: &str = "so-test-0000";
const USER_PIN: &str = "user-test-1234";
const TOKEN: &str = "mw-key-test";

fn softhsm_module() -> Option<PathBuf> {
    [
        "/usr/lib/softhsm/libsofthsm2.so",
        "/usr/lib/x86_64-linux-gnu/softhsm/libsofthsm2.so",
    ]
    .into_iter()
    .map(PathBuf::from)
    .find(|p| p.exists())
}

/// A fresh, initialised SoftHSM token, logged in. Only in a child.
fn token() -> Pkcs11Crypto {
    assert!(
        std::env::var_os("SOFTHSM2_CONF").is_some(),
        "run through the parent test (it sets SOFTHSM2_CONF)"
    );
    let module = softhsm_module().unwrap();
    init_token(
        &module,
        TOKEN,
        &AuthPin::new(SO_PIN.into()),
        &AuthPin::new(USER_PIN.into()),
    )
    .unwrap();
    token_again()
}

/// Another session on the token [`token`] made.
fn token_again() -> Pkcs11Crypto {
    let at = Location {
        module: softhsm_module().unwrap(),
        token: Some(TOKEN.into()),
    };
    Pkcs11Crypto::open(&at, &AuthPin::new(USER_PIN.into())).unwrap()
}

/// Runs the ignored test `name` in a child process on a fresh SoftHSM2
/// token directory, and prints its `NOT SUPPORTED` notes.
fn in_softhsm(name: &str) {
    if softhsm_module().is_none() {
        assert!(
            std::env::var_os("MW_KEY_REQUIRE_SOFTHSM").is_none(),
            "MW_KEY_REQUIRE_SOFTHSM is set but SoftHSM2 is not installed"
        );
        eprintln!("SKIPPED: SoftHSM2 is not installed (apt install softhsm2)");
        return;
    }
    let tag = name.replace("::", "-");
    let dir = std::env::temp_dir().join(format!("mw-key-softhsm-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("tokens")).unwrap();
    let conf = dir.join("softhsm2.conf");
    std::fs::write(
        &conf,
        format!(
            "directories.tokendir = {}\nobjectstore.backend = file\nlog.level = ERROR\n",
            dir.join("tokens").display()
        ),
    )
    .unwrap();
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            name,
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env("SOFTHSM2_CONF", &conf)
        .env_remove("PKCS11_MODULE")
        .env_remove("PKCS11_TOKEN")
        .env_remove("PKCS11_PIN")
        .env_remove("PKCS11_SO_PIN")
        .output()
        .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    let text =
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{text}");
    assert!(text.contains("1 passed"), "the child ran the test: {text}");
    // libtest puts a child's output after its "test ... " prefix.
    for line in text.lines().filter_map(|l| {
        l.find("NOT SUPPORTED")
            .or_else(|| l.find("INFO:"))
            .map(|i| &l[i..])
    }) {
        println!("softhsm {name}: {line}");
    }
}
