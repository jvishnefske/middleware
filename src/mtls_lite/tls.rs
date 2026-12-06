//! TLS 1.3 to the mesh router, with the board's certificate (embedded-tls,
//! TLS_AES_128_GCM_SHA256, ECDHE on P-256).
//!
//! The router's certificate must be signed **directly** by the mesh CA the
//! identity holds (the only trusted root; `mw-pki` issues router
//! certificates from it, with no intermediate), carry the router's host
//! name (CN or a DNS SAN), and be a server certificate: serverAuth in its
//! extended key usage and not a CA. The router may send the mesh CA after
//! its certificate; any other certificate in its chain is refused.
//!
//! The signature and server-use checks are this module's. embedded-tls
//! walks a chain without checking that each signer is a CA, so on its own
//! an enrolled board or tool could sign a "router" certificate with its own
//! key and serve `[forged, its certificate]`; and it does not check what a
//! certificate is for. embedded-tls then checks the name and the
//! handshake's CertificateVerify, on the router's certificate alone.
//! Validity dates are checked only when the clock knows the time
//! (`C::now()`); a board without one accepts an expired router certificate.
//!
//! The board answers the router's CertificateRequest with its certificate
//! and a CertificateVerify signed by its `SecureChip`.

use super::identity::Identity;
use super::x509;
use crate::secure_chip::{SecureChip, Slot};
use embedded_tls::pki::CertVerifier;
use embedded_tls::{
    Aes128GcmSha256, Certificate, CertificateEntryRef, CertificateRef, CertificateVerifyRef,
    CryptoProvider, SignatureScheme, TlsClock, TlsError, TlsVerifier,
};
use heapless::Vec;
use rand_core::CryptoRngCore;

pub type Suite = Aes128GcmSha256;
/// The largest server certificate kept for its CertificateVerify.
pub const MAX_SERVER_CERT: usize = 2048;
/// A TLS record buffer: the largest TLS 1.3 record. Two are needed.
pub const RECORD_BUF: usize = 16_640;

/// The router's certificate against the pinned CA, then embedded-tls's
/// name and CertificateVerify checks.
pub struct MeshVerifier<'a, C: TlsClock> {
    ca: &'a [u8],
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
        let bad = TlsError::InvalidCertificate;
        let Some(CertificateEntryRef::X509(leaf)) = cert.entries.first() else {
            return Err(bad);
        };
        // Anything after the router's certificate must be the mesh CA itself.
        for extra in cert.entries.iter().skip(1) {
            match extra {
                CertificateEntryRef::X509(der) if *der == self.ca => {}
                _ => return Err(bad),
            }
        }
        let ca = x509::parse(self.ca).map_err(|_| bad)?;
        let leaf_cert = x509::parse(leaf).map_err(|_| bad)?;
        if leaf_cert.is_ca || !leaf_cert.server_auth {
            return Err(bad);
        }
        leaf_cert.signed_by(&ca).map_err(|_| bad)?;
        // embedded-tls: the name, the dates, and the key for
        // CertificateVerify, on the router's certificate alone.
        let mut only_leaf = cert;
        only_leaf.entries.truncate(1);
        self.inner.verify_certificate(transcript, only_leaf)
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
        let raw = self
            .chip
            .sign(Slot::DEVICE, msg)
            .map_err(|_| signature::Error::new())?;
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
            verifier: MeshVerifier {
                ca: &identity.ca,
                inner: CertVerifier::new(Certificate::X509(&identity.ca[..])),
            },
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

    fn signer(
        &mut self,
    ) -> Result<(impl signature::SignerMut<Vec<u8, 72>>, SignatureScheme), TlsError> {
        Ok((
            ChipSigner {
                chip: &mut *self.chip,
            },
            SignatureScheme::EcdsaSecp256r1Sha256,
        ))
    }

    fn client_cert(&mut self) -> Option<Certificate<impl AsRef<[u8]>>> {
        Some(Certificate::X509(self.cert))
    }
}
