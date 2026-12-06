//! A `SecureChip` whose P-256 key is plain bytes the firmware keeps in
//! flash. **The private key is not protected**: anyone who can read the
//! flash (a debug probe, a desoldered chip) has it, and can then pose as
//! the board until its certificate's name is taken out of the mesh ACL.
//! Chosen over the board's security chip for now; a secure-element
//! backend replaces this type without touching the CSR, install or TLS code.

use crate::secure_chip::{SecureChip, Slot};
use p256::ecdsa::signature::Signer;
use rand_core::CryptoRngCore;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlashKeyError {
    /// Only [`Slot::DEVICE`] holds a key here.
    NoSuchSlot,
    NoKey,
    /// [`SecureChip::generate_key`] on a slot that has one.
    Exists,
    /// Stored bytes that are not a P-256 scalar.
    BadKey,
}

pub struct FlashKey<R> {
    key: Option<p256::ecdsa::SigningKey>,
    rng: R,
}

impl<R: CryptoRngCore> FlashKey<R> {
    /// No key yet; `rng` makes one on [`SecureChip::generate_key`].
    pub fn empty(rng: R) -> Self {
        FlashKey { key: None, rng }
    }

    /// The key the firmware read back from flash.
    pub fn load(stored: &[u8; 32], rng: R) -> Result<Self, FlashKeyError> {
        let key = p256::ecdsa::SigningKey::from_bytes(stored.into())
            .map_err(|_| FlashKeyError::BadKey)?;
        Ok(FlashKey {
            key: Some(key),
            rng,
        })
    }

    /// The bytes to write to flash, once a key exists.
    pub fn secret_bytes(&self) -> Option<[u8; 32]> {
        self.key.as_ref().map(|k| k.to_bytes().into())
    }

    fn key(&self, slot: Slot) -> Result<&p256::ecdsa::SigningKey, FlashKeyError> {
        if slot != Slot::DEVICE {
            return Err(FlashKeyError::NoSuchSlot);
        }
        self.key.as_ref().ok_or(FlashKeyError::NoKey)
    }
}

impl<R: CryptoRngCore> SecureChip for FlashKey<R> {
    type Error = FlashKeyError;

    fn has_key(&mut self, slot: Slot) -> Result<bool, FlashKeyError> {
        if slot != Slot::DEVICE {
            return Err(FlashKeyError::NoSuchSlot);
        }
        Ok(self.key.is_some())
    }

    fn generate_key(&mut self, slot: Slot) -> Result<(), FlashKeyError> {
        if self.has_key(slot)? {
            return Err(FlashKeyError::Exists);
        }
        self.key = Some(p256::ecdsa::SigningKey::random(&mut self.rng));
        Ok(())
    }

    fn public_key(&mut self, slot: Slot) -> Result<[u8; 33], FlashKeyError> {
        let p = self.key(slot)?.verifying_key().to_encoded_point(true);
        let mut out = [0u8; 33];
        out.copy_from_slice(p.as_bytes());
        Ok(out)
    }

    fn sign(&mut self, slot: Slot, message: &[u8]) -> Result<[u8; 64], FlashKeyError> {
        // RFC 6979: deterministic, so signing needs no randomness.
        let s: p256::ecdsa::Signature = self.key(slot)?.sign(message);
        Ok(s.to_bytes().into())
    }
}
