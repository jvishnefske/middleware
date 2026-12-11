//! `mw daemon` as a process: the real binary serving the enrolment API on
//! a real socket, against a stub issuer and a stand-in for the `pki`
//! applet (no PKCS#11 token here), with a bridge it keeps restarting;
//! and `install --dry-run`.

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt as _;
use std::path::PathBuf;
use std::process::{Command, Stdio};

const MW: &str = env!("CARGO_BIN_EXE_mw");
const OWNER: &str = "owner@home.example";

fn scratch(name: &str) -> PathBuf {
    let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("mw-daemon-{name}"));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// An issuer for one owner: `owner-token-1` is theirs, `guest-token-1` is
/// somebody else's, anything else is not active. Returns the issuer URL.
fn issuer() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!(
        "http://127.0.0.1:{}/realms/home",
        listener.local_addr().unwrap().port()
    );
    let iss = url.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            let mut req = Vec::new();
            let mut buf = [0u8; 2048];
            while !String::from_utf8_lossy(&req).contains("\r\n\r\ntoken=") {
                match s.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => req.extend_from_slice(&buf[..n]),
                }
            }
            let text = String::from_utf8_lossy(&req).into_owned();
            let body = if !text
                .starts_with("POST /realms/home/protocol/openid-connect/token/introspect ")
            {
                r#"{"active":false}"#.to_string()
            } else if text.ends_with("token=owner-token-1") {
                format!(r#"{{"active":true,"iss":"{iss}","email":"{OWNER}"}}"#)
            } else if text.ends_with("token=guest-token-1") {
                format!(r#"{{"active":true,"iss":"{iss}","email":"guest@home.example"}}"#)
            } else {
                r#"{"active":false}"#.to_string()
            };
            let _ = write!(
                s,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        }
    });
    url
}

fn call(
    addr: SocketAddr,
    method: &str,
    path: &str,
    bearer: Option<&str>,
    body: &str,
) -> (u16, serde_json::Value) {
    let mut s = TcpStream::connect(addr).unwrap();
    let auth = bearer
        .map(|t| format!("Authorization: Bearer {t}\r\n"))
        .unwrap_or_default();
    write!(
        s,
        "{method} {path} HTTP/1.1\r\nHost: x\r\n{auth}Content-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut answer = String::new();
    s.read_to_string(&mut answer).unwrap();
    let status = answer.split(' ').nth(1).unwrap().parse().unwrap();
    let json = serde_json::from_str(answer.split_once("\r\n\r\n").unwrap().1).unwrap();
    (status, json)
}

#[test]
fn the_daemon_enrols_a_node_for_its_owner_and_keeps_a_bridge_running() {
    let dir = scratch("run");
    // The stand-in executable: `pki client` signs, a bridge ends at once.
    let mw = dir.join("fake-mw");
    std::fs::write(
        &mw,
        "#!/bin/sh\ncase \"$1\" in\npki) printf 'CERT for %s by %s\\n' \"$7\" \"$4\" > \"$8\" ;;\n*) exit 3 ;;\nesac\n",
    )
    .unwrap();
    std::fs::set_permissions(&mw, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        dir.join("issuing.crt"),
        "-----BEGIN CERTIFICATE-----\nISSUING\n-----END CERTIFICATE-----\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("root.crt"),
        "-----BEGIN CERTIFICATE-----\nROOT\n-----END CERTIFICATE-----\n",
    )
    .unwrap();
    let issuer = issuer();

    let mut daemon = Command::new(MW)
        .args([
            "daemon",
            "run",
            "--owner",
            OWNER,
            "--issuer",
            &issuer,
            "--listen",
            "127.0.0.1:0",
        ])
        .args([
            "--key",
            "issuing-key",
            "--bridge",
            "gateway --port /dev/null",
        ])
        .arg("--ca")
        .arg(dir.join("issuing.crt"))
        .arg("--root")
        .arg(dir.join("root.crt"))
        .env("MW_SELF", &mw)
        .env("MW_DAEMON_CLIENT", "admin-api:admin-secret")
        .env("TMPDIR", &dir)
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("mw runs");
    let mut journal = BufReader::new(daemon.stderr.take().unwrap()).lines();
    let mut seen = Vec::new();
    let mut addr = None;
    let mut bridged = false;
    // The address it chose, and the bridge coming round at least once.
    while addr.is_none() || !bridged {
        let Some(Ok(line)) = journal.next() else {
            break;
        };
        if let Some(rest) = line.strip_prefix("mw daemon: the enrolment API listens on ") {
            addr = rest
                .split(';')
                .next()
                .and_then(|a| a.parse::<SocketAddr>().ok());
            assert!(
                rest.ends_with(&format!("; {OWNER} may enrol nodes")),
                "{line}"
            );
        }
        bridged |= line == "mw daemon: bridge gateway: exited with status 3; again in 1 s";
        seen.push(line);
    }
    let result = std::panic::catch_unwind(|| {
        let addr = addr.unwrap_or_else(|| panic!("no listening line in {seen:?}"));
        assert!(bridged, "{seen:?}");
        assert_eq!(
            call(addr, "GET", "/healthz", None, ""),
            (200, serde_json::json!({ "ok": true }))
        );
        let cn = "kd240-0011223344556677";
        let body = format!(
            r#"{{"cn":"{cn}","csr":"-----BEGIN CERTIFICATE REQUEST-----\nAA\n-----END CERTIFICATE REQUEST-----\n","request_id":"retry-0001"}}"#
        );
        let (status, v) = call(addr, "POST", "/api/enroll", Some("owner-token-1"), &body);
        assert_eq!(status, 200, "{v}");
        assert_eq!(v["certificate"], format!("CERT for {cn} by issuing-key\n"));
        assert_eq!(
            v["ca"],
            "-----BEGIN CERTIFICATE-----\nISSUING\n-----END CERTIFICATE-----\n-----BEGIN CERTIFICATE-----\nROOT\n-----END CERTIFICATE-----\n"
        );
        // The retry is the same answer; nobody else gets one.
        assert_eq!(
            call(addr, "POST", "/api/enroll", Some("owner-token-1"), &body).1,
            v
        );
        assert_eq!(
            call(addr, "POST", "/api/enroll", Some("guest-token-1"), &body).0,
            403
        );
        assert_eq!(
            call(addr, "POST", "/api/enroll", Some("stale-token-1"), &body).0,
            401
        );
        assert_eq!(call(addr, "POST", "/api/enroll", None, &body).0, 401);
        let bad = body.replace(cn, "tool-0011223344556677");
        assert_eq!(
            call(addr, "POST", "/api/enroll", Some("owner-token-1"), &bad).0,
            400
        );
        assert_eq!(call(addr, "GET", "/api/enroll", None, "").0, 404);
    });
    daemon.kill().unwrap();
    daemon.wait().unwrap();
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
    // What it logged names the owner and the node, never a token.
    let rest: Vec<String> = journal.map_while(Result::ok).collect();
    let log = rest.join("\n");
    assert!(
        log.contains(&format!(
            "mw daemon: {OWNER} enrolled kd240-0011223344556677"
        )),
        "{log}"
    );
    assert!(
        log.contains("mw daemon: refused: \"guest@home.example\" may not enrol nodes"),
        "{log}"
    );
    assert!(!log.contains("-token-1"), "{log}");
}

#[test]
fn a_half_configured_daemon_does_not_start() {
    let dir = scratch("half");
    std::fs::write(
        dir.join("ca.crt"),
        "-----BEGIN CERTIFICATE-----\nX\n-----END CERTIFICATE-----\n",
    )
    .unwrap();
    let o = Command::new(MW)
        .args([
            "daemon",
            "run",
            "--owner",
            OWNER,
            "--issuer",
            "https://id.home.example/realms/home",
            "--listen",
            "127.0.0.1:0",
            "--ca",
        ])
        .arg(dir.join("ca.crt"))
        .env_remove("MW_DAEMON_CLIENT")
        .output()
        .unwrap();
    assert_eq!(o.status.code(), Some(2), "{o:?}");
    assert!(
        String::from_utf8_lossy(&o.stderr)
            .starts_with("mw daemon: MW_DAEMON_CLIENT is not set to <id>:<secret>"),
        "{o:?}"
    );
    let o = Command::new(MW).args(["daemon", "run"]).output().unwrap();
    assert_eq!(o.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&o.stderr)
            .starts_with("mw daemon: nothing to run: give --bridge, or --owner for the signer"),
        "{o:?}"
    );
}

#[test]
fn install_dry_run_prints_the_unit_and_touches_nothing() {
    let dir = scratch("install");
    let o = Command::new(MW)
        .args([
            "daemon",
            "install",
            "--dry-run",
            "--bridge",
            "gateway --port /dev/ttyACM0",
        ])
        .env("XDG_CONFIG_HOME", &dir)
        .env_remove("MW_SELF")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&o.stdout);
    assert!(o.status.success(), "{o:?}");
    let unit = dir.join("systemd/user/mw-daemon.service");
    assert!(
        text.starts_with(&format!("would write {}:\n", unit.display())),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            "\nExecStart={MW} daemon run --bridge \"gateway --port /dev/ttyACM0\"\n"
        )),
        "{text}"
    );
    assert!(text.ends_with("would run: systemctl --user daemon-reload\nwould run: systemctl --user enable --now mw-daemon.service\n"), "{text}");
    assert!(!unit.exists());
    let o = Command::new(MW)
        .args(["daemon", "uninstall", "-n"])
        .env("XDG_CONFIG_HOME", &dir)
        .output()
        .unwrap();
    assert!(o.status.success());
    assert!(
        String::from_utf8_lossy(&o.stdout).contains("is not installed"),
        "{o:?}"
    );
}

/// A passkey in software: what a browser and an authenticator would send.
struct Passkey {
    key: p256::ecdsa::SigningKey,
    count: u32,
}

fn b64(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn sha256(bytes: &[u8]) -> Vec<u8> {
    use sha2::Digest as _;
    sha2::Sha256::digest(bytes).to_vec()
}

impl Passkey {
    const ID: &'static str = "c29mdC1wYXNza2V5";

    fn auth_data(&self) -> Vec<u8> {
        let mut a = sha256(b"localhost");
        a.push(0x05); // user present, user verified
        a.extend_from_slice(&self.count.to_be_bytes());
        a
    }

    fn client_data(kind: &str, challenge: &str, origin: &str) -> Vec<u8> {
        serde_json::json!({ "type": kind, "challenge": challenge, "origin": origin, "crossOrigin": false }).to_string().into_bytes()
    }

    fn registration(&self, setup: &str, challenge: &str, origin: &str) -> String {
        // The head of a P-256 SubjectPublicKeyInfo, then the point.
        let mut spki = vec![
            0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06,
            0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
        ];
        spki.extend_from_slice(self.key.verifying_key().to_encoded_point(false).as_bytes());
        serde_json::json!({
            "setup_code": setup,
            "id": Self::ID,
            "public_key": b64(&spki),
            "client_data": b64(&Self::client_data("webauthn.create", challenge, origin)),
            "auth_data": b64(&self.auth_data()),
        })
        .to_string()
    }

    fn assertion(&mut self, user_code: &str, challenge: &str, origin: &str) -> String {
        use p256::ecdsa::signature::Signer as _;
        self.count += 1;
        let client_data = Self::client_data("webauthn.get", challenge, origin);
        let auth_data = self.auth_data();
        let mut message = auth_data.clone();
        message.extend_from_slice(&sha256(&client_data));
        let sig: p256::ecdsa::Signature = self.key.sign(&message);
        serde_json::json!({
            "user_code": user_code,
            "id": Self::ID,
            "client_data": b64(&client_data),
            "auth_data": b64(&auth_data),
            "signature": b64(sig.to_der().as_bytes()),
        })
        .to_string()
    }
}

/// Waits for `file` to contain `needle`; what follows it up to whitespace.
fn after(file: &std::path::Path, needle: &str) -> String {
    for _ in 0..400 {
        let text = std::fs::read_to_string(file).unwrap_or_default();
        if let Some((_, rest)) = text.split_once(needle)
            && rest.contains(char::is_whitespace)
        {
            return rest
                .split_whitespace()
                .next()
                .unwrap_or_default()
                .to_string();
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    panic!(
        "{needle:?} never appeared in {}: {:?}",
        file.display(),
        std::fs::read_to_string(file)
    );
}

/// The whole passwordless path with the real binary on both sides:
/// `mw daemon run` as its own issuer, `mw ctl auth login` signing in, a
/// software passkey approving (enrolled with the setup code from the
/// daemon's log), and the token enrolling a node.
#[test]
fn the_owner_signs_in_with_a_passkey_and_enrols_a_node() {
    let dir = scratch("own");
    let mw = dir.join("fake-mw");
    std::fs::write(&mw, "#!/bin/sh\nprintf 'CERT for %s\\n' \"$7\" > \"$8\"\n").unwrap();
    std::fs::set_permissions(&mw, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(
        dir.join("ca.crt"),
        "-----BEGIN CERTIFICATE-----\nCA\n-----END CERTIFICATE-----\n",
    )
    .unwrap();
    let journal = dir.join("journal");
    let mut daemon = Command::new(MW)
        .args([
            "daemon",
            "run",
            "--owner",
            OWNER,
            "--listen",
            "127.0.0.1:0",
            "--ca",
        ])
        .arg(dir.join("ca.crt"))
        .arg("--state")
        .arg(dir.join("state/passkeys.json"))
        .env("MW_SELF", &mw)
        .env("TMPDIR", &dir)
        .env_remove("MW_DAEMON_CLIENT")
        .stdin(Stdio::null())
        .stderr(std::fs::File::create(&journal).unwrap())
        .spawn()
        .expect("mw runs");
    let result = std::panic::catch_unwind(|| {
        let setup = after(&journal, "setup code: ");
        let addr: SocketAddr = after(&journal, "the enrolment API listens on ")
            .trim_end_matches(';')
            .parse()
            .unwrap();
        let issuer = after(&journal, "MW_AUTH_ISSUER=");
        let origin = format!("http://localhost:{}", addr.port());
        assert_eq!(issuer, format!("{origin}/realms/home"));

        // `mw ctl auth login` starts the device grant and waits.
        let ctl = |args: &[&str], out: &std::path::Path| {
            Command::new(MW)
                .arg("ctl")
                .args(args)
                .env("MW_AUTH_ISSUER", &issuer)
                .env("MW_AUTH_STORE", dir.join("auth.json"))
                .env_remove("MW_AUTH_CLIENT_ID")
                .stdin(Stdio::null())
                .stdout(std::fs::File::create(out).unwrap())
                .stderr(std::fs::File::create(out.with_extension("err")).unwrap())
                .spawn()
                .expect("mw ctl runs")
        };
        let said = dir.join("login.out");
        let mut login = ctl(&["auth", "login"], &said);
        let both = || {
            format!(
                "{}{}",
                std::fs::read_to_string(&said).unwrap_or_default(),
                std::fs::read_to_string(said.with_extension("err")).unwrap_or_default()
            )
        };
        let mut user_code = String::new();
        for _ in 0..400 {
            if let Some((_, rest)) = both().split_once("confirm the code ") {
                user_code = rest
                    .split_whitespace()
                    .next()
                    .unwrap_or_default()
                    .to_string();
                if rest.contains('\n') {
                    break;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert_eq!(user_code.len(), 9, "no code in {:?}", both());
        assert!(
            both().contains(&format!("{issuer}/device?user_code={user_code}")),
            "{}",
            both()
        );

        // The page is there, and it has no password field.
        let mut s = TcpStream::connect(addr).unwrap();
        write!(
            s,
            "GET /realms/home/device?user_code={user_code} HTTP/1.1\r\nHost: x\r\n\r\n"
        )
        .unwrap();
        let mut page = String::new();
        s.read_to_string(&mut page).unwrap();
        assert!(
            page.contains("Content-Type: text/html")
                && page.contains(&format!("value=\"{user_code}\"")),
            "{page}"
        );
        assert!(!page.to_lowercase().contains("password"));

        // What the page's script does, with a software passkey.
        let mut passkey = Passkey {
            key: p256::ecdsa::SigningKey::from_slice(&[11u8; 32]).unwrap(),
            count: 0,
        };
        let ask = format!(r#"{{"user_code":"{user_code}"}}"#);
        let (status, o) = call(addr, "POST", "/realms/home/webauthn/options", None, &ask);
        assert_eq!(
            (status, &o["register"], &o["rp_id"]),
            (
                200,
                &serde_json::json!(true),
                &serde_json::json!("localhost")
            )
        );
        let wrong = passkey.registration(
            "AAAAA-AAAAA-AAAAA-AAAAA",
            o["challenge"].as_str().unwrap(),
            &origin,
        );
        assert_eq!(
            call(addr, "POST", "/realms/home/webauthn/register", None, &wrong).0,
            403
        );
        let (_, o) = call(addr, "POST", "/realms/home/webauthn/options", None, &ask);
        let reg = passkey.registration(&setup, o["challenge"].as_str().unwrap(), &origin);
        assert_eq!(
            call(addr, "POST", "/realms/home/webauthn/register", None, &reg),
            (200, serde_json::json!({ "registered": true }))
        );
        let (_, o) = call(addr, "POST", "/realms/home/webauthn/options", None, &ask);
        assert_eq!(o["credentials"], serde_json::json!([Passkey::ID]));
        let assertion = passkey.assertion(&user_code, o["challenge"].as_str().unwrap(), &origin);
        assert_eq!(
            call(
                addr,
                "POST",
                "/realms/home/webauthn/approve",
                None,
                &assertion
            ),
            (200, serde_json::json!({ "approved": true }))
        );

        // The sign-in completes on its own poll.
        let done = login.wait().unwrap();
        assert!(done.success(), "{}", both());
        let token_out = dir.join("token.out");
        assert!(
            ctl(&["auth", "token"], &token_out)
                .wait()
                .unwrap()
                .success()
        );
        let token = std::fs::read_to_string(&token_out)
            .unwrap()
            .trim()
            .to_string();
        assert!(token.len() >= 40, "{token:?}");

        // The token enrols a node; a made-up one does not.
        let body = r#"{"cn":"kd240-0011223344556677","csr":"-----BEGIN CERTIFICATE REQUEST-----\nAA\n-----END CERTIFICATE REQUEST-----\n"}"#;
        let (status, v) = call(addr, "POST", "/api/enroll", Some(&token), body);
        assert_eq!(status, 200, "{v}");
        assert_eq!(v["certificate"], "CERT for kd240-0011223344556677\n");
        assert_eq!(
            call(
                addr,
                "POST",
                "/api/enroll",
                Some("bm90LWEtcmVhbC10b2tlbg"),
                body
            )
            .0,
            401
        );

        // Signing out revokes it at the issuer.
        assert!(
            ctl(&["auth", "logout"], &dir.join("logout.out"))
                .wait()
                .unwrap()
                .success()
        );
        assert_eq!(call(addr, "POST", "/api/enroll", Some(&token), body).0, 401);
        token
    });
    daemon.kill().unwrap();
    daemon.wait().unwrap();
    let token = match result {
        Ok(t) => t,
        Err(e) => std::panic::resume_unwind(e),
    };
    let log = std::fs::read_to_string(&journal).unwrap();
    assert!(
        log.contains("passkey enrolled for owner@home.example"),
        "{log}"
    );
    assert!(
        log.contains(&format!("{OWNER} enrolled kd240-0011223344556677")),
        "{log}"
    );
    assert!(
        log.contains("token revoked for owner@home.example"),
        "{log}"
    );
    assert!(!log.contains(&token), "a token reached the log");
    // The passkey file holds a public key, readable by the owner only.
    let state = dir.join("state/passkeys.json");
    assert_eq!(
        std::fs::metadata(&state).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(
        std::fs::read_to_string(&state)
            .unwrap()
            .contains(Passkey::ID)
    );
}
