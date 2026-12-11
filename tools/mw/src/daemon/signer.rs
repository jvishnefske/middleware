//! The signer half's two outside parties: the issuer that vouches for the
//! owner's token, and the issuing CA that signs.
//!
//! The CA key is on a PKCS#11 token (SoftHSM, a TPM through tpm2-pkcs11,
//! an HSM) and is used through this executable's own `pki` applet, the
//! `mw-pki` code path: the daemon never holds the key, and holds only the
//! **issuing** CA — the root stays offline (docs/pki-three-layer.md).

use super::enroll::{Introspect, Sign};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

/// `application/x-www-form-urlencoded` for one value.
pub fn form_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `id:secret` as its two parts; neither may be empty.
pub fn client(setting: &str) -> Option<(String, String)> {
    let (id, secret) = setting.split_once(':')?;
    (!id.is_empty() && !secret.is_empty()).then(|| (id.to_string(), secret.to_string()))
}

/// An OIDC issuer asked over HTTP (RFC 7662), as the client that may
/// introspect. Keycloak's layout: `<issuer>/protocol/openid-connect/...`.
pub struct Issuer {
    /// The issuer URL, without a trailing slash.
    pub url: String,
    pub client_id: String,
    pub secret: String,
    /// What a failure is reported through (never the token).
    pub log: Box<dyn Fn(String) + Sync + Send>,
}

impl Introspect for Issuer {
    fn introspect(&self, token: &str) -> Option<serde_json::Value> {
        let ask = || -> Result<serde_json::Value, String> {
            let client = reqwest::blocking::Client::builder()
                .timeout(Duration::from_secs(10))
                .redirect(reqwest::redirect::Policy::none())
                .user_agent(concat!("mw/", env!("CARGO_PKG_VERSION")))
                .build()
                .map_err(|e| format!("HTTP client: {e}"))?;
            let resp = client
                .post(format!(
                    "{}/protocol/openid-connect/token/introspect",
                    self.url
                ))
                .basic_auth(&self.client_id, Some(&self.secret))
                .header("Content-Type", "application/x-www-form-urlencoded")
                .body(format!("token={}", form_encode(token)))
                .send()
                .map_err(|e| e.without_url().to_string())?;
            let status = resp.status().as_u16();
            let text = resp.text().map_err(|e| e.without_url().to_string())?;
            if status != 200 {
                return Err(format!("HTTP {status}"));
            }
            serde_json::from_str(&text).map_err(|e| format!("not JSON: {e}"))
        };
        match ask() {
            Ok(v) => Some(v),
            Err(e) => {
                (self.log)(format!("introspection failed: {e}"));
                None
            }
        }
    }
}

/// The issuing CA behind `mw pki client`.
pub struct Pki {
    /// The executable whose `pki` applet signs.
    pub mw: String,
    /// The CA key's label on the token.
    pub key: String,
    /// The issuing CA's certificate: the certificate of the token's key.
    pub ca: PathBuf,
    /// The root's certificate when the issuing CA is not self-signed; it
    /// follows the issuing CA in the chain a node is given.
    pub root: Option<PathBuf>,
    /// Where a request's files live while it is signed (a directory of
    /// its own per request, mode 0700, removed afterwards).
    pub tmp: PathBuf,
    /// One token session at a time.
    pub lock: Mutex<()>,
}

static WORKDIRS: AtomicUsize = AtomicUsize::new(0);

fn read(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))
}

impl Pki {
    /// The CA chain a node is given: the issuing CA, then the root.
    pub fn chain(&self) -> Result<String, String> {
        let mut chain = read(&self.ca)?;
        if let Some(root) = &self.root {
            if !chain.ends_with('\n') {
                chain.push('\n');
            }
            chain.push_str(&read(root)?);
        }
        if !chain.contains("BEGIN CERTIFICATE") {
            return Err(format!("{}: not a PEM certificate", self.ca.display()));
        }
        Ok(chain)
    }

    fn sign_in(&self, dir: &Path, csr: &str, cn: &str) -> Result<String, String> {
        use std::os::unix::fs::DirBuilderExt as _;
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(dir)
            .map_err(|e| format!("{}: {e}", dir.display()))?;
        let (request, out) = (dir.join("req.csr"), dir.join("node.crt"));
        std::fs::write(&request, csr).map_err(|e| format!("{}: {e}", request.display()))?;
        let done = std::process::Command::new(&self.mw)
            .args(["pki", "client", "--key", &self.key])
            .arg(&self.ca)
            .arg(&request)
            .arg(cn)
            .arg(&out)
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|e| format!("could not start {} pki: {e}", self.mw))?;
        if !done.status.success() || !out.is_file() {
            let said = if done.stderr.is_empty() {
                &done.stdout
            } else {
                &done.stderr
            };
            let said = String::from_utf8_lossy(said);
            let why = if said.trim().is_empty() {
                "wrote no certificate"
            } else {
                said.trim()
            };
            return Err(format!("mw pki client: {why}"));
        }
        read(&out)
    }
}

impl Sign for Pki {
    fn sign(&self, csr: &str, cn: &str) -> Result<(String, String), String> {
        let chain = self.chain()?;
        let _session = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        let dir = self.tmp.join(format!(
            "mw-daemon-sign-{}-{}",
            std::process::id(),
            WORKDIRS.fetch_add(1, Ordering::SeqCst)
        ));
        let signed = self.sign_in(&dir, csr, cn);
        let _ = std::fs::remove_dir_all(&dir);
        Ok((signed?, chain))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read as _, Write as _};
    use std::os::unix::fs::PermissionsExt as _;
    use std::sync::Arc;

    #[test]
    fn a_token_is_form_encoded() {
        assert_eq!(form_encode("abc-._~XYZ019"), "abc-._~XYZ019");
        assert_eq!(form_encode("a+b/c=d&e f"), "a%2Bb%2Fc%3Dd%26e%20f");
        assert_eq!(form_encode("é"), "%C3%A9");
    }

    #[test]
    fn the_client_setting_is_id_and_secret() {
        assert_eq!(
            client("admin-api:s3:cret"),
            Some(("admin-api".into(), "s3:cret".into()))
        );
        for bad in ["", "no-colon", ":secret", "id:"] {
            assert_eq!(client(bad), None, "{bad}");
        }
    }

    /// One HTTP exchange on a local socket: what was asked, and `answer`.
    fn issuer_once(answer: &'static str) -> (String, std::thread::JoinHandle<String>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!(
            "http://127.0.0.1:{}/realms/home",
            listener.local_addr().unwrap().port()
        );
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut req = Vec::new();
            let mut buf = [0u8; 1024];
            // The head, then the form body `token=...`.
            while !String::from_utf8_lossy(&req).contains("\r\n\r\ntoken=") {
                let n = s.read(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                req.extend_from_slice(&buf[..n]);
            }
            s.write_all(answer.as_bytes()).unwrap();
            String::from_utf8_lossy(&req).into_owned()
        });
        (url, server)
    }

    fn issuer(url: &str) -> (Issuer, Arc<Mutex<Vec<String>>>) {
        let lines = Arc::new(Mutex::new(Vec::new()));
        let sink = lines.clone();
        let issuer = Issuer {
            url: url.to_string(),
            client_id: "admin-api".into(),
            secret: "admin-secret".into(),
            log: Box::new(move |l| sink.lock().unwrap().push(l)),
        };
        (issuer, lines)
    }

    #[test]
    fn the_issuer_is_asked_as_the_introspecting_client() {
        let body = r#"{"active":true,"email":"owner@home.example"}"#;
        let answer: &'static str = Box::leak(
            format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).into_boxed_str(),
        );
        let (url, server) = issuer_once(answer);
        let (issuer, lines) = issuer(&url);
        let info = issuer.introspect("tok/en+1").unwrap();
        assert_eq!(info["email"], "owner@home.example");
        let asked = server.join().unwrap();
        assert!(
            asked.starts_with(
                "POST /realms/home/protocol/openid-connect/token/introspect HTTP/1.1\r\n"
            ),
            "{asked}"
        );
        // admin-api:admin-secret
        assert!(
            asked
                .to_lowercase()
                .contains("authorization: basic ywrtaw4tyxbpomfkbwlulxnly3jlda=="),
            "{asked}"
        );
        assert!(asked.ends_with("\r\n\r\ntoken=tok%2Fen%2B1"), "{asked}");
        assert!(lines.lock().unwrap().is_empty());
    }

    #[test]
    fn an_issuer_that_refuses_or_is_gone_is_no_answer() {
        let (url, server) = issuer_once(
            "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
        let (asker, lines) = issuer(&url);
        assert_eq!(asker.introspect("secret-token-1"), None);
        server.join().unwrap();
        let (url, server) =
            issuer_once("HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\nnope");
        let (asker2, lines2) = issuer(&url);
        assert_eq!(asker2.introspect("secret-token-2"), None);
        server.join().unwrap();
        // Nobody listening at all.
        let gone = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let dead = format!(
            "http://127.0.0.1:{}/realms/home",
            gone.local_addr().unwrap().port()
        );
        drop(gone);
        let (asker3, lines3) = issuer(&dead);
        assert_eq!(asker3.introspect("secret-token-3"), None);
        assert_eq!(*lines.lock().unwrap(), ["introspection failed: HTTP 401"]);
        assert!(lines2.lock().unwrap()[0].starts_with("introspection failed: not JSON: "));
        let all = format!(
            "{:?}{:?}{:?}",
            lines.lock().unwrap(),
            lines2.lock().unwrap(),
            lines3.lock().unwrap()
        );
        assert_eq!(lines3.lock().unwrap().len(), 1);
        assert!(!all.contains("secret-token"), "{all}");
    }

    /// A stand-in `mw`: `pki client --key K CA CSR CN OUT` writes a
    /// "certificate" naming what it was given, or fails when CN says so.
    fn rig(tag: &str, root: bool) -> (PathBuf, Pki) {
        let dir =
            std::env::temp_dir().join(format!("mw-daemon-signer-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mw = dir.join("mw");
        std::fs::write(
            &mw,
            "#!/bin/sh\n[ \"$1 $2 $3\" = 'pki client --key' ] || exit 64\ncase \"$7\" in\n*dead) echo 'the token said no' >&2; exit 1 ;;\n*beef) echo 'quiet failure'; exit 1 ;;\n*cafe) exit 0 ;;\nesac\nprintf 'CERT key=%s ca=%s cn=%s csr=%s\\n' \"$4\" \"$5\" \"$7\" \"$(cat \"$6\")\" > \"$8\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&mw, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(
            dir.join("issuing.crt"),
            "-----BEGIN CERTIFICATE-----\nISSUING\n-----END CERTIFICATE-----",
        )
        .unwrap();
        std::fs::write(
            dir.join("root.crt"),
            "-----BEGIN CERTIFICATE-----\nROOT\n-----END CERTIFICATE-----\n",
        )
        .unwrap();
        let pki = Pki {
            mw: mw.display().to_string(),
            key: "mw-issuing-ca".into(),
            ca: dir.join("issuing.crt"),
            root: root.then(|| dir.join("root.crt")),
            tmp: dir.clone(),
            lock: Mutex::new(()),
        };
        (dir, pki)
    }

    #[test]
    fn the_pki_applet_signs_and_the_chain_follows() {
        let (dir, pki) = rig("sign", true);
        let (cert, chain) = pki.sign("THE CSR", "kd240-0011223344556677").unwrap();
        assert_eq!(
            cert,
            format!(
                "CERT key=mw-issuing-ca ca={} cn=kd240-0011223344556677 csr=THE CSR\n",
                dir.join("issuing.crt").display()
            )
        );
        assert_eq!(
            chain,
            "-----BEGIN CERTIFICATE-----\nISSUING\n-----END CERTIFICATE-----\n-----BEGIN CERTIFICATE-----\nROOT\n-----END CERTIFICATE-----\n"
        );
        // Nothing of the exchange is left behind.
        let left: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("mw-daemon-sign-")
            })
            .collect();
        assert!(left.is_empty(), "{left:?}");
        let (_, single) = rig("single", false);
        assert_eq!(
            single.sign("C", "kd240-0011223344556677").unwrap().1,
            "-----BEGIN CERTIFICATE-----\nISSUING\n-----END CERTIFICATE-----"
        );
    }

    #[test]
    fn a_signer_that_fails_says_why() {
        let (dir, mut pki) = rig("fail", true);
        assert_eq!(
            pki.sign("C", "kd240-00112233445dead").unwrap_err(),
            "mw pki client: the token said no"
        );
        assert_eq!(
            pki.sign("C", "kd240-00112233445beef").unwrap_err(),
            "mw pki client: quiet failure"
        );
        // Status 0 without a certificate is still a failure.
        assert_eq!(
            pki.sign("C", "kd240-00112233445cafe").unwrap_err(),
            "mw pki client: wrote no certificate"
        );
        pki.mw = dir.join("absent").display().to_string();
        assert!(
            pki.sign("C", "kd240-0011223344556677")
                .unwrap_err()
                .starts_with("could not start ")
        );
        pki.root = Some(dir.join("no-root.crt"));
        assert!(pki.sign("C", "x").unwrap_err().contains("no-root.crt: "));
        pki.root = None;
        std::fs::write(&pki.ca, "not pem").unwrap();
        assert!(
            pki.chain()
                .unwrap_err()
                .ends_with("issuing.crt: not a PEM certificate")
        );
        pki.ca = dir.join("no-ca.crt");
        assert!(pki.chain().unwrap_err().contains("no-ca.crt: "));
    }
}
