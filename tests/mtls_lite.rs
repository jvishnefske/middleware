//! `mtls_lite` against the real thing: a board's key, its CSR signed by a
//! mesh CA, the chain installed and checked, then TLS 1.3 with client
//! certificates to a real `zenoh` 1.10 router (`tls/`, `enable_mtls`), and
//! `zenoh_lite` publishing through it -- under the single-tier CA and under
//! the three-layer chain (docs/pki-three-layer.md), where the board trusts
//! a P-384 root and the router presents the issuing CA with its own
//! certificate. Then what must be refused: a router from another CA, under
//! another name, or presenting a client certificate; a board certificate
//! from another CA; and install bodies that are not this board's.
#![cfg(all(feature = "mtls-lite", feature = "zenoh"))]

use std::path::Path;
use std::time::{Duration, Instant};

use embedded_io_async::{ErrorKind, ErrorType, Read, Write};
use embedded_tls::{NoClock, TlsConfig, TlsConnection, TlsContext};
use rand_core::OsRng;
use rcgen::{
    BasicConstraints, CertificateParams, CertificateSigningRequestParams, DnType,
    ExtendedKeyUsagePurpose, IsCa, Issuer, KeyPair, KeyUsagePurpose, PKCS_ECDSA_P256_SHA256,
    PKCS_ECDSA_P384_SHA384,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use middleware::mtls_lite::flash_key::FlashKey;
use middleware::mtls_lite::tls::{MeshProvider, RECORD_BUF, Suite};
use middleware::mtls_lite::{Identity, IdentityError, csr};
use middleware::secure_chip::{SecureChip, Slot};
use middleware::zenoh_lite::{Clock, Config, ZenohLite, Zid};
use middleware::{Key, Publisher};

const CN: &str = "kd240-0123456789abcdef";
const STEP: Duration = Duration::from_secs(10);

// --- a tokio TCP stream as embedded-io-async, and a clock -----------------

struct Tcp(TcpStream);

#[derive(Debug)]
struct IoError;

impl std::fmt::Display for IoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("io")
    }
}
impl std::error::Error for IoError {}
impl embedded_io_async::Error for IoError {
    fn kind(&self) -> ErrorKind {
        ErrorKind::Other
    }
}
impl ErrorType for Tcp {
    type Error = IoError;
}
impl Read for Tcp {
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, IoError> {
        self.0.read(buf).await.map_err(|_| IoError)
    }
}
impl Write for Tcp {
    async fn write(&mut self, buf: &[u8]) -> Result<usize, IoError> {
        self.0.write(buf).await.map_err(|_| IoError)
    }
    async fn flush(&mut self) -> Result<(), IoError> {
        self.0.flush().await.map_err(|_| IoError)
    }
}

struct TokioClock(Instant);
impl Clock for TokioClock {
    fn now_ms(&mut self) -> u64 {
        self.0.elapsed().as_millis() as u64
    }
    async fn sleep_until_ms(&mut self, deadline_ms: u64) {
        tokio::time::sleep_until((self.0 + Duration::from_millis(deadline_ms)).into()).await;
    }
}

// --- a mesh PKI ------------------------------------------------------------

struct Ca {
    issuer: Issuer<'static, KeyPair>,
    pem: String,
}

fn ca(name: &str) -> Ca {
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
    let mut p = CertificateParams::new(vec![]).unwrap();
    p.distinguished_name.push(DnType::CommonName, name);
    p.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    p.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let pem = p.self_signed(&key).unwrap().pem();
    Ca {
        issuer: Issuer::new(p, key),
        pem,
    }
}

/// The offline root of the three-layer model (docs/pki-three-layer.md):
/// P-384/SHA-384, self-signed, `CA:TRUE pathlen:1`.
fn root(name: &str) -> Ca {
    let key = KeyPair::generate_for(&PKCS_ECDSA_P384_SHA384).unwrap();
    let mut p = CertificateParams::new(vec![]).unwrap();
    p.distinguished_name.push(DnType::CommonName, name);
    p.is_ca = IsCa::Ca(BasicConstraints::Constrained(1));
    p.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let pem = p.self_signed(&key).unwrap().pem();
    Ca {
        issuer: Issuer::new(p, key),
        pem,
    }
}

/// The issuing CA: P-256, `pathlen:0`, certified by `parent`.
fn issuing_ca(name: &str, parent: &Ca) -> Ca {
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
    let mut p = CertificateParams::new(vec![]).unwrap();
    p.distinguished_name.push(DnType::CommonName, name);
    p.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    p.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let pem = p.signed_by(&key, &parent.issuer).unwrap().pem();
    Ca {
        issuer: Issuer::new(p, key),
        pem,
    }
}

/// A leaf for `cn` with `eku`, SANs `dns`; its PEM and key PEM.
fn leaf(ca: &Ca, cn: &str, dns: &[&str], eku: ExtendedKeyUsagePurpose) -> (String, String) {
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
    let mut p =
        CertificateParams::new(dns.iter().map(|d| d.to_string()).collect::<Vec<_>>()).unwrap();
    p.distinguished_name.push(DnType::CommonName, cn);
    p.extended_key_usages = vec![eku];
    p.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    (
        p.signed_by(&key, &ca.issuer).unwrap().pem(),
        key.serialize_pem(),
    )
}

/// The board's CSR (made by mtls_lite) signed by `ca` as a client cert.
fn enrol(ca: &Ca, chip: &mut FlashKey<OsRng>, cn: &str) -> String {
    let mut out = [0u8; csr::MAX_PEM];
    let n = csr::pem(chip, Slot::DEVICE, cn, &mut out).unwrap();
    let csr_pem = std::str::from_utf8(&out[..n]).unwrap();
    let mut req =
        CertificateSigningRequestParams::from_pem(csr_pem).expect("rcgen reads the board's CSR");
    req.params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
    req.params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    req.signed_by(&ca.issuer).unwrap().pem()
}

fn body(router: &str, cert: &str, ca: &str) -> Vec<u8> {
    format!("router={router}\n{cert}{ca}").into_bytes()
}

fn board(ca: &Ca) -> (FlashKey<OsRng>, Identity, [u8; 65]) {
    let mut chip = FlashKey::empty(OsRng);
    chip.generate_key(Slot::DEVICE).unwrap();
    let cert = enrol(ca, &mut chip, CN);
    let point = csr::point(&mut chip, Slot::DEVICE).unwrap();
    let id = Identity::install(&body("tls/localhost:7447", &cert, &ca.pem), CN, &point)
        .expect("install");
    (chip, id, point)
}

// --- an mTLS zenoh router ---------------------------------------------------

async fn router(dir: &Path, trust: &str, cert: &(String, String)) -> (zenoh::Session, u16) {
    std::fs::write(dir.join("ca"), trust).unwrap();
    std::fs::write(dir.join("cert"), &cert.0).unwrap();
    std::fs::write(dir.join("key"), &cert.1).unwrap();
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let mut c = zenoh::Config::default();
    let p = |f: &str| format!("{:?}", dir.join(f).to_string_lossy());
    for (k, v) in [
        ("mode", r#""router""#.to_string()),
        // An IP, not "localhost": zenoh binds the first address the name
        // resolves to, which is ::1 on hosts (CI runners) that map
        // localhost to IPv6 too, while the tests dial 127.0.0.1. The
        // certificate's name is still checked via the client's server_name.
        ("listen/endpoints", format!(r#"["tls/127.0.0.1:{port}"]"#)),
        ("scouting/multicast/enabled", "false".into()),
        ("scouting/gossip/enabled", "false".into()),
        ("transport/link/tls/root_ca_certificate", p("ca")),
        ("transport/link/tls/listen_certificate", p("cert")),
        ("transport/link/tls/listen_private_key", p("key")),
        ("transport/link/tls/enable_mtls", "true".into()),
    ] {
        c.insert_json5(k, &v).unwrap();
    }
    // The listening socket is bound inside zenoh::open, before it returns.
    (zenoh::open(c).await.expect("router"), port)
}

async fn handshake(
    port: u16,
    id: &Identity,
    chip: &mut FlashKey<OsRng>,
    server_name: &str,
) -> Result<(), String> {
    let tcp = TcpStream::connect(("127.0.0.1", port))
        .await
        .map_err(|e| e.to_string())?;
    let (mut rb, mut wb) = (vec![0u8; RECORD_BUF], vec![0u8; RECORD_BUF]);
    let mut tls: TlsConnection<'_, Tcp, Suite> = TlsConnection::new(Tcp(tcp), &mut rb, &mut wb);
    let config = TlsConfig::new().with_server_name(server_name);
    let provider: MeshProvider<'_, _, _, NoClock> = MeshProvider::new(id, chip, OsRng);
    let r = tokio::time::timeout(STEP, tls.open(TlsContext::new(&config, provider))).await;
    match r {
        Ok(Ok(())) => {
            // The router may still refuse the board's certificate after the
            // client's Finished: a first read shows it.
            let mut b = [0u8; 1];
            let mut zid = [7u8; 16];
            zid[0] = 0x4c;
            let mut lite: ZenohLite<_, TokioClock> = ZenohLite::new(
                tls,
                TokioClock(Instant::now()),
                Config::new(Zid::new(zid).unwrap()),
            );
            let _ = &mut b;
            match tokio::time::timeout(STEP, lite.open()).await {
                Ok(Ok(())) => Ok(()),
                Ok(Err(e)) => Err(format!("zenoh open: {e:?}")),
                Err(_) => Err("zenoh open timed out".into()),
            }
        }
        Ok(Err(e)) => Err(format!("tls: {e:?}")),
        Err(_) => Err("tls timed out".into()),
    }
}

// --- the tests ---------------------------------------------------------------

#[test]
fn the_csr_is_the_chips_key_signed_by_the_chip() {
    use x509_parser::prelude::FromDer;
    let mut chip = FlashKey::empty(OsRng);
    chip.generate_key(Slot::DEVICE).unwrap();
    let der = csr::der(&mut chip, Slot::DEVICE, CN).unwrap();
    let (rest, req) =
        x509_parser::certification_request::X509CertificationRequest::from_der(&der).unwrap();
    assert!(rest.is_empty());
    req.verify_signature()
        .expect("self-signed by the chip's key");
    assert_eq!(
        req.certification_request_info.subject.to_string(),
        format!("CN={CN}")
    );
    let point = csr::point(&mut chip, Slot::DEVICE).unwrap();
    assert_eq!(
        &req.certification_request_info
            .subject_pki
            .subject_public_key
            .data[..],
        &point[..]
    );
    assert!(matches!(
        csr::der(&mut chip, Slot::DEVICE, ""),
        Err(csr::CsrError::Name)
    ));
    assert!(matches!(
        csr::der(&mut chip, Slot::DEVICE, &"x".repeat(65)),
        Err(csr::CsrError::Name)
    ));
}

#[test]
fn a_flash_key_survives_its_bytes_and_signs_the_same() {
    let mut a = FlashKey::empty(OsRng);
    assert!(a.public_key(Slot::DEVICE).is_err());
    a.generate_key(Slot::DEVICE).unwrap();
    assert!(a.generate_key(Slot::DEVICE).is_err(), "never replaced");
    let mut b = FlashKey::load(&a.secret_bytes().unwrap(), OsRng).unwrap();
    assert_eq!(
        a.public_key(Slot::DEVICE).unwrap(),
        b.public_key(Slot::DEVICE).unwrap()
    );
    assert_eq!(
        a.sign(Slot::DEVICE, b"m").unwrap(),
        b.sign(Slot::DEVICE, b"m").unwrap(),
        "RFC 6979"
    );
    assert!(a.public_key(Slot(1)).is_err());
}

#[test]
fn install_takes_only_this_boards_certificate_from_its_ca() {
    let mesh = ca("mesh");
    let other = ca("other");
    let mut chip = FlashKey::empty(OsRng);
    chip.generate_key(Slot::DEVICE).unwrap();
    let point = csr::point(&mut chip, Slot::DEVICE).unwrap();
    let good = enrol(&mesh, &mut chip, CN);
    let r = "tls/mesh.example:443";

    let id = Identity::install(&body(r, &good, &mesh.pem), CN, &point).unwrap();
    assert_eq!(id.endpoint(), ("mesh.example", 443));
    let mut rec = vec![0u8; middleware::mtls_lite::identity::MAX_RECORD];
    let n = id.encode(&mut rec).unwrap();
    assert_eq!(Identity::decode(&rec[..n]).unwrap(), id);

    let err = |b: Vec<u8>, cn: &str| Identity::install(&b, cn, &point).unwrap_err();
    assert_eq!(
        err(body(r, &good, &mesh.pem), "kd240-ffffffffffffffff"),
        IdentityError::WrongName
    );
    let mut other_chip = FlashKey::empty(OsRng);
    other_chip.generate_key(Slot::DEVICE).unwrap();
    let someone_elses = enrol(&mesh, &mut other_chip, CN);
    assert_eq!(
        err(body(r, &someone_elses, &mesh.pem), CN),
        IdentityError::WrongKey
    );
    assert!(
        matches!(
            err(body(r, &good, &other.pem), CN),
            IdentityError::LeafSignature(_)
        ),
        "not signed by this CA"
    );
    let (server_cert, _) = leaf(&mesh, CN, &["x"], ExtendedKeyUsagePurpose::ServerAuth);
    assert!(matches!(
        err(body(r, &server_cert, &mesh.pem), CN),
        IdentityError::WrongKey | IdentityError::WrongUse
    ));
    let (not_ca, _) = leaf(&mesh, "mesh", &[], ExtendedKeyUsagePurpose::ClientAuth);
    assert!(
        err(body(r, &good, &not_ca), CN) != IdentityError::Format,
        "a leaf as the CA is refused"
    );
    assert_eq!(
        err(body("tcp/mesh.example:443", &good, &mesh.pem), CN),
        IdentityError::Router
    );
    assert_eq!(
        err(format!("router={r}\n{good}").into_bytes(), CN),
        IdentityError::Format,
        "no CA"
    );
    assert_eq!(err(b"garbage".to_vec(), CN), IdentityError::Format);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_board_joins_the_mtls_router_and_publishes_through_it() {
    let dir = tempdir("ok");
    let mesh = ca("mesh");
    let server = leaf(
        &mesh,
        "mesh-router",
        &["localhost"],
        ExtendedKeyUsagePurpose::ServerAuth,
    );
    let (router, port) = router(&dir, &mesh.pem, &server).await;

    let sub = router.declare_subscriber("app/telemetry/**").await.unwrap();
    let (mut chip, id, _) = board(&mesh);

    let tcp = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let (mut rb, mut wb) = (vec![0u8; RECORD_BUF], vec![0u8; RECORD_BUF]);
    let mut tls: TlsConnection<'_, Tcp, Suite> = TlsConnection::new(Tcp(tcp), &mut rb, &mut wb);
    let config = TlsConfig::new().with_server_name("localhost");
    let provider: MeshProvider<'_, _, _, NoClock> = MeshProvider::new(&id, &mut chip, OsRng);
    tokio::time::timeout(STEP, tls.open(TlsContext::new(&config, provider)))
        .await
        .unwrap()
        .expect("TLS 1.3 with client cert");

    let mut zid = [9u8; 16];
    zid[0] = 0x4c;
    let mut lite: ZenohLite<_, TokioClock> = ZenohLite::new(
        tls,
        TokioClock(Instant::now()),
        Config::new(Zid::new(zid).unwrap()),
    );
    tokio::time::timeout(STEP, lite.open())
        .await
        .unwrap()
        .expect("zenoh over TLS");
    let key = Key::from_static("app/telemetry/kd240/temp");
    let mut got = None;
    for _ in 0..20 {
        lite.publish(key, b"21.5").await.expect("publish");
        if let Ok(Ok(s)) = tokio::time::timeout(Duration::from_millis(250), sub.recv_async()).await
        {
            got = Some((s.key_expr().to_string(), s.payload().to_bytes().to_vec()));
            break;
        }
    }
    assert_eq!(
        got,
        Some(("app/telemetry/kd240/temp".into(), b"21.5".to_vec()))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_board_refuses_a_router_it_should_not_trust() {
    let mesh = ca("mesh");
    let other = ca("other");
    let (mut chip, id, _) = board(&mesh);

    // The router's certificate is from another CA.
    let d = tempdir("other-ca");
    let (_r, port) = router(
        &d,
        &other.pem,
        &leaf(
            &other,
            "r",
            &["localhost"],
            ExtendedKeyUsagePurpose::ServerAuth,
        ),
    )
    .await;

    let e = handshake(port, &id, &mut chip, "localhost")
        .await
        .unwrap_err();
    assert!(e.starts_with("tls"), "{e}");

    // The right CA, but the router is not who the board dials.
    let d = tempdir("name");
    let (_r, port) = router(
        &d,
        &mesh.pem,
        &leaf(
            &mesh,
            "r",
            &["localhost"],
            ExtendedKeyUsagePurpose::ServerAuth,
        ),
    )
    .await;

    let e = handshake(port, &id, &mut chip, "mesh.example")
        .await
        .unwrap_err();
    assert!(e.starts_with("tls"), "{e}");
    assert_eq!(
        handshake(port, &id, &mut chip, "localhost").await,
        Ok(()),
        "the same router, by its name"
    );

    // A client certificate from the mesh CA, posing as the router.
    let d = tempdir("client-as-server");
    let (_r, port) = router(
        &d,
        &mesh.pem,
        &leaf(
            &mesh,
            "localhost",
            &["localhost"],
            ExtendedKeyUsagePurpose::ClientAuth,
        ),
    )
    .await;

    let e = handshake(port, &id, &mut chip, "localhost")
        .await
        .unwrap_err();
    assert!(e.starts_with("tls"), "{e}");
}

/// A leaf for `cn`, signed by `by` (a non-CA certificate's key): what an
/// enrolled device could forge with its own key.
fn forged_by(
    by_params: CertificateParams,
    by_key: KeyPair,
    cn: &str,
    dns: &[&str],
) -> (String, String) {
    let issuer = Issuer::new(by_params, by_key);
    let key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
    let mut p =
        CertificateParams::new(dns.iter().map(|d| d.to_string()).collect::<Vec<_>>()).unwrap();
    p.distinguished_name.push(DnType::CommonName, cn);
    p.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    (
        p.signed_by(&key, &issuer).unwrap().pem(),
        key.serialize_pem(),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_enrolled_device_cannot_forge_a_router_with_its_own_key() {
    let mesh = ca("mesh");
    let (mut chip, id, _) = board(&mesh);
    // A tool's client certificate from the mesh CA: valid, but not a CA.
    let tool_key = KeyPair::generate_for(&PKCS_ECDSA_P256_SHA256).unwrap();
    let mut tool = CertificateParams::new(vec![]).unwrap();
    tool.distinguished_name
        .push(DnType::CommonName, "tool-mallory");
    tool.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
    let tool_pem = tool.signed_by(&tool_key, &mesh.issuer).unwrap().pem();
    // With its key it signs a "router" certificate, and serves the chain
    // [forged router, its own certificate].
    let (forged, forged_key) = forged_by(tool, tool_key, "localhost", &["localhost"]);
    let d = tempdir("forged-chain");
    let (_r, port) = router(&d, &mesh.pem, &(format!("{forged}{tool_pem}"), forged_key)).await;

    let e = handshake(port, &id, &mut chip, "localhost")
        .await
        .unwrap_err();
    assert!(e.starts_with("tls"), "{e}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_router_may_send_the_mesh_ca_after_its_certificate() {
    let mesh = ca("mesh");
    let (mut chip, id, _) = board(&mesh);
    let (cert, key) = leaf(
        &mesh,
        "r",
        &["localhost"],
        ExtendedKeyUsagePurpose::ServerAuth,
    );
    let d = tempdir("with-ca");
    let (_r, port) = router(&d, &mesh.pem, &(format!("{cert}{}", mesh.pem), key)).await;

    assert_eq!(handshake(port, &id, &mut chip, "localhost").await, Ok(()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_router_refuses_a_board_from_another_ca() {
    let mesh = ca("mesh");
    let other = ca("other");
    let d = tempdir("board-ca");
    let (_r, port) = router(
        &d,
        &mesh.pem,
        &leaf(
            &mesh,
            "r",
            &["localhost"],
            ExtendedKeyUsagePurpose::ServerAuth,
        ),
    )
    .await;

    // The board trusts the mesh CA, but its own certificate is from another.
    let mut chip = FlashKey::empty(OsRng);
    chip.generate_key(Slot::DEVICE).unwrap();
    let cert = enrol(&other, &mut chip, CN);
    let point = csr::point(&mut chip, Slot::DEVICE).unwrap();
    // Build the identity directly: install would refuse a chain whose CA did not sign it.
    let _ = point;
    let mut id = board(&mesh).1;
    let der = x509_der(&cert);
    id.cert = heapless::Vec::from_slice(&der).unwrap();
    assert!(
        handshake(port, &id, &mut chip, "localhost").await.is_err(),
        "no session for a foreign board"
    );
}

fn x509_der(pem: &str) -> Vec<u8> {
    let b64: String = pem.lines().filter(|l| !l.starts_with("-----")).collect();
    let mut out = vec![0u8; b64.len()];
    let n = middleware::mtls_lite::pem::decode_base64(b64.as_bytes(), &mut out).unwrap();
    out.truncate(n);
    out
}

fn tempdir(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!(
        "mtls-lite-{}-{name}-{}",
        std::process::id(),
        rand_core::RngCore::next_u32(&mut OsRng)
    ));
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// The three-layer chain against a real router: the board trusts the root
/// alone and is given its certificate and the issuing CA; the router
/// presents its own certificate and the issuing CA, and trusts both the
/// root and the issuing CA, so the board's leaf alone verifies there.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_board_joins_the_router_through_the_issuing_ca_under_the_root() {
    let root = root("mesh root");
    let issuing = issuing_ca("zenoh CA", &root);
    let server = leaf(
        &issuing,
        "mesh-router",
        &["localhost"],
        ExtendedKeyUsagePurpose::ServerAuth,
    );
    let d = tempdir("three-layer");
    let (_r, port) = router(
        &d,
        &format!("{}{}", root.pem, issuing.pem),
        &(format!("{}{}", server.0, issuing.pem), server.1),
    )
    .await;

    let mut chip = FlashKey::empty(OsRng);
    chip.generate_key(Slot::DEVICE).unwrap();
    let cert = enrol(&issuing, &mut chip, CN);
    let point = csr::point(&mut chip, Slot::DEVICE).unwrap();
    let body = format!(
        "router=tls/localhost:7447\n{cert}{}{}",
        issuing.pem, root.pem
    );
    let id = Identity::install(body.as_bytes(), CN, &point).expect("the three-layer chain");
    assert_eq!(
        &id.ca[..],
        &x509_der(&root.pem)[..],
        "the anchor is the root"
    );
    assert_eq!(handshake(port, &id, &mut chip, "localhost").await, Ok(()));
}
