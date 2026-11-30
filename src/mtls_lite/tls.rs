//! TLS 1.3 to the mesh router, with the board's certificate (embedded-tls,
//! TLS_AES_128_GCM_SHA256, ECDHE on P-256).
//!
//! The server's certificate must chain to the mesh CA the identity holds
//! (the only trusted root), carry the router's host name (CN or a DNS SAN),
//! and be a server certificate: serverAuth in its extended key usage and
//! not a CA. That last check is this module's, on top of embedded-tls's,
//! so a board or tool certificate from the same CA cannot pose as the
//! router. Validity dates are checked only when the clock knows the time
//! (`C::now()`); a board without one accepts an expired router certificate.
//!
//! The board answers the router's CertificateRequest with its certificate
//! and a CertificateVerify signed by its `SecureChip`.

use super::identity::Identity;
use super::x509;
use crate::secure_chip::{SecureChip, Slot};
use embedded_tls::pki::CertVerifier;
use embedded_tls::{
    Aes128GcmSha256, Certificate, CertificateEntryRef, CertificateRef, CertificateVerifyRef, CryptoProvider,
    SignatureScheme, TlsClock, TlsError, TlsVerifier,
};
use heapless::Vec;
use rand_core::CryptoRngCore;

pub type Suite = Aes128GcmSha256;
/// The largest server certificate kept for its CertificateVerify.
pub const MAX_SERVER_CERT: usize = 2048;
/// A TLS record buffer: the largest TLS 1.3 record. Two are needed.
pub const RECORD_BUF: usize = 16_640;

/// embedded-tls's chain and name checks, and the server-use check.
pub struct MeshVerifier<'a, C: TlsClock> {
    inner: CertVerifier<'a, Suite, C, MAX_SERVER_CERT>,
}

impl<C: TlsClock> TlsVerifier<Suite> for MeshVerifier<'_, C> {
    fn set_hostname_verification(&mut self, hostname: &str) -> Result<(), TlsError> {
        self.inner.set_hostname_verification(hostname)
    }

    fn verify_certificate(
        &mut self,
        transcript: &<Suite as embedded_tls::TlsCipherSuite>::Hash,
        cert: CertificateRef,
    ) -> Result<(), TlsError> {
        let Some(CertificateEntryRef::X509(leaf)) = cert.entries.first() else {
            return Err(TlsError::InvalidCertificate);
        };
        let leaf = x509::parse(leaf).map_err(|_| TlsError::InvalidCertificate)?;
        if leaf.is_ca || !leaf.server_auth {
            return Err(TlsError::InvalidCertificate);
        }
        self.inner.verify_certificate(transcript, cert)
    }

    fn verify_signature(&mut self, verify: CertificateVerifyRef) -> Result<(), TlsError> {
        self.inner.verify_signature(verify)
    }
}

/// CertificateVerify with the chip's key: ECDSA P-256 SHA-256, DER.
pub struct ChipSigner<'a, K: SecureChip> {
    chip: &'a mut K,
}

impl<K: SecureChip> signature::SignerMut<Vec<u8, 72>> for ChipSigner<'_, K> {
    fn try_sign(&mut self, msg: &[u8]) -> Result<Vec<u8, 72>, signature::Error> {
        let raw = self.chip.sign(Slot::DEVICE, msg).map_err(|_| signature::Error::new())?;
        let sig = p256::ecdsa::Signature::from_slice(&raw).map_err(|_| signature::Error::new())?;
        Vec::from_slice(sig.to_der().as_bytes()).map_err(|_| signature::Error::new())
    }
}

/// What embedded-tls asks for: randomness, the verifier, the board's
/// certificate and its signer.
pub struct MeshProvider<'a, K: SecureChip, R: CryptoRngCore, C: TlsClock> {
    rng: R,
    verifier: MeshVerifier<'a, C>,
    cert: &'a [u8],
    chip: &'a mut K,
}

impl<'a, K: SecureChip, R: CryptoRngCore, C: TlsClock> MeshProvider<'a, K, R, C> {
    pub fn new(identity: &'a Identity, chip: &'a mut K, rng: R) -> Self {
        MeshProvider {
            rng,
            verifier: MeshVerifier { inner: CertVerifier::new(Certificate::X509(&identity.ca[..])) },
            cert: &identity.cert,
            chip,
        }
    }
}

impl<K: SecureChip, R: CryptoRngCore, C: TlsClock> CryptoProvider for MeshProvider<'_, K, R, C> {
    type CipherSuite = Suite;
    type Signature = Vec<u8, 72>;

    fn rng(&mut self) -> impl CryptoRngCore {
        &mut self.rng
    }

    fn verifier(&mut self) -> Result<&mut impl TlsVerifier<Suite>, TlsError> {
        Ok(&mut self.verifier)
    }

    fn signer(&mut self) -> Result<(impl signature::SignerMut<Vec<u8, 72>>, SignatureScheme), TlsError> {
        Ok((ChipSigner { chip: &mut *self.chip }, SignatureScheme::EcdsaSecp256r1Sha256))
    }

    fn client_cert(&mut self) -> Option<Certificate<impl AsRef<[u8]>>> {
        Some(Certificate::X509(self.cert))
    }
}
