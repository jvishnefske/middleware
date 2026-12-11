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
