//! The signature contract the browser deploy path rests on, asserted
//! against middleware's own verifier rather than inferred from its docs.
//!
//! M8 signs a payload commit with a non-extractable WebCrypto P-256 key
//! held in the page. The claim that needs no middleware protocol change
//! is: **ECDSA P-256 over the 54-byte commit message, signature as raw
//! `r ‖ s`, verifies against a 33-byte compressed SEC1 key pinned on the
//! node.** A browser cannot be run here, but the two halves that matter
//! can: the message these tests sign is the one
//! `middleware::loader::trust::signed_message` builds over a *real*
//! patched image's length and digest, and the verifier is
//! `middleware::loader::trust::verify_signature` — the function the node
//! runs. WebCrypto's `subtle.sign({name:"ECDSA",hash:"SHA-256"}, ..)`
//! returns exactly the raw `r ‖ s` produced here, which is why no
//! DER unwrapping appears on either side.
//!
//! The browser end of the same contract — that a key generated with
//! `extractable = false` signs this message and the node accepts it — is
//! proven in middleware's own vitest suite against its in-memory device
//! (`web/test/`), because that is where the code is.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use aluda_payload_image::{PARAM_BLOCK_LEN, TEMPLATE_PARAMS, image_sha256, param_block, patch};
use aluda_robot_core::CtrlParams;
use middleware::loader::trust::{
    MESSAGE_LEN, PublicKey, Signature, Version, signed_message, verify_signature,
};
use p256::ecdsa::signature::Signer as _;
use p256::ecdsa::{Signature as P256Signature, SigningKey};

/// A stand-in template image: the sentinel parameter block inside filler.
///
/// A *compiled* template is not needed here — this test is about the
/// signature over an image's length and digest, not about the image's
/// behaviour. That the real compiled template patches to the same bytes a
/// compiler produces is `template_patching_equals_a_baked_build` in
/// `aluda-codegen-wasm`, and that it runs the patched parameters is
/// `patched_image_runs_the_patched_parameters` beside it.
fn stand_in_template() -> Vec<u8> {
    let mut v = vec![0x5Au8; 1000];
    v.extend_from_slice(&param_block(&TEMPLATE_PARAMS));
    v.extend_from_slice(&[0xA5u8; 500]);
    v
}

/// A deterministic P-256 key. TEST KEY ONLY — the scalar is fixed, as
/// middleware's own golden vector does it.
fn test_key() -> SigningKey {
    SigningKey::from_bytes(&[0x20u8; 32].into()).unwrap()
}

/// The 33-byte compressed SEC1 form a node pins.
fn pinned(key: &SigningKey) -> PublicKey {
    let point = key.verifying_key().to_encoded_point(true);
    let bytes: [u8; 33] = point.as_bytes().try_into().unwrap();
    assert!(
        bytes[0] == 0x02 || bytes[0] == 0x03,
        "a compressed SEC1 point starts 02 or 03, got {:#04x}",
        bytes[0]
    );
    PublicKey::P256(bytes)
}

/// AL-WEB-04. The commit message over an image this repository actually
/// produces, signed P-256 and verified by middleware's pinned-key path.
#[test]
fn p256_commit_signature_verifies() {
    let image = patch(&stand_in_template(), &CtrlParams::DEFAULT).unwrap();
    let digest = image_sha256(&image);
    let version = Version(1_761_500_000);

    let message = signed_message(image.len() as u32, version, &digest);
    assert_eq!(message.len(), MESSAGE_LEN);
    assert_eq!(MESSAGE_LEN, 54);
    assert_eq!(&message[..14], b"mw-payload-v1\0");
    assert_eq!(&message[14..18], &(image.len() as u32).to_le_bytes());
    assert_eq!(&message[18..22], &version.0.to_le_bytes());
    assert_eq!(&message[22..], &digest);

    let key = test_key();
    let sig: P256Signature = key.sign(&message);
    // Raw `r ‖ s`, 64 bytes: what WebCrypto's ECDSA sign returns, and
    // what the wire carries. No DER anywhere.
    let raw: [u8; 64] = sig.to_bytes().into();
    assert_eq!(raw.len(), 64);

    assert!(
        verify_signature(&pinned(&key), &message, &Signature(raw)),
        "middleware must accept a P-256 signature over the 54-byte commit"
    );
}

/// The same signature must not verify for a different image, a different
/// version, or a different key — otherwise the test above would pass for
/// a verifier that accepts anything.
#[test]
fn a_commit_signature_is_bound_to_its_image_version_and_key() {
    let template = stand_in_template();
    let image = patch(&template, &CtrlParams::DEFAULT).unwrap();
    let other = patch(
        &template,
        &CtrlParams {
            wmax: 4.0,
            ..CtrlParams::DEFAULT
        },
    )
    .unwrap();
    assert_eq!(image.len(), other.len(), "only the block differs");
    assert_ne!(image_sha256(&image), image_sha256(&other));

    let key = test_key();
    let version = Version(7);
    let message = signed_message(image.len() as u32, version, &image_sha256(&image));
    let sig: P256Signature = key.sign(&message);
    let raw = Signature(sig.to_bytes().into());
    let pin = pinned(&key);
    assert!(verify_signature(&pin, &message, &raw));

    // A different parameter set is a different digest, so a different
    // message: the signature does not carry over.
    let for_other = signed_message(other.len() as u32, version, &image_sha256(&other));
    assert!(!verify_signature(&pin, &for_other, &raw));

    // A different version is a different message.
    let bumped = signed_message(image.len() as u32, Version(8), &image_sha256(&image));
    assert!(!verify_signature(&pin, &bumped, &raw));

    // A different key does not verify.
    let stranger = SigningKey::from_bytes(&[0x21u8; 32].into()).unwrap();
    assert!(!verify_signature(&pinned(&stranger), &message, &raw));

    // An Ed25519-shaped pin never accepts a P-256 signature: the pinned
    // key's kind decides the algorithm, so a signature cannot choose its
    // own (`docs/fleet-rung.md` §3.2).
    assert!(!verify_signature(
        &PublicKey::Ed25519([0u8; 32]),
        &message,
        &raw
    ));
}

/// The digest the signature covers must be the digest of the deployable
/// image — the one `patch` produced, including the 56 bytes it wrote.
#[test]
fn the_signed_digest_covers_the_patched_parameter_block() {
    let template = stand_in_template();
    let params = CtrlParams {
        kw: 1.0,
        ..CtrlParams::DEFAULT
    };
    let image = patch(&template, &params).unwrap();
    let at = aluda_payload_image::locate(&template).unwrap();
    assert_eq!(
        &image[at..at + PARAM_BLOCK_LEN],
        &param_block(&params),
        "the block the digest covers is the one that was written"
    );
    // Flip one byte of the block: a different digest, hence a different
    // message, hence the old signature is worthless.
    let mut tampered = image.clone();
    tampered[at] ^= 0x01;
    assert_ne!(image_sha256(&image), image_sha256(&tampered));

    let key = test_key();
    let version = Version(3);
    let message = signed_message(image.len() as u32, version, &image_sha256(&image));
    let sig: P256Signature = key.sign(&message);
    let raw = Signature(sig.to_bytes().into());
    let tampered_message = signed_message(tampered.len() as u32, version, &image_sha256(&tampered));
    assert!(!verify_signature(&pinned(&key), &tampered_message, &raw));
}
