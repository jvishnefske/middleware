//! `mwctl enroll`: a mesh certificate for a key on this machine, through the
//! admin server (feature `auth`).
//!
//! One command does what the mesh's enrolment needs, in the order that keeps
//! the private key where it is:
//!
//! 1. a certificate request for the key ([`crate::csr`]: a key file or a
//!    PKCS#11 token; the key itself never leaves),
//! 2. a bearer token for the owner's sign-in — the same code path as
//!    `mwctl auth token` ([`crate::auth::access_token`]), so the sign-in is
//!    the gate on who may enrol,
//! 3. `POST $MW_ADMIN_URL/api/enroll` with the request, the name and the
//!    profile, and
//! 4. the answer written beside the key: `cert`, `ca` and `serial`.
//!
//! `cert` is the chain the holder presents -- its own certificate, then every
//! CA certificate the server sent -- and `ca` is what the server says to
//! trust. With the mesh's three layers (`docs/pki-three-layer.md`) the
//! server's CA file is the issuing CA and then the root, so `cert` becomes
//! leaf, issuing CA, root: a verifier that trusts the root alone can still
//! build the path, because the intermediate is in the chain presented to it.
//! That is the layout `mwctl --zenoh-tls-dir`, a board's `MW_ZENOH_TLS_DIR`
//! read.
//!
//! The request and its `request_id` are kept in the output directory, so a
//! retry after a lost answer sends the same bytes under the same id and the
//! server hands back the certificate it already issued instead of signing a
//! second one. Nothing here prints the token or the key, and no error
//! message carries either.

use crate::auth;
use crate::csr::{self, dns_name_ok, write_private};
use crate::error::Error;
use crate::sign::SignError;
use middleware::secure_chip::SecureChip;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// The admin server to enrol with, e.g. `https://admin.vishnefske.com`.
pub const ENV_ADMIN_URL: &str = "MW_ADMIN_URL";
/// The endpoint on that server.
pub const PATH: &str = "/api/enroll";
/// The file in the output directory that keeps the request's id.
pub const REQUEST_ID_FILE: &str = "request-id";
/// The file that keeps the request itself.
pub const CSR_FILE: &str = "csr";
/// The longest answer read from the server (certificates are ~1 kB).
const MAX_ANSWER: usize = 64 * 1024;

/// What kind of certificate to ask for. The server decides what each one
/// may carry; these names are its vocabulary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    /// A board: `kd240-<16 hex digits>`, clientAuth.
    Node,
    /// An operator: `tool-<id>`, clientAuth.
    Tool,
    /// The mesh router: serverAuth and the DNS names it is reached by, both
    /// of which the server allows only from its own list.
    Router,
}

impl Profile {
    /// The word on the wire and on the command line.
    pub const fn as_str(self) -> &'static str {
        match self {
            Profile::Node => "node",
            Profile::Tool => "tool",
            Profile::Router => "router",
        }
    }

    /// The profile `word` names.
    pub fn parse(word: &str) -> Option<Profile> {
        match word {
            "node" => Some(Profile::Node),
            "tool" => Some(Profile::Tool),
            "router" => Some(Profile::Router),
            _ => None,
        }
    }

    /// Whether `cn` is a name of this profile. The same rule as `mw-pki`'s
    /// (`client_cn_ok`) and the admin server's, checked here so a name it
    /// would refuse never costs a sign-in round trip — and so the mistake is
    /// named on the spot.
    pub fn cn_ok(self, cn: &str) -> bool {
        let lower_alnum = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
        match self {
            Profile::Node => cn.strip_prefix("kd240-").is_some_and(|id| {
                id.len() == 16
                    && id
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            }),
            Profile::Tool => cn.strip_prefix("tool-").is_some_and(|id| {
                let b = id.as_bytes();
                (1..=63).contains(&b.len())
                    && lower_alnum(b[0])
                    && !id.ends_with('-')
                    && !id.contains("--")
                    && b.iter().all(|&c| lower_alnum(c) || c == b'-')
            }),
            // The router is named by the endpoint operators connect to, and
            // the server's own allowlist says which names it issues.
            Profile::Router => dns_name_ok(cn),
        }
    }

    /// What a name of this profile looks like, for an error message.
    pub const fn cn_shape(self) -> &'static str {
        match self {
            Profile::Node => "kd240-<16 lowercase hex digits>",
            Profile::Tool => {
                "tool-<id>, the id 1 to 63 of [a-z0-9-] starting with [a-z0-9], no trailing or doubled dash"
            }
            Profile::Router => "the DNS name operators connect to, e.g. mesh.updates.example.com",
        }
    }
}

/// What to enrol.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// Which kind of certificate.
    pub profile: Profile,
    /// The certificate's common name.
    pub cn: String,
    /// The DNS names it must be valid for (a router's SANs).
    pub dns: Vec<String>,
    /// Where the key is and the answer goes.
    pub out_dir: PathBuf,
    /// The admin server's base URL.
    pub url: String,
}

/// What enrolment produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issued {
    /// The certificate's serial number, as the server reported it.
    pub serial: String,
    /// How many certificates the written chain (`cert`) holds: 2 under one
    /// CA, 3 once the issuing CA is itself certified by the offline root.
    pub certificates: usize,
    /// The request's id, which a retry reuses.
    pub request_id: String,
    /// The files written, in the order they were written.
    pub files: Vec<PathBuf>,
}

fn refuse(message: impl Into<String>) -> Error {
    Error::Enroll {
        message: message.into(),
        denied: false,
    }
}

/// `req` with nothing left that can be checked without the network. Called
/// before the key is touched and before a token is asked for.
pub fn check(req: &Request) -> Result<(), Error> {
    if !req.profile.cn_ok(&req.cn) {
        return Err(refuse(format!(
            "'{}' is not a {} name: {}",
            req.cn,
            req.profile.as_str(),
            req.profile.cn_shape()
        )));
    }
    if let Some(bad) = req.dns.iter().find(|n| !dns_name_ok(n)) {
        return Err(refuse(format!("'{bad}' is not a DNS name")));
    }
    match req.profile {
        Profile::Router if req.dns.is_empty() => {
            return Err(refuse(
                "a router certificate needs the names it is reached by: pass --dns <NAME>"
                    .to_owned(),
            ));
        }
        // A client certificate is matched by its CN, not by a name in it.
        Profile::Node | Profile::Tool if !req.dns.is_empty() => {
            return Err(refuse(format!(
                "--dns applies to --profile router; a {} certificate carries no DNS name",
                req.profile.as_str()
            )));
        }
        _ => {}
    }
    auth::check_url(&req.url).map_err(refuse)?;
    Ok(())
}

/// The output directory, made (mode 0700) if it is missing. Refused when it
/// is a symlink or writable by the group or others: the key beside the
/// certificate lives there.
fn out_dir(path: &Path) -> Result<(), Error> {
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    b.create(path).map_err(Error::File)?;
    let meta = std::fs::symlink_metadata(path).map_err(Error::File)?;
    if meta.file_type().is_symlink() {
        return Err(refuse(format!(
            "{} is a symlink; enrolment needs a real directory",
            path.display()
        )));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode() & 0o777;
        if mode & 0o022 != 0 {
            return Err(refuse(format!(
                "{} is writable by the group or others (mode {mode:o}); run: chmod 700 {}",
                path.display(),
                path.display()
            )));
        }
    }
    Ok(())
}

/// A version-4 UUID from the operating system's randomness, lowercase and
/// hyphenated: what the server's `request_id` must look like.
fn uuid4() -> Result<String, Error> {
    use std::io::Read as _;
    let mut b = [0u8; 16];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut r| r.read_exact(&mut b))
        .map_err(Error::File)?;
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let hex: String = b.iter().map(|x| format!("{x:02x}")).collect();
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    ))
}

/// Whether `s` is a lowercase hyphenated UUID, as the server requires.
fn uuid_ok(s: &str) -> bool {
    let groups = [8, 4, 4, 4, 12];
    let parts: Vec<&str> = s.split('-').collect();
    parts.len() == groups.len()
        && parts.iter().zip(groups).all(|(p, n)| {
            p.len() == n
                && p.bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
}

/// The contents of `path` if it is there, trimmed.
fn kept(path: &Path) -> Result<Option<String>, Error> {
    match std::fs::read_to_string(path) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error::File(e)),
    }
}

/// The request's id: the one already in `dir`, or a new one written there.
/// It is what makes a retry idempotent, so it outlives this run.
fn request_id(dir: &Path) -> Result<String, Error> {
    let path = dir.join(REQUEST_ID_FILE);
    if let Some(text) = kept(&path)? {
        let id = text.trim().to_owned();
        if !uuid_ok(&id) {
            return Err(refuse(format!(
                "{} does not hold a request id; remove it to start a new enrolment",
                path.display()
            )));
        }
        return Ok(id);
    }
    let id = uuid4()?;
    write_private(&path, format!("{id}\n").as_bytes())?;
    Ok(id)
}

/// The request for the key in `chip`: the one already in `dir`, or a new one
/// written there. A retry must send the **same** bytes, because the server
/// matches a repeated `request_id` against the request it signed; a fresh
/// signature over the same name would be a different request to it.
fn request_pem<C: SecureChip<Error = SignError> + ?Sized>(
    dir: &Path,
    chip: &mut C,
    cn: &str,
    dns: &[String],
) -> Result<String, Error> {
    let path = dir.join(CSR_FILE);
    if let Some(text) = kept(&path)? {
        if text.contains("BEGIN CERTIFICATE REQUEST") {
            return Ok(text);
        }
        return Err(refuse(format!(
            "{} is not a certificate request; remove it to make a new one",
            path.display()
        )));
    }
    let pem = csr::pem(chip, cn, dns)?;
    write_private(&path, pem.as_bytes())?;
    Ok(pem)
}

/// `bytes` at `path`, mode 0600, replacing what is there. Used for what the
/// server answered: a retry writes the same certificate again.
fn write_answer(path: &Path, bytes: &[u8]) -> Result<(), Error> {
    if std::fs::symlink_metadata(path).is_ok() {
        std::fs::remove_file(path).map_err(Error::File)?;
    }
    write_private(path, bytes)
}

/// Whether `pem` is one or more certificates and nothing else.
fn certificates_ok(pem: &str) -> bool {
    let text = pem.trim();
    text.starts_with("-----BEGIN CERTIFICATE-----")
        && text.ends_with("-----END CERTIFICATE-----")
        && text.matches("-----BEGIN CERTIFICATE-----").count()
            == text.matches("-----END CERTIFICATE-----").count()
}

/// The body of the POST, for the server and for the tests.
pub fn body(req: &Request, pem: &str, request_id: &str) -> Value {
    let mut map = json!({
        "profile": req.profile.as_str(),
        "cn": req.cn,
        "csr": pem,
        "request_id": request_id,
    });
    if !req.dns.is_empty() {
        map["dns"] = json!(req.dns);
    }
    map
}

/// The sentence for an answer that is not a certificate. The server's own
/// `error` field is used when it sent one; it never contains a token.
fn server_error(status: u16, answer: &Value) -> Error {
    let said = answer["error"].as_str().unwrap_or("").trim();
    let message = match (status, said) {
        (401 | 403, "") => "the admin server refused this sign-in".to_owned(),
        (_, "") => format!("the admin server answered HTTP {status}"),
        (_, said) => format!("the admin server refused: {said}"),
    };
    Error::Enroll {
        message: match status {
            401 => format!("{message} (sign in again: `mwctl auth login`)"),
            429 => format!("{message} (too many attempts; wait a minute)"),
            503 => format!("{message} (enrolment is not configured there yet)"),
            _ => message,
        },
        denied: matches!(status, 401 | 403),
    }
}

/// The certificate in a successful answer, written into `dir`. Returns the
/// serial, how many certificates the chain holds, and the files written.
fn keep(dir: &Path, answer: &Value) -> Result<(String, usize, Vec<PathBuf>), Error> {
    let field = |k: &str| {
        answer[k]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| refuse(format!("the admin server's answer has no {k}")))
    };
    let certificate = field("certificate")?;
    let ca = field("ca")?;
    let serial = answer["serial"].as_str().unwrap_or("unknown").to_owned();
    for (what, pem) in [("certificate", certificate), ("ca", ca)] {
        if !certificates_ok(pem) {
            return Err(refuse(format!(
                "the admin server's {what} is not a PEM certificate"
            )));
        }
    }
    // `cert` is the chain a TLS stack presents: the leaf, then every CA
    // certificate the server sent -- which under the three layers is the
    // issuing CA and the root, and the intermediate is the one a verifier
    // trusting only the root cannot do without (docs/pki-three-layer.md).
    let chain = format!("{}\n{}\n", certificate.trim_end(), ca.trim_end());
    let certificates = chain.matches("-----BEGIN CERTIFICATE-----").count();
    let root = format!("{}\n", ca.trim_end());
    let line = format!("{serial}\n");
    let mut files = Vec::new();
    for (name, text) in [("cert", &chain), ("ca", &root), ("serial", &line)] {
        let path = dir.join(name);
        write_answer(&path, text.as_bytes())?;
        files.push(path);
    }
    Ok((serial, certificates, files))
}

/// Enrols `req`'s name for the key in `chip`. `token` hands out the bearer
/// token (`mwctl auth token`'s code path); it is called only once every
/// local check has passed, and its value is never printed or stored.
pub fn run<C: SecureChip<Error = SignError> + ?Sized>(
    req: &Request,
    chip: &mut C,
    token: &mut dyn FnMut() -> Result<String, String>,
) -> Result<Issued, Error> {
    check(req)?;
    out_dir(&req.out_dir)?;
    let request_id = request_id(&req.out_dir)?;
    let pem = request_pem(&req.out_dir, chip, &req.cn, &req.dns)?;
    let bearer = token().map_err(refuse)?;
    let url = format!("{}{PATH}", req.url.trim_end_matches('/'));
    let (status, answer) = post(&url, &bearer, &body(req, &pem, &request_id))?;
    if !(200..300).contains(&status) {
        return Err(server_error(status, &answer));
    }
    let (serial, certificates, files) = keep(&req.out_dir, &answer)?;
    Ok(Issued {
        serial,
        certificates,
        request_id,
        files,
    })
}

/// The POST itself: the status and the answer's JSON (`Null` when it is not
/// JSON). Transport errors never carry the URL's query or the token.
fn post(url: &str, bearer: &str, body: &Value) -> Result<(u16, Value), Error> {
    let client = auth::client().map_err(refuse)?;
    let resp = client
        .post(url)
        .header(reqwest::header::AUTHORIZATION, format!("Bearer {bearer}"))
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header(reqwest::header::ACCEPT, "application/json")
        .body(serde_json::to_vec(body).unwrap_or_default())
        .send()
        .map_err(|e| refuse(format!("{url}: {}", e.without_url())))?;
    let status = resp.status().as_u16();
    let bytes = resp
        .bytes()
        .map_err(|e| refuse(format!("{url}: {}", e.without_url())))?;
    if bytes.len() > MAX_ANSWER {
        return Err(refuse(format!(
            "{url} answered {} bytes, more than enrolment reads",
            bytes.len()
        )));
    }
    Ok((
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::csr::FileKey;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mwctl-enroll-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    /// A stub of the admin server's `/api/enroll`: records every request it
    /// is given, and answers as it is told to.
    struct Admin {
        url: String,
        seen: Arc<Mutex<Vec<(String, Value)>>>,
    }

    impl Admin {
        /// `answers` is consumed one per request: (status, body).
        fn start(answers: Vec<(u16, Value)>) -> Admin {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
            let seen = Arc::new(Mutex::new(Vec::new()));
            let log = seen.clone();
            std::thread::spawn(move || {
                let mut answers = answers.into_iter();
                for stream in listener.incoming() {
                    let Ok(mut s) = stream else { continue };
                    let mut r = BufReader::new(s.try_clone().unwrap());
                    let mut line = String::new();
                    r.read_line(&mut line).unwrap();
                    let path = line.split_whitespace().nth(1).unwrap_or("").to_owned();
                    let mut len = 0;
                    let mut bearer = String::new();
                    loop {
                        let mut h = String::new();
                        r.read_line(&mut h).unwrap();
                        if h == "\r\n" || h.is_empty() {
                            break;
                        }
                        let lower = h.to_ascii_lowercase();
                        if let Some(v) = lower.strip_prefix("content-length:") {
                            len = v.trim().parse().unwrap();
                        }
                        if lower.starts_with("authorization:") {
                            bearer = h.split_once(':').unwrap().1.trim().to_owned();
                        }
                    }
                    let mut body = vec![0; len];
                    r.read_exact(&mut body).unwrap();
                    let json: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                    log.lock().unwrap().push((format!("{path} {bearer}"), json));
                    let (code, out) = answers.next().unwrap_or((500, Value::Null));
                    let text = out.to_string();
                    let _ = write!(
                        s,
                        "HTTP/1.1 {code} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{text}",
                        text.len()
                    );
                }
            });
            Admin { url, seen }
        }

        fn requests(&self) -> Vec<(String, Value)> {
            self.seen.lock().unwrap().clone()
        }
    }

    const LEAF: &str = "-----BEGIN CERTIFICATE-----\nbGVhZg==\n-----END CERTIFICATE-----";
    const ROOT: &str = "-----BEGIN CERTIFICATE-----\ncm9vdA==\n-----END CERTIFICATE-----";

    fn issued() -> Value {
        json!({ "certificate": LEAF, "ca": ROOT, "serial": "0a0b0c" })
    }

    fn a_request(dir: &Path, url: &str) -> Request {
        Request {
            profile: Profile::Node,
            cn: "kd240-0a1b2c3d4e5f6071".into(),
            dns: Vec::new(),
            out_dir: dir.to_path_buf(),
            url: url.to_owned(),
        }
    }

    /// The key the operator made first (`mwctl key new --p256`), in a
    /// directory they made private, as the help tells them to.
    fn a_key(dir: &Path) -> FileKey {
        let mut b = std::fs::DirBuilder::new();
        b.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
        b.create(dir).unwrap();
        FileKey::create(&dir.join("id.key")).unwrap().0
    }

    fn token() -> impl FnMut() -> Result<String, String> {
        || Ok("secret-access-token".to_owned())
    }

    #[test]
    fn a_node_enrols_and_the_answer_is_written_beside_the_key() {
        let dir = tmp("node");
        let admin = Admin::start(vec![(200, issued())]);
        let mut key = a_key(&dir);
        let req = a_request(&dir, &admin.url);
        let out = run(&req, &mut key, &mut token()).unwrap();

        assert_eq!(out.serial, "0a0b0c");
        assert_eq!(out.certificates, 2, "leaf and the one CA above it");
        assert!(uuid_ok(&out.request_id), "{}", out.request_id);
        let names: Vec<_> = out
            .files
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["cert", "ca", "serial"]);
        // `cert` is the chain: the leaf, then the CA.
        let cert = std::fs::read_to_string(dir.join("cert")).unwrap();
        assert_eq!(cert, format!("{LEAF}\n{ROOT}\n"));
        assert_eq!(
            std::fs::read_to_string(dir.join("ca")).unwrap(),
            format!("{ROOT}\n")
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("serial")).unwrap(),
            "0a0b0c\n"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for name in ["cert", "ca", "serial", "csr", "request-id"] {
                let mode = std::fs::metadata(dir.join(name))
                    .unwrap()
                    .permissions()
                    .mode();
                assert_eq!(mode & 0o777, 0o600, "{name}");
            }
            assert_eq!(
                std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }

        // What the server was sent: the bearer token, the profile, the name,
        // the request, and the id that a retry repeats.
        let seen = admin.requests();
        assert_eq!(seen.len(), 1);
        let (head, body) = &seen[0];
        assert_eq!(head, "/api/enroll Bearer secret-access-token");
        assert_eq!(body["profile"], "node");
        assert_eq!(body["cn"], "kd240-0a1b2c3d4e5f6071");
        assert_eq!(body["request_id"], out.request_id);
        assert!(body["dns"].is_null(), "a node asks for no DNS name");
        assert!(
            body["csr"]
                .as_str()
                .unwrap()
                .starts_with("-----BEGIN CERTIFICATE REQUEST-----"),
            "the request itself"
        );
        // And the key never went anywhere near it.
        assert!(!body.to_string().contains("PRIVATE"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_three_layer_chain_is_written_whole() {
        // What the admin server answers once the issuing CA is itself
        // certified: `ca` is the issuing CA and then the root
        // (docs/pki-three-layer.md), so the chain the holder presents is
        // three certificates deep and the intermediate is in it.
        let dir = tmp("three");
        const ISSUING: &str =
            "-----BEGIN CERTIFICATE-----\naXNzdWluZw==\n-----END CERTIFICATE-----";
        let admin = Admin::start(vec![(
            200,
            json!({ "certificate": LEAF, "ca": format!("{ISSUING}\n{ROOT}"), "serial": "01" }),
        )]);
        let mut key = a_key(&dir);
        let out = run(&a_request(&dir, &admin.url), &mut key, &mut token()).unwrap();
        assert_eq!(out.certificates, 3, "leaf, issuing CA, root");
        assert_eq!(
            std::fs::read_to_string(dir.join("cert")).unwrap(),
            format!("{LEAF}\n{ISSUING}\n{ROOT}\n")
        );
        assert_eq!(
            std::fs::read_to_string(dir.join("ca")).unwrap(),
            format!("{ISSUING}\n{ROOT}\n"),
            "the trust file is what the server said to trust"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_retry_sends_the_same_request_under_the_same_id() {
        let dir = tmp("retry");
        // The first answer is lost (502), the second succeeds.
        let admin = Admin::start(vec![(502, Value::Null), (200, issued())]);
        let mut key = a_key(&dir);
        let req = a_request(&dir, &admin.url);
        let first = run(&req, &mut key, &mut token()).unwrap_err();
        assert!(first.to_string().contains("502"), "{first}");
        assert!(!dir.join("cert").exists(), "nothing written for a failure");
        let out = run(&req, &mut key, &mut token()).unwrap();

        let seen = admin.requests();
        assert_eq!(seen.len(), 2);
        assert_eq!(
            seen[0].1["request_id"], seen[1].1["request_id"],
            "one enrolment, one id"
        );
        assert_eq!(seen[0].1["request_id"], out.request_id);
        assert_eq!(
            seen[0].1["csr"], seen[1].1["csr"],
            "the same bytes: a second signature would be a different request to the server"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_router_profile_asks_for_its_names() {
        let dir = tmp("router");
        let admin = Admin::start(vec![(200, issued())]);
        let mut key = a_key(&dir);
        let req = Request {
            profile: Profile::Router,
            cn: "mesh.updates.example.com".into(),
            dns: vec![
                "mesh.updates.example.com".into(),
                "updates-zenohd.vishnefske.svc.cluster.local".into(),
            ],
            ..a_request(&dir, &admin.url)
        };
        run(&req, &mut key, &mut token()).unwrap();
        let body = &admin.requests()[0].1;
        assert_eq!(body["profile"], "router");
        assert_eq!(body["dns"], json!(req.dns));
        assert_eq!(body["cn"], "mesh.updates.example.com");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_name_the_server_would_refuse_costs_no_round_trip() {
        let dir = tmp("names");
        let admin = Admin::start(vec![(200, issued())]);
        let mut key = a_key(&dir);
        let mut never = || -> Result<String, String> { panic!("a token was asked for") };

        let bad = |profile: Profile, cn: &str, dns: Vec<String>| Request {
            profile,
            cn: cn.into(),
            dns,
            ..a_request(&dir, &admin.url)
        };
        for (req, want) in [
            (bad(Profile::Node, "kd240-0a1b", vec![]), "kd240-<16"),
            (bad(Profile::Node, "tool-laptop", vec![]), "kd240-<16"),
            (bad(Profile::Tool, "tool-a--b", vec![]), "doubled dash"),
            (bad(Profile::Tool, "tool-a-", vec![]), "doubled dash"),
            (bad(Profile::Tool, "tool-Laptop", vec![]), "doubled dash"),
            (
                bad(Profile::Tool, "kd240-0a1b2c3d4e5f6071", vec![]),
                "tool-<id>",
            ),
            (bad(Profile::Router, "mesh.example", vec![]), "--dns"),
            (
                bad(Profile::Router, "mesh.example", vec!["not a name".into()]),
                "not a DNS name",
            ),
            (
                bad(
                    Profile::Node,
                    "kd240-0a1b2c3d4e5f6071",
                    vec!["x.example".into()],
                ),
                "--dns applies to --profile router",
            ),
        ] {
            let e = run(&req, &mut key, &mut never).unwrap_err().to_string();
            assert!(e.contains(want), "{e} (wanted {want})");
        }
        assert!(admin.requests().is_empty(), "nothing was sent");
        // And the good names are good.
        for (profile, cn) in [
            (Profile::Node, "kd240-0a1b2c3d4e5f6071"),
            (Profile::Tool, "tool-laptop"),
            (Profile::Tool, "tool-7"),
            (Profile::Tool, "tool-a-1"),
            (Profile::Router, "mesh.updates.vishnefske.com"),
        ] {
            assert!(profile.cn_ok(cn), "{cn}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_refusal_is_told_apart_from_a_failure() {
        let dir = tmp("refused");
        let admin = Admin::start(vec![
            (403, json!({ "error": "this account may not enrol boards" })),
            (401, Value::Null),
            (
                429,
                json!({ "error": "too many enrolment attempts; wait a minute" }),
            ),
            (
                503,
                json!({ "error": "enrolment is not configured on this server" }),
            ),
            (200, json!({ "ca": ROOT })),
        ]);
        let mut key = a_key(&dir);
        let req = a_request(&dir, &admin.url);

        let e = run(&req, &mut key, &mut token()).unwrap_err();
        assert_eq!(e.exit_status(), 4, "refused by policy");
        assert!(e.to_string().contains("may not enrol"), "{e}");
        let e = run(&req, &mut key, &mut token()).unwrap_err();
        assert_eq!(e.exit_status(), 4);
        assert!(e.to_string().contains("auth login"), "{e}");
        let e = run(&req, &mut key, &mut token()).unwrap_err();
        assert_eq!(
            e.exit_status(),
            1,
            "a rate limit is not a refusal of the name"
        );
        assert!(e.to_string().contains("wait a minute"), "{e}");
        let e = run(&req, &mut key, &mut token()).unwrap_err();
        assert!(e.to_string().contains("not configured"), "{e}");
        let e = run(&req, &mut key, &mut token()).unwrap_err();
        assert!(e.to_string().contains("no certificate"), "{e}");
        assert!(!dir.join("cert").exists());
        // No message carries the token.
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_answer_that_is_not_a_certificate_is_not_written() {
        let dir = tmp("junk");
        let admin = Admin::start(vec![(
            200,
            json!({ "certificate": "-----BEGIN PRIVATE KEY-----\nx\n-----END PRIVATE KEY-----", "ca": ROOT }),
        )]);
        let mut key = a_key(&dir);
        let e = run(&a_request(&dir, &admin.url), &mut key, &mut token()).unwrap_err();
        assert!(e.to_string().contains("not a PEM certificate"), "{e}");
        assert!(!dir.join("cert").exists());
        assert!(
            certificates_ok(&format!("{LEAF}\n{ROOT}\n")),
            "a chain is fine"
        );
        assert!(!certificates_ok("-----BEGIN CERTIFICATE-----\nx\n"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_kept_request_id_must_be_one() {
        let dir = tmp("badid");
        let mut key = a_key(&dir);
        std::fs::write(dir.join(REQUEST_ID_FILE), "../../etc/passwd\n").unwrap();
        let mut never = || -> Result<String, String> { panic!("a token was asked for") };
        let e = run(
            &a_request(&dir, "https://admin.example"),
            &mut key,
            &mut never,
        )
        .unwrap_err()
        .to_string();
        assert!(e.contains("does not hold a request id"), "{e}");
        std::fs::write(dir.join(REQUEST_ID_FILE), uuid4().unwrap()).unwrap();
        std::fs::write(dir.join(CSR_FILE), "not a request").unwrap();
        let e = run(
            &a_request(&dir, "https://admin.example"),
            &mut key,
            &mut never,
        )
        .unwrap_err()
        .to_string();
        assert!(e.contains("not a certificate request"), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn uuids_are_version_4_and_checked_strictly() {
        let id = uuid4().unwrap();
        assert!(uuid_ok(&id), "{id}");
        assert_eq!(id.as_bytes()[14], b'4', "version 4: {id}");
        assert!(
            matches!(id.as_bytes()[19], b'8' | b'9' | b'a' | b'b'),
            "{id}"
        );
        assert_ne!(uuid4().unwrap(), uuid4().unwrap());
        for bad in [
            "",
            "0a1b2c3d-0a1b-4a1b-8a1b-0a1b2c3d4e5",
            "0A1B2C3D-0A1B-4A1B-8A1B-0A1B2C3D4E5F",
            "0a1b2c3d0a1b4a1b8a1b0a1b2c3d4e5f",
            "0a1b2c3d-0a1b-4a1b-8a1b-0a1b2c3d4e5g",
        ] {
            assert!(!uuid_ok(bad), "{bad}");
        }
    }

    #[test]
    fn the_output_directory_must_be_private() {
        let dir = tmp("perms");
        std::fs::create_dir_all(&dir).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o770)).unwrap();
            let e = out_dir(&dir).unwrap_err().to_string();
            assert!(e.contains("writable by the group or others"), "{e}");
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o707)).unwrap();
            assert!(out_dir(&dir).is_err(), "world-writable too");
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
            out_dir(&dir).unwrap();
            let linked = dir.join("link");
            std::os::unix::fs::symlink(&dir, &linked).unwrap();
            let e = out_dir(&linked).unwrap_err().to_string();
            assert!(e.contains("symlink"), "{e}");
        }
        // A directory that does not exist yet is made, mode 0700.
        let fresh = dir.join("deep/er");
        out_dir(&fresh).unwrap();
        assert!(fresh.is_dir());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_url_must_be_https_and_the_profile_a_known_word() {
        let dir = tmp("url");
        let mut key = a_key(&dir);
        let mut never = || -> Result<String, String> { panic!("a token was asked for") };
        let req = Request {
            url: "http://admin.example".into(),
            ..a_request(&dir, "")
        };
        let e = run(&req, &mut key, &mut never).unwrap_err().to_string();
        assert!(e.contains("not an https URL"), "{e}");
        assert_eq!(Profile::parse("router"), Some(Profile::Router));
        assert_eq!(Profile::parse("Node"), None);
        assert_eq!(Profile::parse(""), None);
        for p in [Profile::Node, Profile::Tool, Profile::Router] {
            assert_eq!(Profile::parse(p.as_str()), Some(p));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
