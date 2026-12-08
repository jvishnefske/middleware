//! One conformance suite, generic over `T: SubtleCrypto`, run against the
//! software backend and against a SoftHSM2 token; then the two against
//! each other (a signature, an ECDH secret, a wrapped key made in one and
//! used in the other).
//!
//! The algorithms are CNSA 1.0's (P-384, SHA-384, AES-256). The deprecated
//! ones (P-256, Ed25519, AES-128, SHA-256) are checked twice: refused for
//! anything that makes a key (`deprecated_refused`), and, for keys that
//! already exist (made below the policy by `test_support`, as a token made
//! before the floor holds them), allowed only to verify, decrypt and unwrap
//! (`deprecated_existing`, `softhsm_deprecated_found_by_label`).
//!
//! Vectors: RFC 6979 A.2.6 (ECDSA P-384 SHA-384), RFC 5903 8.2 (ECDH
//! P-384), RFC 4231 4.3 and 4.7 (HMAC-SHA-384), the GCM paper's test case
//! 14 (AES-256-GCM), RFC 3394 4.6 (AES-256-KW). RFC 5869 has no SHA-384
//! case: the HKDF-SHA-384 vector is RFC 5869 test case 1's inputs with
//! SHA-384, computed with `openssl kdf -kdfopt digest:SHA384 ... HKDF`
//! (OpenSSL 3) and cross-checked against Python's `hmac`/`hashlib`. Every
//! vector here was also checked with Python `cryptography` (OpenSSL).
//!
//! Each token test runs in a child test process with `SOFTHSM2_CONF`
//! pointing at a fresh token directory (the crate forbids `unsafe`, so
//! the variable cannot be set in this process); without SoftHSM2 the
//! token tests are skipped with a note, unless `MW_KEY_REQUIRE_SOFTHSM` is
//! set. A mechanism the token lacks prints `NOT SUPPORTED: ...` and ends
//! that part of the suite; the software backend must support everything.

use mw_key::cli::{self, Cmd};
use mw_key::pkcs11::{AuthPin, Listed, Location, Pkcs11Crypto, init_token};
use mw_key::soft::SoftCrypto;
use mw_key::test_support::import_deprecated_key;
use mw_key::{
    AesGcmParams, CipherAlgorithm, CryptoKey, CryptoKeyPair, DEFAULT_SUITE, DeriveAlgorithm,
    EcdhKeyDeriveParams, Error, HashAlgorithm, HkdfParams, ImportAlgorithm, KeyAlgorithm,
    KeyFormat, KeyType, KeyUsage::*, KeyUsages, NamedCurve, Purpose, Result, SignAlgorithm,
    SubtleCrypto, Suite, WrapAlgorithm,
};
use std::path::PathBuf;

const P384: NamedCurve = NamedCurve::P384;
const P256: NamedCurve = NamedCurve::P256;
const ECDSA_IMPORT: ImportAlgorithm = ImportAlgorithm::Ecdsa { named_curve: P384 };
const ECDH_IMPORT: ImportAlgorithm = ImportAlgorithm::Ecdh { named_curve: P384 };
const HMAC_IMPORT: ImportAlgorithm = ImportAlgorithm::Hmac {
    hash: HashAlgorithm::Sha384,
    length: None,
};
const SIGN: SignAlgorithm = SignAlgorithm::ECDSA_SHA384;
const AES256GCM: KeyAlgorithm = KeyAlgorithm::AesGcm { length: 256 };
const AES256KW: KeyAlgorithm = KeyAlgorithm::AesKw { length: 256 };
const IV: [u8; 12] = [7; 12];
const DEPRECATED: &str = "deprecated: not in CNSA 1.0";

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

/// The call fails with `NotSupportedError` saying the algorithm is
/// deprecated.
#[track_caller]
fn refused<T: std::fmt::Debug>(r: Result<T>, what: &str) {
    match r {
        Err(Error::NotSupportedError(m)) => assert!(m.contains(DEPRECATED), "{what}: {m}"),
        other => panic!("{what}: expected a deprecation refusal, got {other:?}"),
    }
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

/// A P-384 PKCS#8 private key with scalar `d` (hex).
fn p384_pkcs8(d: &str) -> Vec<u8> {
    use p384::pkcs8::EncodePrivateKey as _;
    let k = p384::SecretKey::from_slice(&unhex(d)).unwrap();
    k.to_pkcs8_der().unwrap().as_bytes().to_vec()
}

// ---- the suites ----

/// The default suite: `mw-key generate LABEL` (no algorithm) and each
/// `--for PURPOSE`, and `Suite::generate`, make CNSA 1.0 keys that work.
fn defaults<T: SubtleCrypto>(c: &T, strict: bool) {
    let args = |s: &str| s.split_whitespace().map(String::from).collect::<Vec<_>>();
    let Ok(Cmd::Generate {
        algorithm,
        usages,
        extractable,
        ..
    }) = cli::parse(&args("generate k"))
    else {
        panic!("generate k parses")
    };
    assert_eq!(algorithm, KeyAlgorithm::ECDSA_P384, "the CLI's default");
    let p = need!(
        strict,
        "default generate",
        c.generate_key(&algorithm, extractable, &usages)
    )
    .into_pair()
    .expect("a key pair");
    assert_eq!(p.private_key.algorithm(), KeyAlgorithm::ECDSA_P384);
    assert!(!p.private_key.extractable(), "not extractable by default");
    let sig = c.sign(&SIGN, &p.private_key, b"m").unwrap();
    assert!(c.verify(&SIGN, &p.public_key, &sig, b"m").unwrap());

    let suite = Suite::cnsa1();
    assert_eq!(DEFAULT_SUITE, suite);
    for (purpose, want) in [
        (Purpose::Sign, KeyAlgorithm::ECDSA_P384),
        (Purpose::Encrypt, AES256GCM),
        (Purpose::Wrap, AES256KW),
        (Purpose::Agree, KeyAlgorithm::ECDH_P384),
        (Purpose::Mac, KeyAlgorithm::HMAC_SHA384),
    ] {
        assert_eq!(suite.for_purpose(purpose), want);
        let Ok(Cmd::Generate {
            algorithm, usages, ..
        }) = cli::parse(&args(&format!("generate k --for {}", purpose.name())))
        else {
            panic!("generate --for {purpose:?}")
        };
        assert_eq!(algorithm, want, "--for {purpose:?}");
        assert_eq!(KeyUsages::of(&usages), suite.usages(purpose));
        let made = need!(
            strict,
            &format!("Suite::generate {purpose:?}"),
            suite.generate(c, purpose, false)
        );
        let key = match made {
            mw_key::CryptoKeyOrPair::Pair(p) => p.private_key,
            mw_key::CryptoKeyOrPair::Key(k) => k,
        };
        assert_eq!(key.algorithm(), want, "{purpose:?}");
        assert!(!key.extractable());
    }
    // The suite's sign algorithm signs with a key made for signing.
    let p = suite
        .generate(c, Purpose::Sign, false)
        .unwrap()
        .into_pair()
        .unwrap();
    let a = suite.sign_algorithm();
    let sig = c.sign(&a, &p.private_key, b"enrol").unwrap();
    assert!(c.verify(&a, &p.public_key, &sig, b"enrol").unwrap());
    let mac = suite
        .generate(c, Purpose::Mac, false)
        .unwrap()
        .into_key()
        .unwrap();
    let tag = c.sign(&SignAlgorithm::Hmac, &mac, b"x").unwrap();
    assert_eq!(tag.len(), 48, "HMAC-SHA-384");
}

fn ecdsa<T: SubtleCrypto>(c: &T, strict: bool) {
    // RFC 6979 A.2.6: P-384, SHA-384, message "sample" (its s is high;
    // the low-S form verifies too).
    let public = unhex(concat!(
        "04",
        "EC3A4E415B4E19A4568618029F427FA5DA9A8BC4AE92E02E06AAE5286B300C64",
        "DEF8F0EA9055866064A254515480BC13",
        "8015D9B72D7D57244EA8EF9AC0C621896708A59367F9DFB9F54CA84B3F1C9DB1",
        "288B231C3AE0D4FE7344FD2533264720",
    ));
    let rfc_sig = unhex(concat!(
        "94EDBB92A5ECB8AAD4736E56C691916B3F88140666CE9FA73D64C4EA95AD133C",
        "81A648152E44ACF96E36DD1E80FABE46",
        "99EF4AEB15F178CEA1FE40DB2603138F130E740A19624526203B6351D0A3A94F",
        "A329C145786E679E7B82C71A38628AC8",
    ));
    let k = need!(
        strict,
        "ECDSA P-384 import",
        c.import_key(KeyFormat::Raw, &public, &ECDSA_IMPORT, true, &[Verify])
    );
    assert!(
        c.verify(&SIGN, &k, &rfc_sig, b"sample").unwrap(),
        "RFC 6979"
    );
    let low = p384::ecdsa::Signature::from_slice(&rfc_sig)
        .unwrap()
        .normalize_s()
        .expect("high S");
    assert!(c.verify(&SIGN, &k, &low.to_bytes(), b"sample").unwrap());
    assert!(!c.verify(&SIGN, &k, &rfc_sig, b"samplE").unwrap());

    let Some(p) = pair(c, strict, KeyAlgorithm::ECDSA_P384, false, &[Sign, Verify]) else {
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
    for _ in 0..4 {
        let sig = need!(strict, "ECDSA sign", c.sign(&SIGN, &p.private_key, msg));
        assert_eq!(sig.len(), 96);
        let s = p384::ecdsa::Signature::from_slice(&sig).unwrap();
        assert!(s.normalize_s().is_none(), "low S");
        assert!(c.verify(&SIGN, &p.public_key, &sig, msg).unwrap());
        assert!(!c.verify(&SIGN, &p.public_key, &sig, b"other").unwrap());
        let mut bad = sig.clone();
        bad[10] ^= 1;
        assert!(!c.verify(&SIGN, &p.public_key, &bad, msg).unwrap());
        assert!(!c.verify(&SIGN, &p.public_key, &sig[..95], msg).unwrap());
    }
    // SHA-256 on P-384 is refused (deprecated digest), both ways.
    refused(
        c.sign(&SignAlgorithm::ECDSA_SHA256, &p.private_key, msg),
        "ECDSA P-384 with SHA-256",
    );
    refused(
        c.verify(&SignAlgorithm::ECDSA_SHA256, &p.public_key, &[0; 96], msg),
        "ECDSA P-384 verify with SHA-256",
    );

    let sig = c.sign(&SIGN, &p.private_key, msg).unwrap();
    let raw = c.export_key(KeyFormat::Raw, &p.public_key).unwrap();
    assert_eq!((raw.len(), raw[0]), (97, 4), "uncompressed SEC1");
    let spki = c.export_key(KeyFormat::Spki, &p.public_key).unwrap();
    for (f, bytes) in [(KeyFormat::Raw, &raw), (KeyFormat::Spki, &spki)] {
        let k = c
            .import_key(f, bytes, &ECDSA_IMPORT, true, &[Verify])
            .unwrap();
        assert!(c.verify(&SIGN, &k, &sig, msg).unwrap(), "{f:?}");
    }
    // A compressed point imports too.
    let pk = p384::PublicKey::from_sec1_bytes(&raw).unwrap();
    use p384::elliptic_curve::sec1::ToEncodedPoint as _;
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
    assert!(c.verify(&SIGN, &k, &sig, msg).unwrap());
}

fn hmac<T: SubtleCrypto>(c: &T, strict: bool) {
    // RFC 4231 4.7 (test case 6) and 4.3 (test case 2), HMAC-SHA-384.
    let key = [0xaa; 131];
    let data = b"Test Using Larger Than Block-Size Key - Hash Key First";
    let want = unhex(concat!(
        "4ece084485813e9088d2c63a041bc5b44f9ef1012a2b588f",
        "3cd11f05033ac4c60c2ef6ab4030fe8296248df163f44952"
    ));
    let k = need!(
        strict,
        "HMAC import",
        c.import_key(KeyFormat::Raw, &key, &HMAC_IMPORT, false, &[Sign, Verify])
    );
    assert_eq!(
        k.algorithm(),
        KeyAlgorithm::Hmac {
            hash: HashAlgorithm::Sha384,
            length: 1048
        }
    );
    let mac = need!(strict, "HMAC sign", c.sign(&SignAlgorithm::Hmac, &k, data));
    assert_eq!(mac, want);
    assert!(c.verify(&SignAlgorithm::Hmac, &k, &mac, data).unwrap());
    assert!(!c.verify(&SignAlgorithm::Hmac, &k, &mac, b"other").unwrap());
    assert!(
        !c.verify(&SignAlgorithm::Hmac, &k, &mac[..32], data)
            .unwrap()
    );
    // A key shorter than the digest (4 bytes): a token may refuse it
    // (SoftHSM wants at least 48 bytes for HMAC-SHA-384).
    let jefe = c
        .import_key(KeyFormat::Raw, b"Jefe", &HMAC_IMPORT, false, &[Sign])
        .unwrap();
    if let Some(tag) = ok(
        strict,
        "HMAC-SHA-384 with a 4-byte key",
        c.sign(&SignAlgorithm::Hmac, &jefe, b"what do ya want for nothing?"),
    ) {
        assert_eq!(
            tag,
            unhex(concat!(
                "af45d2e376484031617f78d2b58a6b1b9c7ef464f5a01b47",
                "e42ec3736322445e8e2240ca5e69e2c78b3239ecfab21649"
            ))
        );
    }

    let g = secret(c, strict, KeyAlgorithm::HMAC_SHA384, true, &[Sign, Verify]).unwrap();
    let raw = c.export_key(KeyFormat::Raw, &g).unwrap();
    assert_eq!(raw.len(), 128, "the 1024-bit SHA-384 block");
    let mac = c.sign(&SignAlgorithm::Hmac, &g, data).unwrap();
    let k2 = c
        .import_key(KeyFormat::Raw, &raw, &HMAC_IMPORT, false, &[Verify])
        .unwrap();
    assert!(c.verify(&SignAlgorithm::Hmac, &k2, &mac, data).unwrap());
}

fn aes_gcm<T: SubtleCrypto>(c: &T, strict: bool) {
    // The GCM paper's test case 14: 256-bit zero key and IV, 16 zero bytes.
    let k = need!(
        strict,
        "AES-GCM import",
        c.import_key(
            KeyFormat::Raw,
            &[0; 32],
            &ImportAlgorithm::AesGcm,
            false,
            &[Encrypt, Decrypt]
        )
    );
    assert_eq!(k.algorithm(), AES256GCM);
    let ct = need!(
        strict,
        "AES-GCM encrypt",
        c.encrypt(&gcm(&[0; 12]), &k, &[0; 16])
    );
    assert_eq!(
        ct,
        unhex("cea7403d4d606b6e074ec5d3baf39d18d0d1c8a799996bf0265b98b5d48ab919")
    );
    assert_eq!(c.decrypt(&gcm(&[0; 12]), &k, &ct).unwrap(), vec![0; 16]);

    let k = secret(c, strict, AES256GCM, false, &[Encrypt, Decrypt]).unwrap();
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

fn ecdh<T: SubtleCrypto>(c: &T, strict: bool) {
    // RFC 5903 8.2 (P-384): the shared x coordinate as an HMAC-SHA-384 key.
    let i = p384_pkcs8(concat!(
        "099F3C7034D4A2C699884D73A375A67F7624EF7C6B3C0F160647B67414DCE655",
        "E35B538041E649EE3FAEF896783AB194"
    ));
    let r = p384::SecretKey::from_slice(&unhex(concat!(
        "41CB0779B4BDB85D47846725FBEC3C9430FAB46CC8DC5060855CC9BDA0AA2942",
        "E0308312916B8ED2960E4BD55A7448FC"
    )))
    .unwrap();
    use p384::elliptic_curve::sec1::ToEncodedPoint as _;
    let gr = r.public_key().to_encoded_point(false);
    assert_eq!(
        &gr.as_bytes()[1..49],
        &unhex(concat!(
            "E558DBEF53EECDE3D3FCCFC1AEA08A89A987475D12FD950D83CFA41732BC509D",
            "0D1AC43A0336DEF96FDA41D0774A3571"
        ))[..]
    );
    let mine = need!(
        strict,
        "ECDH P-384 pkcs8 import",
        c.import_key(KeyFormat::Pkcs8, &i, &ECDH_IMPORT, false, &[DeriveKey])
    );
    let theirs = c
        .import_key(KeyFormat::Raw, gr.as_bytes(), &ECDH_IMPORT, true, &[])
        .unwrap();
    let z = need!(
        strict,
        "ECDH P-384 derive",
        c.derive_key(
            &DeriveAlgorithm::Ecdh(EcdhKeyDeriveParams { public: &theirs }),
            &mine,
            &KeyAlgorithm::Hmac {
                hash: HashAlgorithm::Sha384,
                length: 384
            },
            true,
            &[Sign],
        )
    );
    assert_eq!(
        *c.export_key(KeyFormat::Raw, &z).unwrap(),
        unhex(concat!(
            "11187331C279962D93D604243FD592CB9D0A926F422E47187521287E7156C5C4",
            "D603135569B9E9D09CF5D4A270F59746"
        ))
    );

    let Some(a) = pair(
        c,
        strict,
        KeyAlgorithm::ECDH_P384,
        false,
        &[DeriveKey, DeriveBits],
    ) else {
        return;
    };
    let b = pair(c, strict, KeyAlgorithm::ECDH_P384, false, &[DeriveKey]).unwrap();
    assert!(
        a.public_key.usages().is_empty(),
        "an ECDH public key has no usages"
    );
    assert_eq!(
        a.private_key.usages(),
        KeyUsages::of(&[DeriveKey, DeriveBits])
    );
    // The whole 384-bit secret, from each side.
    let full = KeyAlgorithm::Hmac {
        hash: HashAlgorithm::Sha384,
        length: 384,
    };
    let derive = |public: &CryptoKey<T::Handle>, private: &CryptoKey<T::Handle>, alg, u: &[_]| {
        c.derive_key(
            &DeriveAlgorithm::Ecdh(EcdhKeyDeriveParams { public }),
            private,
            alg,
            true,
            u,
        )
    };
    let ab = derive(&b.public_key, &a.private_key, &full, &[Sign]).unwrap();
    let ba = derive(&a.public_key, &b.private_key, &full, &[Sign]).unwrap();
    let secret_ab = c.export_key(KeyFormat::Raw, &ab).unwrap();
    assert_eq!(secret_ab.len(), 48);
    assert_eq!(
        *secret_ab,
        *c.export_key(KeyFormat::Raw, &ba).unwrap(),
        "both sides agree"
    );
    // An AES-256 key from the same agreement: its leftmost 256 bits.
    let k1 = derive(
        &b.public_key,
        &a.private_key,
        &AES256GCM,
        &[Encrypt, Decrypt],
    )
    .unwrap();
    let k2 = derive(
        &a.public_key,
        &b.private_key,
        &AES256GCM,
        &[Encrypt, Decrypt],
    )
    .unwrap();
    assert_eq!(*c.export_key(KeyFormat::Raw, &k1).unwrap(), secret_ab[..32]);
    let ct = c.encrypt(&gcm(&IV), &k1, b"hello").unwrap();
    assert_eq!(c.decrypt(&gcm(&IV), &k2, &ct).unwrap(), b"hello");
    let kw = derive(&b.public_key, &a.private_key, &AES256KW, &[WrapKey]).unwrap();
    assert_eq!(*c.export_key(KeyFormat::Raw, &kw).unwrap(), secret_ab[..32]);

    // The public key round-trips and still derives.
    let spki = c.export_key(KeyFormat::Spki, &b.public_key).unwrap();
    let b_pub = c
        .import_key(KeyFormat::Spki, &spki, &ECDH_IMPORT, true, &[])
        .unwrap();
    let again = derive(&b_pub, &a.private_key, &full, &[Sign]).unwrap();
    assert_eq!(*c.export_key(KeyFormat::Raw, &again).unwrap(), *secret_ab);
    // Too long for P-384.
    let e = derive(
        &b.public_key,
        &a.private_key,
        &KeyAlgorithm::Hmac {
            hash: HashAlgorithm::Sha384,
            length: 512,
        },
        &[Sign],
    );
    assert_eq!(name(e), "OperationError");
}

fn hkdf<T: SubtleCrypto>(c: &T, strict: bool) {
    // RFC 5869 test case 1's inputs with SHA-384 (`openssl kdf`, see the
    // module doc).
    let ikm = [0x0b; 22];
    let salt = unhex("000102030405060708090a0b0c");
    let info = unhex("f0f1f2f3f4f5f6f7f8f9");
    let okm = unhex(
        "9b5097a86038b805309076a44b3a9f38063e25b516dcbf369f394cfab43685f748b6457763e4f0204fc5",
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
    // SHA-256 is refused before the backend is asked.
    refused(
        c.derive_key(
            &DeriveAlgorithm::Hkdf(HkdfParams {
                hash: HashAlgorithm::Sha256,
                salt: &salt,
                info: &info,
            }),
            &base,
            &AES256GCM,
            true,
            &[Encrypt],
        ),
        "HKDF-SHA-256",
    );
    let params = HkdfParams {
        hash: HashAlgorithm::Sha384,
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
                hash: HashAlgorithm::Sha384,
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
    for alg in [KeyAlgorithm::ECDSA_P384, KeyAlgorithm::ECDH_P384] {
        let usages: &[_] = if alg == KeyAlgorithm::ECDSA_P384 {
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
        if alg == KeyAlgorithm::ECDSA_P384 {
            let sig = c.sign(&SIGN, &back, b"m").unwrap();
            assert!(c.verify(&SIGN, &p.public_key, &sig, b"m").unwrap());
        }
    }
    let k = secret(c, strict, AES256KW, true, &[WrapKey, UnwrapKey]).unwrap();
    let raw = c.export_key(KeyFormat::Raw, &k).unwrap();
    assert_eq!(raw.len(), 32);
    let back = c
        .import_key(
            KeyFormat::Raw,
            &raw,
            &ImportAlgorithm::AesKw,
            true,
            &[WrapKey],
        )
        .unwrap();
    assert_eq!(back.algorithm(), AES256KW);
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
        name(c.import_key(KeyFormat::Raw, &[4; 97], &ECDSA_IMPORT, true, &[Verify])),
        "DataError",
        "not on the curve"
    );
}

fn wrap_unwrap<T: SubtleCrypto>(c: &T, strict: bool) {
    // RFC 3394 4.6: a 256-bit key under a 256-bit KEK.
    let kek = need!(
        strict,
        "AES-KW import",
        c.import_key(
            KeyFormat::Raw,
            &unhex("000102030405060708090A0B0C0D0E0F101112131415161718191A1B1C1D1E1F"),
            &ImportAlgorithm::AesKw,
            false,
            &[WrapKey, UnwrapKey],
        )
    );
    let key = c
        .import_key(
            KeyFormat::Raw,
            &unhex("00112233445566778899AABBCCDDEEFF000102030405060708090A0B0C0D0E0F"),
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
        unhex("28C9F404C4B810F4CBCCB35CFB87F8263F5786E2D80ED326CBC7F0E71A99F43BFB988B9B7A02DD21")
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
    assert_eq!(back.algorithm().name(), "AES-GCM");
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
        AES256GCM,
        false,
        // encrypt/decrypt too: a token without native AES-GCM wrapping
        // wraps by export + C_Encrypt (see gcm_wrap_only_keys).
        &[Encrypt, Decrypt, WrapKey, UnwrapKey],
    )
    .unwrap();
    let p = pair(c, strict, KeyAlgorithm::ECDSA_P384, true, &[Sign, Verify]).unwrap();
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
    let sig = c.sign(&SIGN, &private, b"m").unwrap();
    assert!(c.verify(&SIGN, &p.public_key, &sig, b"m").unwrap());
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
    assert!(c.verify(&SIGN, &public, &sig, b"m").unwrap());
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

    // AES-KW of a PKCS#8 key works only when the encoding is a multiple
    // of 8 bytes; P-384's is not, an OperationError as in a browser.
    let kek = secret(c, strict, AES256KW, false, &[WrapKey, UnwrapKey]).unwrap();
    let r = c.wrap_key(
        KeyFormat::Pkcs8,
        &p.private_key,
        &kek,
        &WrapAlgorithm::AesKw,
    );
    println!(
        "INFO: AES-KW of a P-384 PKCS#8 key: {:?}",
        r.map(|w| w.len()).map_err(|e| e.to_string())
    );
}

fn refusals<T: SubtleCrypto>(c: &T, strict: bool) {
    let Some(k) = secret(c, strict, AES256GCM, false, &[Encrypt]) else {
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
    let kek = secret(c, strict, AES256KW, false, &[WrapKey]).unwrap();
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
        &[0; 40],
        &kek,
        &WrapAlgorithm::AesKw,
        &ImportAlgorithm::AesGcm,
        false,
        &[Encrypt],
    );
    assert_eq!(name(e), "InvalidAccessError", "no unwrapKey usage");
    let x = secret(c, strict, AES256GCM, true, &[Encrypt]).unwrap();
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

    let p = pair(c, strict, KeyAlgorithm::ECDSA_P384, false, &[Sign, Verify]).unwrap();
    assert_eq!(
        name(c.sign(&SIGN, &p.public_key, b"m")),
        "InvalidAccessError",
        "a public key signs"
    );
    assert_eq!(
        name(c.sign(&SignAlgorithm::Ed25519, &p.private_key, b"m")),
        "InvalidAccessError"
    );
    let sig = c.sign(&SIGN, &p.private_key, b"m").unwrap();
    assert_eq!(
        name(c.verify(&SIGN, &p.private_key, &sig, b"m")),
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
        &AES256GCM,
        false,
        &[Encrypt],
    );
    assert_eq!(name(e), "InvalidAccessError", "ECDH with an ECDSA key");

    let g = |alg: KeyAlgorithm, u: &[mw_key::KeyUsage]| c.generate_key(&alg, false, u).map(|_| ());
    assert_eq!(name(g(KeyAlgorithm::ECDSA_P384, &[Encrypt])), "SyntaxError");
    assert_eq!(
        name(g(KeyAlgorithm::ECDSA_P384, &[Verify])),
        "SyntaxError",
        "no private usage"
    );
    assert_eq!(name(g(AES256GCM, &[])), "SyntaxError");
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
    match c.generate_key(&AES256GCM, false, &[WrapKey, UnwrapKey]) {
        Ok(k) => {
            let k = k.into_key().unwrap();
            assert_eq!(k.usages(), KeyUsages::of(&[WrapKey, UnwrapKey]));
            assert_eq!(name(c.encrypt(&gcm(&IV), &k, b"x")), "InvalidAccessError");
            let data = secret(c, strict, AES256KW, true, &[WrapKey]).unwrap();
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
        let r = c.import_key(KeyFormat::Raw, &[1; 32], &ImportAlgorithm::AesGcm, false, u);
        if strict {
            r.unwrap();
        } else if let Err(e) = r {
            assert_eq!(e.name(), "NotSupportedError", "{u:?}: {e}");
            assert!(!e.message().contains(DEPRECATED), "{e}");
        }
    }
}

/// An import: what, format, data, algorithm, usages.
type ImportCase<'a> = (
    &'a str,
    KeyFormat,
    &'a [u8],
    ImportAlgorithm,
    &'a [mw_key::KeyUsage],
);

/// Nothing deprecated is generated, imported (any format), derived or
/// unwrapped, on any backend, whatever the key data.
fn deprecated_refused<T: SubtleCrypto>(c: &T, _strict: bool) {
    for (alg, usages) in [
        (KeyAlgorithm::ECDSA_P256, &[Sign, Verify][..]),
        (KeyAlgorithm::ECDH_P256, &[DeriveKey]),
        (KeyAlgorithm::Ed25519, &[Sign, Verify]),
        (KeyAlgorithm::AesGcm { length: 128 }, &[Encrypt, Decrypt]),
        (KeyAlgorithm::AesKw { length: 128 }, &[WrapKey, UnwrapKey]),
        (KeyAlgorithm::HMAC_SHA256, &[Sign, Verify]),
    ] {
        let r = c.generate_key(&alg, true, usages);
        let e = r.expect_err("generated a deprecated key");
        assert_eq!(e.name(), "NotSupportedError", "{alg}: {e}");
        assert!(e.message().contains(DEPRECATED), "{alg}: {e}");
        assert!(e.message().contains(alg.name()), "names the algorithm: {e}");
    }
    // Imports, in every format, of valid key data.
    use p256::pkcs8::{EncodePrivateKey as _, EncodePublicKey as _};
    let p256_key = p256::SecretKey::from_slice(&[0x11; 32]).unwrap();
    let p256_pkcs8 = p256_key.to_pkcs8_der().unwrap().as_bytes().to_vec();
    let p256_spki = p256_key
        .public_key()
        .to_public_key_der()
        .unwrap()
        .as_bytes()
        .to_vec();
    let p256_raw = {
        use p256::elliptic_curve::sec1::ToEncodedPoint as _;
        p256_key
            .public_key()
            .to_encoded_point(false)
            .as_bytes()
            .to_vec()
    };
    let ed = ed25519_dalek::SigningKey::from_bytes(&[0x21; 32]);
    let ed_pkcs8 = {
        use ed25519_dalek::pkcs8::EncodePrivateKey as _;
        ed.to_pkcs8_der().unwrap().as_bytes().to_vec()
    };
    let ed_spki = {
        use ed25519_dalek::pkcs8::EncodePublicKey as _;
        ed.verifying_key()
            .to_public_key_der()
            .unwrap()
            .as_bytes()
            .to_vec()
    };
    let ed_raw = ed.verifying_key().as_bytes().to_vec();
    let p256_ecdsa = ImportAlgorithm::Ecdsa { named_curve: P256 };
    let p256_ecdh = ImportAlgorithm::Ecdh { named_curve: P256 };
    let hmac256 = ImportAlgorithm::Hmac {
        hash: HashAlgorithm::Sha256,
        length: None,
    };
    let cases: [ImportCase<'_>; 11] = [
        (
            "ECDSA P-256 raw",
            KeyFormat::Raw,
            &p256_raw,
            p256_ecdsa,
            &[Verify],
        ),
        (
            "ECDSA P-256 spki",
            KeyFormat::Spki,
            &p256_spki,
            p256_ecdsa,
            &[Verify],
        ),
        (
            "ECDSA P-256 pkcs8",
            KeyFormat::Pkcs8,
            &p256_pkcs8,
            p256_ecdsa,
            &[Sign],
        ),
        ("ECDH P-256 raw", KeyFormat::Raw, &p256_raw, p256_ecdh, &[]),
        (
            "ECDH P-256 spki",
            KeyFormat::Spki,
            &p256_spki,
            p256_ecdh,
            &[],
        ),
        (
            "ECDH P-256 pkcs8",
            KeyFormat::Pkcs8,
            &p256_pkcs8,
            p256_ecdh,
            &[DeriveKey],
        ),
        (
            "Ed25519 raw",
            KeyFormat::Raw,
            &ed_raw,
            ImportAlgorithm::Ed25519,
            &[Verify],
        ),
        (
            "Ed25519 spki",
            KeyFormat::Spki,
            &ed_spki,
            ImportAlgorithm::Ed25519,
            &[Verify],
        ),
        (
            "Ed25519 pkcs8",
            KeyFormat::Pkcs8,
            &ed_pkcs8,
            ImportAlgorithm::Ed25519,
            &[Sign],
        ),
        (
            "AES-128-GCM",
            KeyFormat::Raw,
            &[1; 16],
            ImportAlgorithm::AesGcm,
            &[Encrypt],
        ),
        (
            "AES-128-KW",
            KeyFormat::Raw,
            &[1; 16],
            ImportAlgorithm::AesKw,
            &[WrapKey],
        ),
    ];
    for (what, format, data, alg, usages) in cases {
        refused(c.import_key(format, data, &alg, true, usages), what);
    }
    refused(
        c.import_key(KeyFormat::Raw, &[1; 64], &hmac256, false, &[Sign]),
        "HMAC SHA-256",
    );

    // Derived keys: from ECDH P-384 into AES-128 or HMAC-SHA-256.
    let a = c
        .generate_key(&KeyAlgorithm::ECDH_P384, false, &[DeriveKey])
        .unwrap()
        .into_pair()
        .unwrap();
    for (alg, usages) in [
        (KeyAlgorithm::AesGcm { length: 128 }, &[Encrypt][..]),
        (KeyAlgorithm::AesKw { length: 128 }, &[WrapKey]),
        (KeyAlgorithm::HMAC_SHA256, &[Sign]),
    ] {
        refused(
            c.derive_key(
                &DeriveAlgorithm::Ecdh(EcdhKeyDeriveParams {
                    public: &a.public_key,
                }),
                &a.private_key,
                &alg,
                true,
                usages,
            ),
            &format!("derive {alg}"),
        );
    }

    // Unwrapped keys: AES-128 (RFC 3394 4.3: a 128-bit key under the
    // 256-bit KEK), HMAC-SHA-256 and P-256 under a CNSA 1.0 KEK.
    let kek = c
        .import_key(
            KeyFormat::Raw,
            &unhex("000102030405060708090A0B0C0D0E0F101112131415161718191A1B1C1D1E1F"),
            &ImportAlgorithm::AesKw,
            false,
            &[WrapKey, UnwrapKey],
        )
        .unwrap();
    let w128 = unhex("64E8C3F9CE0F5BA263E9777905818A2A93C8191E7D6E8AE7");
    for alg in [ImportAlgorithm::AesGcm, ImportAlgorithm::AesKw] {
        refused(
            c.unwrap_key(
                KeyFormat::Raw,
                &w128,
                &kek,
                &WrapAlgorithm::AesKw,
                &alg,
                true,
                &[if alg == ImportAlgorithm::AesGcm {
                    Decrypt
                } else {
                    UnwrapKey
                }],
            ),
            &format!("unwrap to {} 128", alg.name()),
        );
    }
    refused(
        c.unwrap_key(
            KeyFormat::Raw,
            &w128,
            &kek,
            &WrapAlgorithm::AesKw,
            &hmac256,
            false,
            &[Sign],
        ),
        "unwrap to HMAC SHA-256",
    );
    refused(
        c.unwrap_key(
            KeyFormat::Pkcs8,
            &[0; 152],
            &kek,
            &WrapAlgorithm::AesKw,
            &p256_ecdsa,
            false,
            &[Sign],
        ),
        "unwrap to ECDSA P-256",
    );
}

/// Keys of deprecated algorithms that already exist (made below the
/// policy, as a token made before the floor holds them) may verify,
/// decrypt and unwrap (into CNSA 1.0 keys), and export only a public key.
fn deprecated_existing<B: mw_key::Backend>(c: &B, strict: bool) {
    existing(c, strict, &|format, data, alg, extractable, usages| {
        import_deprecated_key(c, format, data, alg, extractable, usages)
    });
}

/// Makes an existing (deprecated) key: `import_deprecated_key` on the
/// backend under test.
type Make<'a, H> = dyn Fn(KeyFormat, &[u8], &ImportAlgorithm, bool, &[mw_key::KeyUsage]) -> Result<CryptoKey<H>>
    + 'a;

fn existing<T: SubtleCrypto>(c: &T, strict: bool, make: &Make<'_, T::Handle>) {
    let old = |format, data: &[u8], alg: &ImportAlgorithm, extractable, usages: &[_]| {
        ok(
            strict,
            &format!("an existing {} key", alg.name()),
            make(format, data, alg, extractable, usages),
        )
    };
    let kek = c
        .generate_key(&AES256KW, false, &[WrapKey, UnwrapKey])
        .unwrap()
        .into_key()
        .unwrap();

    // ECDSA P-256: a signature made before the floor still verifies.
    use p256::pkcs8::EncodePrivateKey as _;
    let sk = p256::SecretKey::from_slice(&[0x11; 32]).unwrap();
    let msg = b"signed before the CNSA 1.0 floor";
    let sig = {
        use p256::ecdsa::signature::Signer as _;
        let s: p256::ecdsa::Signature = p256::ecdsa::SigningKey::from(&sk).sign(msg);
        s.to_bytes().to_vec()
    };
    let p256_ecdsa = ImportAlgorithm::Ecdsa { named_curve: P256 };
    let raw = {
        use p256::elliptic_curve::sec1::ToEncodedPoint as _;
        sk.public_key().to_encoded_point(false).as_bytes().to_vec()
    };
    let Some(public) = old(KeyFormat::Raw, &raw, &p256_ecdsa, true, &[Verify]) else {
        return;
    };
    assert_eq!(public.algorithm(), KeyAlgorithm::ECDSA_P256);
    let sha256 = SignAlgorithm::ECDSA_SHA256;
    assert!(c.verify(&sha256, &public, &sig, msg).unwrap(), "verify");
    assert!(!c.verify(&sha256, &public, &sig, b"other").unwrap());
    assert_eq!(
        *c.export_key(KeyFormat::Raw, &public).unwrap(),
        raw,
        "a deprecated public key exports"
    );
    c.export_key(KeyFormat::Spki, &public).unwrap();
    refused(
        c.wrap_key(KeyFormat::Spki, &public, &kek, &WrapAlgorithm::AesKw),
        "wrap a deprecated public key",
    );
    let der = sk.to_pkcs8_der().unwrap();
    if let Some(private) = old(KeyFormat::Pkcs8, der.as_bytes(), &p256_ecdsa, true, &[Sign]) {
        refused(c.sign(&sha256, &private, msg), "sign with ECDSA P-256");
        refused(
            c.export_key(KeyFormat::Pkcs8, &private),
            "export a deprecated private key",
        );
        refused(
            c.wrap_key(KeyFormat::Pkcs8, &private, &kek, &WrapAlgorithm::AesKw),
            "wrap a deprecated private key",
        );
    }

    // Ed25519: verify only.
    let ed = ed25519_dalek::SigningKey::from_bytes(&[0x21; 32]);
    let ed_sig = {
        use ed25519_dalek::Signer as _;
        ed.sign(msg).to_bytes().to_vec()
    };
    if let Some(edp) = old(
        KeyFormat::Raw,
        ed.verifying_key().as_bytes(),
        &ImportAlgorithm::Ed25519,
        true,
        &[Verify],
    ) {
        assert!(
            c.verify(&SignAlgorithm::Ed25519, &edp, &ed_sig, msg)
                .unwrap()
        );
    }
    let ed_der = {
        use ed25519_dalek::pkcs8::EncodePrivateKey as _;
        ed.to_pkcs8_der().unwrap()
    };
    if let Some(eds) = old(
        KeyFormat::Pkcs8,
        ed_der.as_bytes(),
        &ImportAlgorithm::Ed25519,
        false,
        &[Sign],
    ) {
        refused(
            c.sign(&SignAlgorithm::Ed25519, &eds, msg),
            "sign with Ed25519",
        );
    }

    // ECDH P-256: no derivation; its public key exports.
    let p256_ecdh = ImportAlgorithm::Ecdh { named_curve: P256 };
    if let (Some(e_priv), Some(e_pub)) = (
        old(
            KeyFormat::Pkcs8,
            der.as_bytes(),
            &p256_ecdh,
            false,
            &[DeriveKey],
        ),
        old(KeyFormat::Raw, &raw, &p256_ecdh, true, &[]),
    ) {
        refused(
            c.derive_key(
                &DeriveAlgorithm::Ecdh(EcdhKeyDeriveParams { public: &e_pub }),
                &e_priv,
                &AES256GCM,
                true,
                &[Encrypt],
            ),
            "derive with ECDH P-256",
        );
        assert_eq!(*c.export_key(KeyFormat::Raw, &e_pub).unwrap(), raw);
    }

    // HMAC-SHA-256: RFC 4231 test case 6 verifies; no new tags.
    let hmac256 = ImportAlgorithm::Hmac {
        hash: HashAlgorithm::Sha256,
        length: None,
    };
    let data = b"Test Using Larger Than Block-Size Key - Hash Key First";
    let tag = unhex("60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54");
    if let Some(h) = old(
        KeyFormat::Raw,
        &[0xaa; 131],
        &hmac256,
        true,
        &[Sign, Verify],
    ) {
        assert!(c.verify(&SignAlgorithm::Hmac, &h, &tag, data).unwrap());
        assert!(!c.verify(&SignAlgorithm::Hmac, &h, &tag, b"x").unwrap());
        refused(
            c.sign(&SignAlgorithm::Hmac, &h, data),
            "sign with HMAC SHA-256",
        );
        refused(c.export_key(KeyFormat::Raw, &h), "export HMAC SHA-256");
    }

    // AES-128-GCM: the GCM paper's test case 2 decrypts; an AES-256 key
    // wrapped under it unwraps; nothing is encrypted or wrapped with it.
    let gcm_usages = [Encrypt, Decrypt, WrapKey, UnwrapKey];
    if let Some(g) = old(
        KeyFormat::Raw,
        &[0; 16],
        &ImportAlgorithm::AesGcm,
        true,
        &gcm_usages,
    ) {
        assert_eq!(g.algorithm(), KeyAlgorithm::AesGcm { length: 128 });
        let ct = unhex("0388dace60b6a392f328c2b971b2fe78ab6e47d42cec13bdf53a67b21257bddf");
        assert_eq!(c.decrypt(&gcm(&[0; 12]), &g, &ct).unwrap(), vec![0; 16]);
        refused(c.encrypt(&gcm(&IV), &g, b"x"), "encrypt with AES-128");
        refused(c.export_key(KeyFormat::Raw, &g), "export AES-128");
        let wa = WrapAlgorithm::AesGcm(AesGcmParams::new(&IV));
        // [0x5c; 32] under the zero key and IV [7; 12] (Python
        // `cryptography`'s AESGCM).
        let w = unhex(concat!(
            "fa04b6b04e992bcb3a742f386dc702b292594d89d6a726c8cff10fdf9954a30d",
            "f2ecb86081254299b722a84072cc76a0"
        ));
        let k = c
            .unwrap_key(
                KeyFormat::Raw,
                &w,
                &g,
                &wa,
                &ImportAlgorithm::AesGcm,
                true,
                &[Encrypt, Decrypt],
            )
            .unwrap();
        assert_eq!(k.algorithm(), AES256GCM);
        assert_eq!(*c.export_key(KeyFormat::Raw, &k).unwrap(), vec![0x5c; 32]);
        refused(
            c.wrap_key(KeyFormat::Raw, &k, &g, &wa),
            "wrap with AES-128-GCM",
        );
        refused(
            c.wrap_key(KeyFormat::Raw, &g, &kek, &WrapAlgorithm::AesKw),
            "wrap an AES-128 key",
        );
        // An AES-128 key never comes out, even under an existing key.
        let w128 = c.encrypt(&gcm(&IV), &k, &[3; 16]).unwrap();
        refused(
            c.unwrap_key(
                KeyFormat::Raw,
                &w128,
                &g,
                &wa,
                &ImportAlgorithm::AesGcm,
                true,
                &[Decrypt],
            ),
            "unwrap to AES-128",
        );
    }

    // AES-128-KW: unwraps an AES-256 key; wraps nothing.
    if let Some(kw) = old(
        KeyFormat::Raw,
        &unhex("000102030405060708090A0B0C0D0E0F"),
        &ImportAlgorithm::AesKw,
        false,
        &[WrapKey, UnwrapKey],
    ) {
        // [0x5c; 32] under that KEK (Python `cryptography`'s
        // aes_key_wrap).
        let w = unhex(concat!(
            "3ee3c899618dae0ec94c44af819e32d936f4144215b43c0c",
            "bd00a5c36a2681ce45c438286c07952a"
        ));
        let k = need!(
            strict,
            "unwrap with AES-128-KW",
            c.unwrap_key(
                KeyFormat::Raw,
                &w,
                &kw,
                &WrapAlgorithm::AesKw,
                &ImportAlgorithm::AesGcm,
                true,
                &[Encrypt],
            )
        );
        assert_eq!(*c.export_key(KeyFormat::Raw, &k).unwrap(), vec![0x5c; 32]);
        refused(
            c.wrap_key(KeyFormat::Raw, &k, &kw, &WrapAlgorithm::AesKw),
            "wrap with AES-128-KW",
        );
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
    defaults,
    gcm_wrap_only_keys,
    ecdsa,
    hmac,
    aes_gcm,
    ecdh,
    hkdf,
    import_export,
    wrap_unwrap,
    refusals,
    deprecated_refused,
    deprecated_existing,
);

// ---- the two backends against each other ----

fn interop(soft: &SoftCrypto, hsm: &Pkcs11Crypto) {
    let msg = b"signed in one, verified in the other";
    // ECDSA P-384: the token signs, software verifies; and back.
    let t = hsm
        .generate_key(&KeyAlgorithm::ECDSA_P384, false, &[Sign, Verify])
        .unwrap()
        .into_pair()
        .unwrap();
    let s = soft
        .generate_key(&KeyAlgorithm::ECDSA_P384, false, &[Sign, Verify])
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
            &SIGN,
            &t_pub,
            &hsm.sign(&SIGN, &t.private_key, msg).unwrap(),
            msg
        )
        .unwrap()
    );
    assert!(
        hsm.verify(
            &SIGN,
            &s_pub,
            &soft.sign(&SIGN, &s.private_key, msg).unwrap(),
            msg
        )
        .unwrap()
    );
    assert!(
        !hsm.verify(
            &SIGN,
            &s_pub,
            &soft.sign(&SIGN, &s.private_key, b"x").unwrap(),
            msg
        )
        .unwrap()
    );

    // ECDH P-384: each side derives with its private key and the other's
    // public key; the keys agree and decrypt each other's messages.
    let ta = hsm
        .generate_key(&KeyAlgorithm::ECDH_P384, false, &[DeriveKey])
        .unwrap()
        .into_pair()
        .unwrap();
    let sb = soft
        .generate_key(&KeyAlgorithm::ECDH_P384, false, &[DeriveKey])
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
    let kt = hsm
        .derive_key(
            &DeriveAlgorithm::Ecdh(EcdhKeyDeriveParams { public: &sb_in_t }),
            &ta.private_key,
            &AES256GCM,
            true,
            &[Encrypt, Decrypt],
        )
        .unwrap();
    let ks = soft
        .derive_key(
            &DeriveAlgorithm::Ecdh(EcdhKeyDeriveParams { public: &ta_in_s }),
            &sb.private_key,
            &AES256GCM,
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
        .generate_key(&AES256KW, true, &[WrapKey, UnwrapKey])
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
        .generate_key(&AES256GCM, true, &[Encrypt, Decrypt])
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

    // A software ECDSA P-384 key wrapped with AES-GCM, unwrapped into the
    // token (not extractable there), signs what software verifies.
    let gk_s = soft
        .generate_key(&AES256GCM, true, &[WrapKey, UnwrapKey])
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
        .generate_key(&KeyAlgorithm::ECDSA_P384, true, &[Sign, Verify])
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
    let sig = hsm.sign(&SIGN, &in_t, msg).unwrap();
    assert!(soft.verify(&SIGN, &e.public_key, &sig, msg).unwrap());

    // HMAC-SHA-384: one key, the same output.
    let hk = [0x5a; 48];
    let hs = soft
        .import_key(KeyFormat::Raw, &hk, &HMAC_IMPORT, false, &[Sign])
        .unwrap();
    let ht = hsm
        .import_key(KeyFormat::Raw, &hk, &HMAC_IMPORT, false, &[Sign])
        .unwrap();
    assert_eq!(
        soft.sign(&SignAlgorithm::Hmac, &hs, msg).unwrap(),
        hsm.sign(&SignAlgorithm::Hmac, &ht, msg).unwrap()
    );

    // A deprecated token key's signature (P-256, made before the floor)
    // verifies in software from its exported public key.
    let sk = p256::SecretKey::from_slice(&[0x12; 32]).unwrap();
    use p256::pkcs8::EncodePrivateKey as _;
    let p256_ecdsa = ImportAlgorithm::Ecdsa { named_curve: P256 };
    let old_t = import_deprecated_key(
        hsm,
        KeyFormat::Pkcs8,
        sk.to_pkcs8_der().unwrap().as_bytes(),
        &p256_ecdsa,
        false,
        &[Sign],
    )
    .unwrap();
    refused(
        hsm.sign(&SignAlgorithm::ECDSA_SHA256, &old_t, msg),
        "the token signs with P-256",
    );
    let old_pub = import_deprecated_key(
        soft,
        KeyFormat::Spki,
        &{
            use p256::pkcs8::EncodePublicKey as _;
            sk.public_key()
                .to_public_key_der()
                .unwrap()
                .as_bytes()
                .to_vec()
        },
        &p256_ecdsa,
        true,
        &[Verify],
    )
    .unwrap();
    let old_sig = {
        use p256::ecdsa::signature::Signer as _;
        let s: p256::ecdsa::Signature = p256::ecdsa::SigningKey::from(&sk).sign(msg);
        s.to_bytes().to_vec()
    };
    assert!(
        soft.verify(&SignAlgorithm::ECDSA_SHA256, &old_pub, &old_sig, msg)
            .unwrap()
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
        .generate_key(&KeyAlgorithm::ECDSA_P384, false, &[Sign, Verify])
        .unwrap()
        .into_pair()
        .unwrap();
    assert_eq!(p.private_key.label(), Some("mw-key-sign"));
    let again = signer
        .generate_key(&KeyAlgorithm::ECDSA_P384, false, &[Sign])
        .unwrap_err();
    assert!(again.message().contains("already"), "{again}");
    let kek = t.with_label("mw-key-kek");
    kek.generate_key(&AES256KW, false, &[WrapKey, UnwrapKey])
        .unwrap();
    let ecdh = t.with_label("mw-key-ecdh");
    ecdh.generate_key(&KeyAlgorithm::ECDH_P384, false, &[DeriveKey])
        .unwrap();
    let mac = t.with_label("mw-key-mac");
    mac.generate_key(&KeyAlgorithm::HMAC_SHA384, false, &[Sign, Verify])
        .unwrap();
    let ses = t
        .generate_key(&AES256GCM, false, &[Encrypt])
        .unwrap()
        .into_key()
        .unwrap();
    assert_eq!(ses.label(), None, "an unlabelled key is a session object");

    // A new session (as the CLI opens one per run) finds the token objects.
    let t2 = token_again();
    let found = t2.find("mw-key-sign").unwrap().into_pair().expect("a pair");
    assert_eq!(found.private_key.algorithm(), KeyAlgorithm::ECDSA_P384);
    assert_eq!(found.private_key.usages(), KeyUsages::of(&[Sign]));
    assert_eq!(found.public_key.usages(), KeyUsages::of(&[Verify]));
    assert!(!found.private_key.extractable());
    let sig = t2.sign(&SIGN, &found.private_key, b"m").unwrap();
    assert!(t.verify(&SIGN, &p.public_key, &sig, b"m").unwrap());
    let k = t2.find("mw-key-kek").unwrap().into_key().unwrap();
    assert_eq!(k.algorithm(), AES256KW);
    assert_eq!(k.usages(), KeyUsages::of(&[WrapKey, UnwrapKey]));
    let e = t2.find("mw-key-ecdh").unwrap().into_pair().unwrap();
    assert_eq!(e.private_key.algorithm(), KeyAlgorithm::ECDH_P384);
    assert!(e.public_key.usages().is_empty());
    assert_eq!(
        e.private_key.usages(),
        KeyUsages::of(&[DeriveKey]),
        "read back with the usages it was made with, no more"
    );
    let m = t2.find("mw-key-mac").unwrap().into_key().unwrap();
    assert_eq!(m.algorithm(), KeyAlgorithm::HMAC_SHA384);
    assert_eq!(t2.sign(&SignAlgorithm::Hmac, &m, b"m").unwrap().len(), 48);
    assert_eq!(t2.find("nope").unwrap_err().name(), "NotFoundError");

    // No usage escalation through the token's flags: a wrap-only AES-GCM
    // key is refused where wrapping would need CKA_ENCRYPT, or else reads
    // back without encrypt/decrypt; a key with encrypt and wrapKey reads
    // back with exactly those.
    match t
        .with_label("mw-key-gcm-wrap")
        .generate_key(&AES256GCM, false, &[WrapKey, UnwrapKey])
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
        .generate_key(&AES256GCM, false, &[Encrypt, WrapKey])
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
    for l in ["mw-key-sign", "mw-key-kek", "mw-key-ecdh", "mw-key-mac"] {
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
            &[3; 32],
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
            &[4; 32],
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

/// Token keys of deprecated algorithms made before the floor (here below
/// the policy, by `test_support`), found by label in a new session, read
/// back as what they are, and do only what an existing key may; listing
/// and deleting them is unaffected.
#[test]
fn softhsm_deprecated_found_by_label() {
    in_softhsm("softhsm_deprecated_found_by_label_child");
}

#[test]
#[ignore = "run by softhsm_deprecated_found_by_label with SOFTHSM2_CONF set"]
fn softhsm_deprecated_found_by_label_child() {
    let t = token();
    use p256::pkcs8::EncodePrivateKey as _;
    let sk = p256::SecretKey::from_slice(&[0x13; 32]).unwrap();
    let p256_ecdsa = ImportAlgorithm::Ecdsa { named_curve: P256 };
    let old = t.with_label("old-p256");
    import_deprecated_key(
        &old,
        KeyFormat::Pkcs8,
        sk.to_pkcs8_der().unwrap().as_bytes(),
        &p256_ecdsa,
        false,
        &[Sign],
    )
    .unwrap();
    let raw = {
        use p256::elliptic_curve::sec1::ToEncodedPoint as _;
        sk.public_key().to_encoded_point(false).as_bytes().to_vec()
    };
    // The public half under the same label: a pair made before.
    let old_pub = t.with_label("old-p256-pub");
    import_deprecated_key(&old_pub, KeyFormat::Raw, &raw, &p256_ecdsa, true, &[Verify]).unwrap();
    let hmac256 = ImportAlgorithm::Hmac {
        hash: HashAlgorithm::Sha256,
        length: None,
    };
    import_deprecated_key(
        &t.with_label("old-hmac"),
        KeyFormat::Raw,
        &[0xaa; 131],
        &hmac256,
        false,
        &[Sign, Verify],
    )
    .unwrap();
    import_deprecated_key(
        &t.with_label("old-gcm"),
        KeyFormat::Raw,
        &[0; 16],
        &ImportAlgorithm::AesGcm,
        false,
        &[Encrypt, Decrypt],
    )
    .unwrap();

    let t2 = token_again();
    let private = t2.find("old-p256").unwrap().into_key().unwrap();
    assert_eq!(private.algorithm(), KeyAlgorithm::ECDSA_P256);
    refused(
        t2.sign(&SignAlgorithm::ECDSA_SHA256, &private, b"m"),
        "sign with a found P-256 key",
    );
    let public = t2.find("old-p256-pub").unwrap().into_key().unwrap();
    assert_eq!(public.algorithm(), KeyAlgorithm::ECDSA_P256);
    let sig = {
        use p256::ecdsa::signature::Signer as _;
        let s: p256::ecdsa::Signature = p256::ecdsa::SigningKey::from(&sk).sign(b"m");
        s.to_bytes().to_vec()
    };
    assert!(
        t2.verify(&SignAlgorithm::ECDSA_SHA256, &public, &sig, b"m")
            .unwrap()
    );
    assert_eq!(*t2.export_key(KeyFormat::Raw, &public).unwrap(), raw);

    let h = t2.find("old-hmac").unwrap().into_key().unwrap();
    assert_eq!(
        h.algorithm(),
        KeyAlgorithm::Hmac {
            hash: HashAlgorithm::Sha256,
            length: 1048
        },
        "read back as HMAC SHA-256 (CKA_ALLOWED_MECHANISMS)"
    );
    let tag = unhex("60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54");
    assert!(
        t2.verify(
            &SignAlgorithm::Hmac,
            &h,
            &tag,
            b"Test Using Larger Than Block-Size Key - Hash Key First"
        )
        .unwrap()
    );
    refused(
        t2.sign(&SignAlgorithm::Hmac, &h, b"m"),
        "sign with old HMAC",
    );

    let g = t2.find("old-gcm").unwrap().into_key().unwrap();
    assert_eq!(g.algorithm(), KeyAlgorithm::AesGcm { length: 128 });
    let ct = unhex("0388dace60b6a392f328c2b971b2fe78ab6e47d42cec13bdf53a67b21257bddf");
    assert_eq!(t2.decrypt(&gcm(&[0; 12]), &g, &ct).unwrap(), vec![0; 16]);
    refused(t2.encrypt(&gcm(&IV), &g, b"x"), "encrypt with old AES-128");

    // Listing and deleting are unaffected.
    let n = t2
        .list()
        .unwrap()
        .into_iter()
        .filter(|l| matches!(l, Listed::Key(k) if k.label().is_some_and(|l| l.starts_with("old-"))))
        .count();
    assert_eq!(n, 4);
    for l in ["old-p256", "old-p256-pub", "old-hmac", "old-gcm"] {
        assert_eq!(t2.delete(l).unwrap(), 1, "{l}");
    }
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
