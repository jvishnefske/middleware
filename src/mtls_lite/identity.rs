//! The board's mesh identity: the router to connect to, the mesh CA, and the
//! board's certificate, installed by `sys/cert/install` and kept in flash.
//!
//! The install body is the Linux node's (posix-node/src/cert.rs):
//! `router=<locator>` on the first line, then PEM: the board's certificate,
//! then the CA that signed it. Before anything is kept, [`Identity::install`]
//! checks that the certificate is for this board (its common name, and the
//! chip's own public key), is a client certificate, and is signed by the
//! CA given with it, and that the CA is a CA and signs itself. The locator
//! must be `tls/<host>:<port>`.

use super::pem;
use super::x509::{self, CertError};
use heapless::{String, Vec};
use sha2::{Digest, Sha256};

pub const MAX_CERT: usize = 1024;
pub const MAX_ROUTER: usize = 128;
const MAGIC: &[u8; 4] = b"MWID";
const VERSION: u8 = 1;
/// The largest stored record.
pub const MAX_RECORD: usize = 4 + 1 + 2 + MAX_ROUTER + 2 + MAX_CERT + 2 + MAX_CERT + 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdentityError {
    /// The body is not `router=...` and two PEM certificates.
    Format,
    /// The locator is not `tls/<host>:<port>`.
    Router,
    Cert(CertError),
    /// The certificate's common name is not this board's.
    WrongName,
    /// The certificate is for another key than the chip's.
    WrongKey,
    /// Not a client certificate (clientAuth), or the CA is not a CA.
    WrongUse,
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
    pub ca: Vec<u8, MAX_CERT>,
    pub cert: Vec<u8, MAX_CERT>,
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
        let (Some(leaf), Some(ca), None) = (blocks.next(), blocks.next(), blocks.next()) else {
            return Err(IdentityError::Format);
        };
        let id = Identity {
            router: String::try_from(router).map_err(|_| IdentityError::Router)?,
            cert: cert_of(leaf)?,
            ca: cert_of(ca)?,
        };
        id.check(cn, point)?;
        Ok(id)
    }

    /// Everything [`install`](Self::install) checks, on what is held.
    pub fn check(&self, cn: &str, point: &[u8; 65]) -> Result<(), IdentityError> {
        tls_endpoint(&self.router)?;
        let leaf = x509::parse(&self.cert)?;
        let ca = x509::parse(&self.ca)?;
        if leaf.common_name()? != Some(cn) {
            return Err(IdentityError::WrongName);
        }
        if leaf.public_key != point {
            return Err(IdentityError::WrongKey);
        }
        if leaf.is_ca || !leaf.client_auth || !ca.is_ca {
            return Err(IdentityError::WrongUse);
        }
        ca.signed_by(&ca)?;
        leaf.signed_by(&ca)?;
        Ok(())
    }

    /// The host and port to dial.
    pub fn endpoint(&self) -> (&str, u16) {
        tls_endpoint(&self.router).expect("checked on install")
    }

    /// The record kept in flash: magic, version, the three parts with
    /// their lengths, and a SHA-256 of all that.
    pub fn encode(&self, out: &mut [u8]) -> Option<usize> {
        let mut n = 0;
        let mut put = |b: &[u8]| -> Option<()> {
            out.get_mut(n..n + b.len())?.copy_from_slice(b);
            n += b.len();
            Some(())
        };
        put(MAGIC)?;
        put(&[VERSION])?;
        for part in [self.router.as_bytes(), &self.ca[..], &self.cert[..]] {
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
        let (router, ca, cert) = (part()?, part()?, part()?);
        let end = 5 + 2 + router.len() + 2 + ca.len() + 2 + cert.len();
        let digest = record.get(end..end + 32).ok_or(bad)?;
        if Sha256::digest(&record[..end]).as_slice() != digest {
            return Err(bad);
        }
        Ok(Identity {
            router: String::try_from(core::str::from_utf8(router).map_err(|_| bad)?)
                .map_err(|_| bad)?,
            ca: Vec::from_slice(ca).map_err(|_| bad)?,
            cert: Vec::from_slice(cert).map_err(|_| bad)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
