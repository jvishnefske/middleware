//! The board's mesh identity: the router to connect to, the trust anchor,
//! and the board's certificate chain, installed by `sys/cert/install` and
//! kept in flash.
//!
//! The install body is the Linux node's (posix-node/src/cert.rs):
//! `router=<locator>` on the first line, then PEM certificates. The **last**
//! is the trust anchor (`ca`); the one or two before it are the chain the
//! board presents, leaf first:
//!
//! * three layers (docs/pki-three-layer.md): the board's certificate, the
//!   issuing CA that signed it, then the offline root, which is the anchor;
//! * the single tier it replaces: the board's certificate, then the
//!   self-signed CA that signed it, which is both issuer and anchor.
//!
//! Before anything is kept, [`Identity::install`] checks that the
//! certificate is for this board (its common name, and the chip's own
//! public key), is a client certificate and not a CA, that each link of the
//! chain is signed by the next (the leaf by the intermediate when there is
//! one, the intermediate by the anchor), that the anchor and any
//! intermediate are CAs, and that the anchor verifies under its own key
//! when it names itself as its issuer. Four certificates, one, or none are
//! refused. The locator must be `tls/<host>:<port>`.
//!
//! The anchor itself is trusted because it is what was installed -- there
//! is nothing above it to check it against -- so it is not required to be
//! self-signed: a cross-certified anchor is taken as it stands. What is
//! never skipped is the path from the leaf up to it.

use super::pem;
use super::x509::{self, CertError};
use heapless::{String, Vec};
use sha2::{Digest, Sha256};

pub const MAX_CERT: usize = 1024;
pub const MAX_ROUTER: usize = 128;
const MAGIC: &[u8; 4] = b"MWID";
/// Version 2 holds the intermediate as well. Version 1 (no intermediate)
/// is not read: nothing is enrolled under the old anchor, so a board with a
/// stale record is simply enrolled again (docs/pki-three-layer.md).
const VERSION: u8 = 2;
/// The largest stored record.
pub const MAX_RECORD: usize =
    4 + 1 + 2 + MAX_ROUTER + 2 + MAX_CERT + 2 + MAX_CERT + 2 + MAX_CERT + 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdentityError {
    /// The body is not `router=...` and two or three PEM certificates.
    Format,
    /// The locator is not `tls/<host>:<port>`.
    Router,
    /// A certificate in the body does not parse, or is not of the mesh's
    /// profile (P-256/SHA-256 leaves, a P-384/SHA-384 root).
    Cert(CertError),
    /// The certificate's common name is not this board's.
    WrongName,
    /// The certificate is for another key than the chip's.
    WrongKey,
    /// Not a client certificate (clientAuth), the leaf is a CA, or the
    /// anchor or the intermediate is not a CA.
    WrongUse,
    /// The leaf is not signed by the certificate offered as its issuer: the
    /// intermediate when the chain has one, the anchor otherwise.
    LeafSignature(CertError),
    /// The intermediate is not signed by the trust anchor. The clean cut:
    /// a CA with the issuing CA's name but another key fails here.
    IntermediateSignature(CertError),
    /// The anchor names itself as its issuer and does not verify under its
    /// own key.
    AnchorSignature(CertError),
    /// A stored record that does not check out (erased, torn, another version).
    Record,
}

impl From<CertError> for IdentityError {
    fn from(e: CertError) -> Self {
        IdentityError::Cert(e)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub router: String<MAX_ROUTER>,
    /// The trust anchor: the offline root, or the single tier's CA.
    pub ca: Vec<u8, MAX_CERT>,
    /// The board's own certificate.
    pub cert: Vec<u8, MAX_CERT>,
    /// The CA between the leaf and the anchor, empty when the anchor
    /// issued the leaf itself.
    pub intermediate: Vec<u8, MAX_CERT>,
}

/// `tls/<host>:<port>`: the host (for SNI and the name check) and port.
pub fn tls_endpoint(locator: &str) -> Result<(&str, u16), IdentityError> {
    let rest = locator.strip_prefix("tls/").ok_or(IdentityError::Router)?;
    let (host, port) = rest.rsplit_once(':').ok_or(IdentityError::Router)?;
    let port: u16 = port.parse().map_err(|_| IdentityError::Router)?;
    let host_ok = !host.is_empty()
        && host.len() <= 63 * 4
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.');
    if !host_ok || port == 0 {
        return Err(IdentityError::Router);
    }
    Ok((host, port))
}

fn cert_of(block: &[u8]) -> Result<Vec<u8, MAX_CERT>, IdentityError> {
    let mut buf = [0u8; MAX_CERT];
    let n = pem::decode_base64(block, &mut buf).ok_or(IdentityError::Format)?;
    Vec::from_slice(&buf[..n]).map_err(|_| IdentityError::Format)
}

impl Identity {
    /// Checks and takes an install body. `cn` is this board's name
    /// (`kd240-<node id>`), `point` the chip's key, uncompressed.
    pub fn install(body: &[u8], cn: &str, point: &[u8; 65]) -> Result<Identity, IdentityError> {
        let text = core::str::from_utf8(body).map_err(|_| IdentityError::Format)?;
        let (first, chain) = text.split_once('\n').ok_or(IdentityError::Format)?;
        let router = first
            .trim_end_matches('\r')
            .strip_prefix("router=")
            .ok_or(IdentityError::Format)?;
        tls_endpoint(router)?;
        let mut blocks = pem::blocks(chain.as_bytes(), "CERTIFICATE");
        // The anchor is last, so the body is leaf + anchor or leaf +
        // intermediate + anchor. A fourth certificate is refused: the
        // hierarchy is exactly this deep (the root's pathlen:1).
        let (leaf, intermediate, ca) =
            match (blocks.next(), blocks.next(), blocks.next(), blocks.next()) {
                (Some(leaf), Some(ca), None, None) => (leaf, None, ca),
                (Some(leaf), Some(mid), Some(ca), None) => (leaf, Some(mid), ca),
                _ => return Err(IdentityError::Format),
            };
        let id = Identity {
            router: String::try_from(router).map_err(|_| IdentityError::Router)?,
            cert: cert_of(leaf)?,
            intermediate: match intermediate {
                Some(b) => cert_of(b)?,
                None => Vec::new(),
            },
            ca: cert_of(ca)?,
        };
        id.check(cn, point)?;
        Ok(id)
    }

    /// Everything [`install`](Self::install) checks, on what is held.
    pub fn check(&self, cn: &str, point: &[u8; 65]) -> Result<(), IdentityError> {
        tls_endpoint(&self.router)?;
        let leaf = x509::parse(&self.cert)?;
        let anchor = x509::parse(&self.ca)?;
        if leaf.common_name()? != Some(cn) {
            return Err(IdentityError::WrongName);
        }
        if leaf.public_key != point {
            return Err(IdentityError::WrongKey);
        }
        if leaf.is_ca || !leaf.client_auth || !anchor.is_ca {
            return Err(IdentityError::WrongUse);
        }
        if anchor.self_issued() {
            anchor
                .signed_by(&anchor)
                .map_err(IdentityError::AnchorSignature)?;
        }
        if self.intermediate.is_empty() {
            leaf.signed_by(&anchor)
                .map_err(IdentityError::LeafSignature)?;
        } else {
            let mid = x509::parse(&self.intermediate)?;
            if !mid.is_ca {
                return Err(IdentityError::WrongUse);
            }
            leaf.signed_by(&mid).map_err(IdentityError::LeafSignature)?;
            mid.signed_by(&anchor)
                .map_err(IdentityError::IntermediateSignature)?;
        }
        Ok(())
    }

    /// The chain the board presents in a TLS handshake, leaf first: its own
    /// certificate, and the intermediate when there is one.
    pub fn chain(&self) -> (&[u8], Option<&[u8]>) {
        (
            &self.cert,
            (!self.intermediate.is_empty()).then_some(&self.intermediate[..]),
        )
    }

    /// The host and port to dial.
    pub fn endpoint(&self) -> (&str, u16) {
        tls_endpoint(&self.router).expect("checked on install")
    }

    /// The record kept in flash: magic, version, the four parts with
    /// their lengths (the intermediate empty when there is none), and a
    /// SHA-256 of all that.
    pub fn encode(&self, out: &mut [u8]) -> Option<usize> {
        let mut n = 0;
        let mut put = |b: &[u8]| -> Option<()> {
            out.get_mut(n..n + b.len())?.copy_from_slice(b);
            n += b.len();
            Some(())
        };
        put(MAGIC)?;
        put(&[VERSION])?;
        for part in [
            self.router.as_bytes(),
            &self.ca[..],
            &self.cert[..],
            &self.intermediate[..],
        ] {
            put(&(part.len() as u16).to_be_bytes())?;
            put(part)?;
        }
        let digest = Sha256::digest(&out[..n]);
        out.get_mut(n..n + 32)?.copy_from_slice(&digest);
        Some(n + 32)
    }

    /// A record [`encode`](Self::encode) wrote; erased flash, a torn write
    /// or another version is [`IdentityError::Record`].
    pub fn decode(record: &[u8]) -> Result<Identity, IdentityError> {
        let bad = IdentityError::Record;
        if record.get(..4) != Some(MAGIC) || record.get(4) != Some(&VERSION) {
            return Err(bad);
        }
        let mut at = 5;
        let mut part = || -> Result<&[u8], IdentityError> {
            let l = record.get(at..at + 2).ok_or(bad)?;
            let len = u16::from_be_bytes([l[0], l[1]]) as usize;
            let p = record.get(at + 2..at + 2 + len).ok_or(bad)?;
            at += 2 + len;
            Ok(p)
        };
        let (router, ca, cert, intermediate) = (part()?, part()?, part()?, part()?);
        let end = 5 + 2 + router.len() + 2 + ca.len() + 2 + cert.len() + 2 + intermediate.len();
        let digest = record.get(end..end + 32).ok_or(bad)?;
        if Sha256::digest(&record[..end]).as_slice() != digest {
            return Err(bad);
        }
        Ok(Identity {
            router: String::try_from(core::str::from_utf8(router).map_err(|_| bad)?)
                .map_err(|_| bad)?,
            ca: Vec::from_slice(ca).map_err(|_| bad)?,
            cert: Vec::from_slice(cert).map_err(|_| bad)?,
            intermediate: Vec::from_slice(intermediate).map_err(|_| bad)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mtls_lite::test_chain as pki;
    use crate::mtls_lite::{csr, flash_key::FlashKey};
    use crate::secure_chip::{SecureChip, Slot};
    use rand_core::OsRng;
    use rcgen::ExtendedKeyUsagePurpose;

    const CN: &str = "kd240-0123456789abcdef";
    const ROUTER: &str = "tls/mesh.example:443";
    const CA_CN: &str = "mw-test zenoh CA";

    /// A board with a key on its chip, and the request for it.
    fn board() -> (FlashKey<OsRng>, std::string::String, [u8; 65]) {
        let mut chip = FlashKey::empty(OsRng);
        chip.generate_key(Slot::DEVICE).unwrap();
        let mut out = [0u8; csr::MAX_PEM];
        let n = csr::pem(&mut chip, Slot::DEVICE, CN, &mut out).unwrap();
        let pem = core::str::from_utf8(&out[..n]).unwrap().into();
        let point = csr::point(&mut chip, Slot::DEVICE).unwrap();
        (chip, pem, point)
    }

    /// `router=...` then the certificates given, in order.
    fn body(parts: &[&str]) -> std::vec::Vec<u8> {
        let mut s = std::format!("router={ROUTER}\n");
        for p in parts {
            s.push_str(p);
        }
        s.into_bytes()
    }

    #[test]
    fn a_three_layer_chain_is_installed_against_the_root() {
        let root = pki::root("mw-test mesh root CA");
        let ca = pki::issuing_ca(CA_CN, &root);
        let (_chip, csr, point) = board();
        let leaf = pki::enrol(&ca, &csr, CN);

        let id = Identity::install(&body(&[&leaf, &ca.pem, &root.pem]), CN, &point)
            .expect("the leaf, the issuing CA and the root");
        assert_eq!(id.endpoint(), ("mesh.example", 443));
        assert_eq!(&id.ca[..], &root.der()[..], "the anchor is the root");
        assert_eq!(&id.cert[..], &pki::der(&leaf)[..]);
        assert_eq!(
            &id.intermediate[..],
            &ca.der()[..],
            "the issuing CA is kept"
        );
        assert_eq!(id.chain(), (&id.cert[..], Some(&id.intermediate[..])));
        let leaf_cert = x509::parse(&id.cert).unwrap();
        assert_eq!(leaf_cert.common_name().unwrap(), Some(CN));
        // And the record keeps all three.
        let mut rec = std::vec![0u8; MAX_RECORD];
        let n = id.encode(&mut rec).unwrap();
        assert_eq!(Identity::decode(&rec[..n]).unwrap(), id);
    }

    #[test]
    fn the_single_tier_chain_still_installs() {
        let ca = pki::self_signed_ca(CA_CN);
        let (_chip, csr, point) = board();
        let leaf = pki::enrol(&ca, &csr, CN);

        let id = Identity::install(&body(&[&leaf, &ca.pem]), CN, &point)
            .expect("a leaf and the self-signed CA that signed it");
        assert!(id.intermediate.is_empty(), "no intermediate to keep");
        assert_eq!(id.chain(), (&id.cert[..], None));
        assert_eq!(&id.ca[..], &ca.der()[..]);
    }

    #[test]
    fn a_leaf_alone_under_the_root_is_refused() {
        let root = pki::root("mw-test mesh root CA");
        let ca = pki::issuing_ca(CA_CN, &root);
        let (_chip, csr, point) = board();
        let leaf = pki::enrol(&ca, &csr, CN);

        // The intermediate is not optional: without it the leaf's issuer is
        // not the anchor's subject.
        assert_eq!(
            Identity::install(&body(&[&leaf, &root.pem]), CN, &point),
            Err(IdentityError::LeafSignature(x509::CertError::Issuer))
        );
        // And nothing but the leaf is no chain at all.
        assert_eq!(
            Identity::install(&body(&[&leaf]), CN, &point),
            Err(IdentityError::Format)
        );
        assert_eq!(
            Identity::install(&body(&[]), CN, &point),
            Err(IdentityError::Format)
        );
    }

    #[test]
    fn an_intermediate_with_the_issuing_cas_name_but_another_key_is_refused() {
        let root = pki::root("mw-test mesh root CA");
        let real = pki::issuing_ca(CA_CN, &root);
        let (_chip, csr, point) = board();

        // Self-signed with the real CA's name: the names do not chain to
        // the root at all (what `openssl verify` refuses in
        // scripts/mesh-pki-rehearsal.sh).
        let loose = pki::self_signed_ca(CA_CN);
        assert_eq!(
            x509::parse(&loose.der()).unwrap().subject,
            x509::parse(&real.der()).unwrap().subject,
            "the impostor really does carry the real CA's name"
        );
        assert_eq!(
            Identity::install(
                &body(&[&pki::enrol(&loose, &csr, CN), &loose.pem, &root.pem]),
                CN,
                &point
            ),
            Err(IdentityError::IntermediateSignature(
                x509::CertError::Issuer
            ))
        );

        // The sharper forgery: the real CA's name *and* the root's name in
        // its issuer field, signed with a key of its own. Only the
        // signature gives it away.
        let forged = pki::forged_ca(CA_CN, &root);
        let leaf = pki::enrol(&forged, &csr, CN);
        assert_eq!(
            x509::parse(&forged.der()).unwrap().issuer,
            x509::parse(&root.der()).unwrap().subject,
            "it claims the root as its issuer"
        );
        assert_eq!(
            Identity::install(&body(&[&leaf, &forged.pem, &root.pem]), CN, &point),
            Err(IdentityError::IntermediateSignature(
                x509::CertError::Signature
            )),
            "the leaf checks out under it; the root's signature does not"
        );
    }

    #[test]
    fn four_certificates_are_refused() {
        let root = pki::root("mw-test mesh root CA");
        let ca = pki::issuing_ca(CA_CN, &root);
        let (_chip, csr, point) = board();
        let leaf = pki::enrol(&ca, &csr, CN);
        assert_eq!(
            Identity::install(&body(&[&leaf, &ca.pem, &ca.pem, &root.pem]), CN, &point),
            Err(IdentityError::Format),
            "the hierarchy is three deep and no deeper"
        );
    }

    #[test]
    fn the_intermediate_must_be_a_ca_and_the_leaf_must_not_be() {
        let root = pki::root("mw-test mesh root CA");
        let ca = pki::issuing_ca(CA_CN, &root);
        let (_chip, csr, point) = board();
        let leaf = pki::enrol(&ca, &csr, CN);
        // A leaf of the issuing CA, put where the intermediate belongs: it
        // did not sign anything, and it is not a CA.
        let not_a_ca = pki::leaf(
            &ca,
            "tool-mallory",
            &[],
            ExtendedKeyUsagePurpose::ClientAuth,
        )
        .pem;
        assert_eq!(
            Identity::install(&body(&[&leaf, &not_a_ca, &root.pem]), CN, &point),
            Err(IdentityError::WrongUse)
        );
        // And the anchor itself has to be a CA.
        assert_eq!(
            Identity::install(&body(&[&leaf, &not_a_ca]), CN, &point),
            Err(IdentityError::WrongUse)
        );
    }

    #[test]
    fn a_root_that_does_not_verify_under_its_own_key_is_refused() {
        let root = pki::root("mw-test mesh root CA");
        let ca = pki::issuing_ca(CA_CN, &root);
        let (_chip, csr, point) = board();
        let leaf = pki::enrol(&ca, &csr, CN);
        // One bit of the root's own signature flipped: it still names
        // itself as its issuer, so the self-signature has to check out.
        let mut anchor = root.der();
        let last = anchor.len() - 1;
        anchor[last] ^= 0x01;
        let id = Identity {
            router: String::try_from(ROUTER).unwrap(),
            ca: Vec::from_slice(&anchor).unwrap(),
            cert: Vec::from_slice(&pki::der(&leaf)).unwrap(),
            intermediate: Vec::from_slice(&ca.der()).unwrap(),
        };
        assert_eq!(
            id.check(CN, &point),
            Err(IdentityError::AnchorSignature(x509::CertError::Signature))
        );
    }

    #[test]
    fn locators_are_tls_host_port() {
        assert_eq!(
            tls_endpoint("tls/mesh.example:443"),
            Ok(("mesh.example", 443))
        );
        assert_eq!(tls_endpoint("tls/10.0.0.2:7447"), Ok(("10.0.0.2", 7447)));
        for bad in [
            "tcp/h:1",
            "tls/h",
            "tls/:1",
            "tls/h:0",
            "tls/h:99999",
            "tls/h#x:1",
            "tls/a b:1",
            "tls/h:1;x",
        ] {
            assert_eq!(tls_endpoint(bad), Err(IdentityError::Router), "{bad}");
        }
    }

    #[test]
    fn records_round_trip_and_damage_is_detected() {
        let id = Identity {
            router: String::try_from("tls/mesh.example:443").unwrap(),
            ca: Vec::from_slice(&[1, 2, 3]).unwrap(),
            cert: Vec::from_slice(&[4, 5]).unwrap(),
            intermediate: Vec::from_slice(&[6]).unwrap(),
        };
        let mut buf = [0u8; MAX_RECORD];
        let n = id.encode(&mut buf).unwrap();
        assert_eq!(Identity::decode(&buf[..n]), Ok(id.clone()));
        for i in 0..n {
            let mut b = buf;
            b[i] ^= 0x01;
            assert!(Identity::decode(&b[..n]).is_err(), "flip at {i}");
        }
        assert_eq!(
            Identity::decode(&[0xff; 64]),
            Err(IdentityError::Record),
            "erased flash"
        );
        assert_eq!(
            Identity::decode(&buf[..n - 1]),
            Err(IdentityError::Record),
            "torn"
        );
    }
}
