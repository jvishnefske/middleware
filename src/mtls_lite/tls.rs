//! TLS 1.3 to the mesh router, with the board's certificate (embedded-tls,
//! TLS_AES_128_GCM_SHA256, ECDHE on P-256).
//!
//! The router's certificate must chain to the trust anchor the identity
//! holds -- the offline root under three layers
//! (docs/pki-three-layer.md), the single tier's self-signed CA before it --
//! carry the router's host name (CN or a DNS SAN), and be a server
//! certificate: serverAuth in its extended key usage and not a CA.
//!
//! The chain the router may present is its own certificate and at most one
//! intermediate, which must be a CA and must itself be signed by the
//! anchor. The router may also repeat the anchor, which is dropped. A
//! second intermediate, a certificate out of order, or anything that is not
//! an X.509 entry is refused: with the root's `pathlen:1` the hierarchy is
//! exactly this deep.
//!
//! The path, the CA constraint and the server-use check are this module's.
//! embedded-tls walks a chain without checking that each signer is a CA, so
//! on its own an enrolled board or tool could sign a "router" certificate
//! with its own key and serve `[forged, its certificate]`; and it does not
//! check what a certificate is for. embedded-tls then re-walks the path we
//! accepted, and checks the name and the handshake's CertificateVerify.
//! Validity dates are checked only when the clock knows the time
//! (`C::now()`); a board without one accepts an expired router certificate.
//!
//! The board sends its own certificate alone: a TLS 1.3 client certificate
//! in embedded-tls is one entry, so the router needs the issuing CA in its
//! own trust file (it has it: `ca.crt` there is the chain).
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

/// The router's chain against the pinned trust anchor, then embedded-tls's
/// name and CertificateVerify checks.
pub struct MeshVerifier<'a, C: TlsClock> {
    /// The trust anchor: `Identity::ca`.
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
        // After the router's certificate: at most one intermediate, and it
        // has to come first. A repeat of the anchor is dropped -- it adds
        // nothing, and routers do send it.
        let mut intermediate = None;
        for (i, extra) in cert.entries.iter().enumerate().skip(1) {
            let CertificateEntryRef::X509(der) = extra else {
                return Err(bad);
            };
            if *der == self.ca {
                continue;
            }
            if i != 1 {
                return Err(bad);
            }
            intermediate = Some(*der);
        }
        let anchor = x509::parse(self.ca).map_err(|_| bad)?;
        let leaf_cert = x509::parse(leaf).map_err(|_| bad)?;
        if leaf_cert.is_ca || !leaf_cert.server_auth || !anchor.is_ca {
            return Err(bad);
        }
        match intermediate {
            None => leaf_cert.signed_by(&anchor).map_err(|_| bad)?,
            Some(der) => {
                let mid = x509::parse(der).map_err(|_| bad)?;
                if !mid.is_ca {
                    return Err(bad);
                }
                leaf_cert.signed_by(&mid).map_err(|_| bad)?;
                mid.signed_by(&anchor).map_err(|_| bad)?;
            }
        }
        // embedded-tls: the name, the dates, and the key for
        // CertificateVerify, over the path accepted above (anchor to leaf)
        // and nothing else.
        let mut path = cert;
        path.entries
            .truncate(1 + usize::from(intermediate.is_some()));
        self.inner.verify_certificate(transcript, path)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mtls_lite::test_chain as pki;
    use embedded_tls::NoClock;
    use embedded_tls::pki::CertVerifier;
    use rcgen::ExtendedKeyUsagePurpose::{ClientAuth, ServerAuth};

    const HOST: &str = "mesh.updates.example.org";
    const ROOT_CN: &str = "mw-test mesh root CA";
    const CA_CN: &str = "mw-test zenoh CA";

    /// Whether the verifier accepts a router that presents `chain` (leaf
    /// first) when the identity holds `anchor`. The only refusal the
    /// verifier has is `TlsError::InvalidCertificate`, so a bool says it
    /// all (`TlsError` is not `PartialEq`).
    fn accepted(anchor: &[u8], chain: &[&[u8]]) -> bool {
        let mut v: MeshVerifier<'_, NoClock> = MeshVerifier {
            ca: anchor,
            inner: CertVerifier::new(Certificate::X509(anchor)),
        };
        v.set_hostname_verification(HOST).unwrap();
        let mut cert = CertificateRef::with_context(&[]);
        for der in chain {
            cert.add(CertificateEntryRef::X509(der)).unwrap();
        }
        v.verify_certificate(
            &<Suite as embedded_tls::TlsCipherSuite>::Hash::default(),
            cert,
        )
        .is_ok()
    }

    /// The DER of a router certificate from `issuer`, with its host name.
    fn router(issuer: &pki::Layer) -> std::vec::Vec<u8> {
        pki::leaf(issuer, "mesh-router", &[HOST], ServerAuth).der()
    }

    #[test]
    fn the_router_verifies_to_the_root_through_the_issuing_ca() {
        let root = pki::root(ROOT_CN);
        let ca = pki::issuing_ca(CA_CN, &root);
        let leaf = router(&ca);
        assert!(accepted(&root.der(), &[&leaf, &ca.der()]));
        // The anchor may be repeated after the intermediate.
        assert!(accepted(&root.der(), &[&leaf, &ca.der(), &root.der()]));
    }

    #[test]
    fn a_router_leaf_alone_under_the_root_is_refused() {
        let root = pki::root(ROOT_CN);
        let ca = pki::issuing_ca(CA_CN, &root);
        // The root did not sign the leaf: the intermediate is required.
        assert!(!accepted(&root.der(), &[&router(&ca)]));
    }

    #[test]
    fn the_single_tier_router_still_verifies() {
        let ca = pki::self_signed_ca(CA_CN);
        let leaf = router(&ca);
        assert!(accepted(&ca.der(), &[&leaf]));
        assert!(
            accepted(&ca.der(), &[&leaf, &ca.der()]),
            "the router may send the CA after its certificate"
        );
    }

    #[test]
    fn an_intermediate_with_the_issuing_cas_name_but_another_key_is_refused() {
        let root = pki::root(ROOT_CN);
        let forged = pki::forged_ca(CA_CN, &root);
        let loose = pki::self_signed_ca(CA_CN);
        for impostor in [&forged, &loose] {
            assert!(
                !accepted(&root.der(), &[&router(impostor), &impostor.der()]),
                "same name, another key"
            );
        }
    }

    #[test]
    fn more_than_one_intermediate_is_refused() {
        let root = pki::root(ROOT_CN);
        let ca = pki::issuing_ca(CA_CN, &root);
        let other = pki::issuing_ca("mw-test other CA", &root);
        assert!(
            !accepted(&root.der(), &[&router(&ca), &ca.der(), &other.der()]),
            "the hierarchy is three deep and no deeper"
        );
        // Nothing at all is no chain either.
        assert!(!accepted(&root.der(), &[]));
    }

    #[test]
    fn the_leaf_must_be_a_server_certificate_and_the_intermediate_a_ca() {
        let root = pki::root(ROOT_CN);
        let ca = pki::issuing_ca(CA_CN, &root);
        let anchor = root.der();
        let mid = ca.der();

        let client = pki::leaf(&ca, "mesh-router", &[HOST], ClientAuth).der();
        assert!(
            !accepted(&anchor, &[&client, &mid]),
            "a client certificate may not serve"
        );
        // A tool's own certificate put where the intermediate belongs: it
        // is from the issuing CA and signed the "router", but it is not a
        // CA, so the chain it offers is refused.
        let tool = pki::leaf(&ca, "tool-mallory", &[], ClientAuth);
        assert!(!accepted(&anchor, &[&router(&tool), &tool.der()]));
    }
}
