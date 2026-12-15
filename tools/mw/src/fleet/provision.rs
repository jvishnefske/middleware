//! `mw fleet provision`: give a board the trust it runs under.
//!
//! Two kinds of board, two meanings (docs/home-infra.md, "Device flows"):
//!
//! * A **microcontroller** is *claimed*: it pins one signing key
//!   (`sys/trust/claim`), and from then on takes only payloads and
//!   firmware signed with it. USB only — the firmware refuses a claim
//!   over the air or the mesh, and so does this command (it reaches
//!   boards over their serial ports and nothing else).
//! * A **Linux board** is *enrolled*: it makes its own key, hands out a
//!   CSR (`sys/cert/csr`), an enrolment server signs it as
//!   `kd240-<node id>` (`POST $MW_ADMIN_URL/api/enroll` with the owner's
//!   bearer token), and the board takes the chain and the router back
//!   (`sys/cert/install`). The key never leaves the board. The answer is
//!   checked against the pinned mesh CA before anything is sent
//!   ([`chain::check_chain`]); without a pin nothing is enrolled.
//!
//! The bearer token is never printed or logged, and a redirect is never
//! followed (it would carry the token elsewhere). Each enrolment sends
//! one random `request_id`: a connection error is retried once with the
//! same id, so the server answers with what it already issued instead of
//! signing twice.

use super::boards::{self, Board, ctl};
use super::chain;
use super::run::Runner;
use super::settings::{Settings, url_ok};
use std::time::Duration;

/// Why an enrolment POST got no HTTP answer. The text is the client's
/// own with the URL removed, and never holds the bearer token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HttpError {
    /// The HTTP client could not be built (no usable TLS backend).
    Client(String),
    /// No answer: refused, reset, timed out, a TLS failure, or a body that
    /// could not be read. Enrolment retries this once.
    Unreachable(String),
}

impl std::fmt::Display for HttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HttpError::Client(why) => write!(f, "HTTP client: {why}"),
            HttpError::Unreachable(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for HttpError {}

/// The one HTTP request enrolment makes.
pub trait Http {
    /// POSTs `body` as JSON with the bearer token; the status and the
    /// response text.
    ///
    /// # Errors
    ///
    /// [`HttpError`] when the server could not be reached or its answer
    /// read. A non-2xx status is an answer, not an error.
    fn post_json(
        &mut self,
        url: &str,
        bearer: &str,
        body: &str,
    ) -> Result<(u16, String), HttpError>;
}

/// The real client: rustls, no redirects.
pub struct Https;

impl Http for Https {
    fn post_json(
        &mut self,
        url: &str,
        bearer: &str,
        body: &str,
    ) -> Result<(u16, String), HttpError> {
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(120))
            .redirect(reqwest::redirect::Policy::none())
            .user_agent(concat!("mw/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| HttpError::Client(e.to_string()))?;
        let resp = client
            .post(url)
            .bearer_auth(bearer)
            .header("Content-Type", "application/json")
            .body(body.to_string())
            .send()
            .map_err(|e| HttpError::Unreachable(e.without_url().to_string()))?;
        let status = resp.status().as_u16();
        let text = resp
            .text()
            .map_err(|e| HttpError::Unreachable(e.without_url().to_string()))?;
        Ok((status, text))
    }
}

/// What the world gives an enrolment besides the board itself.
pub struct World<'a> {
    pub settings: &'a Settings<'a>,
    pub http: &'a mut dyn Http,
    /// The owner's bearer token (`mw ctl auth token`'s, in process).
    pub token: &'a mut dyn FnMut() -> Result<String, String>,
    /// Reads a file named by a setting (`MW_PKI_CA`).
    pub read: &'a dyn Fn(&str) -> Result<String, String>,
    /// A fresh request id.
    pub request_id: &'a mut dyn FnMut() -> String,
    /// Unix time, for certificate validity.
    pub now: i64,
}

/// A step that was deliberately not taken (not a failure).
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Done(String),
    Skipped(String),
}

fn is_node_id(s: &str) -> bool {
    s.len() == 16 && s.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}

fn json_string(v: &serde_json::Value, key: &str) -> String {
    v.get(key)
        .and_then(|s| s.as_str())
        .unwrap_or_default()
        .to_string()
}

/// Asks the enrolment server to sign `csr` as `cn`; the checked chain.
fn sign_by_admin(
    csr: &str,
    cn: &str,
    admin: &str,
    pin: &str,
    w: &mut World<'_>,
) -> Result<String, String> {
    let admin = admin.trim_end_matches('/');
    if !url_ok(admin) {
        return Err(format!(
            "MW_ADMIN_URL must be https://<host> (plain http only to localhost or 127.0.0.1, no user@), not {admin}"
        ));
    }
    w.settings.require("MW_AUTH_ISSUER")?;
    let token = (w.token)().map_err(|e| format!("no sign-in ({e}); run: mw ctl auth login"))?;
    let body =
        serde_json::json!({ "cn": cn, "csr": csr, "request_id": (w.request_id)() }).to_string();
    let url = format!("{admin}/api/enroll");
    let (status, text) = match w.http.post_json(&url, &token, &body) {
        Ok(answer) => answer,
        // Once more, with the same request id.
        Err(_) => w
            .http
            .post_json(&url, &token, &body)
            .map_err(|e| format!("the enrolment server at {admin} did not answer: {e}"))?,
    };
    let answer: serde_json::Value = serde_json::from_str(&text).unwrap_or(serde_json::Value::Null);
    if (300..400).contains(&status) {
        return Err(format!(
            "the enrolment server answered a redirect (HTTP {status}); not followed: set MW_ADMIN_URL to the final address"
        ));
    }
    if status != 200 {
        let why = json_string(&answer, "error");
        return Err(format!("the enrolment server refused: HTTP {status} {why}")
            .trim_end()
            .to_string());
    }
    if !answer.is_object() {
        return Err("the enrolment server's answer is not a JSON object".into());
    }
    chain::check_chain(
        &json_string(&answer, "certificate"),
        &json_string(&answer, "ca"),
        csr,
        cn,
        pin,
        w.now,
    )
}

/// Gives a Linux board its mesh identity. `dry_run` stops before the
/// board is asked for anything.
pub fn enroll(
    b: &Board,
    mw: &str,
    timeout_ms: u32,
    dry_run: bool,
    run: &mut dyn Runner,
    w: &mut World<'_>,
) -> Result<Outcome, String> {
    let Some(router) = w.settings.get("MW_ZENOH_ROUTER") else {
        return Ok(Outcome::Skipped(
            "no mesh identity: MW_ZENOH_ROUTER is not set (the router's locator, tls/host:port)"
                .into(),
        ));
    };
    let Some(admin) = w.settings.get("MW_ADMIN_URL") else {
        return Ok(Outcome::Skipped(
            "no mesh identity: MW_ADMIN_URL is not set (the enrolment server; `mw daemon` is one)"
                .into(),
        ));
    };
    let node = b
        .info
        .as_ref()
        .and_then(|i| i.get("node"))
        .cloned()
        .unwrap_or_default();
    if !is_node_id(&node) {
        return Err(format!(
            "the board's node id {node:?} is not 16 lowercase hex digits"
        ));
    }
    let ca_text = w
        .settings
        .get("MW_PKI_CA")
        .map(|p| (w.read)(&p).map_err(|e| format!("MW_PKI_CA: {e}")))
        .transpose()?;
    let pin = chain::pinned(ca_text.as_deref(), w.settings.get("MW_MESH_CA_SHA256").as_deref())?.ok_or(
        "refusing to enrol without a pinned mesh CA: set MW_PKI_CA (the CA certificate) or MW_MESH_CA_SHA256 (its SHA-256, DER)",
    )?;
    let cn = format!("kd240-{node}");
    if dry_run {
        return Ok(Outcome::Skipped(format!(
            "dry run: would enrol it as {cn} through {admin}"
        )));
    }
    let csr = run.capture(
        &ctl(mw, &b.port, timeout_ms, &["request", "sys/cert/csr"]),
        None,
    )?;
    if csr.code != 0 {
        return Err(format!("no CSR from the board: {}", csr.why()));
    }
    let chain = sign_by_admin(&csr.stdout, &cn, &admin, &pin, w)?;
    let body = format!("router={router}\n{chain}");
    let done = run.capture(
        &ctl(
            mw,
            &b.port,
            timeout_ms,
            &["request", "sys/cert/install", &body],
        ),
        None,
    )?;
    if done.code != 0 {
        return Err(format!("install refused: {}", done.why()));
    }
    Ok(Outcome::Done(format!(
        "enrolled as {cn}; the node uses it after its next start"
    )))
}

/// Pins `key`'s public half on a microcontroller, when it is unclaimed.
pub fn claim(
    b: &Board,
    index: usize,
    key: Option<&str>,
    mw: &str,
    timeout_ms: u32,
    dry_run: bool,
    run: &mut dyn Runner,
) -> Result<Outcome, String> {
    let info = run.capture(&ctl(mw, &b.port, timeout_ms, &["trust", "info"]), None)?;
    if info.code != 0 {
        return Err(format!("trust info: {}", info.why()));
    }
    let Some(trust) = boards::parse_fields(&info.stdout).remove("trust") else {
        return Err("trust info did not say whether the board is claimed".into());
    };
    if !trust.contains("unclaimed") {
        return Ok(Outcome::Skipped(format!(
            "already claimed ({trust}); its updates are signed with that key"
        )));
    }
    let Some(key) = key else {
        return Ok(Outcome::Skipped(format!(
            "unclaimed: it accepts unsigned payloads over this cable. To pin a key: mw fleet provision {index} --key <keyfile>   (mw ctl key new <keyfile> makes one)"
        )));
    };
    if dry_run {
        return Ok(Outcome::Skipped(format!(
            "dry run: would pin the key in {key}"
        )));
    }
    let done = run.capture(
        &ctl(mw, &b.port, timeout_ms, &["trust", "claim", "--key", key]),
        None,
    )?;
    if done.code != 0 {
        return Err(format!("trust claim: {}", done.why()));
    }
    Ok(Outcome::Done(format!("claimed: pinned the key in {key}")))
}

/// The options of `mw fleet provision`.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Args {
    pub index: Option<String>,
    pub key: Option<String>,
    pub dry_run: bool,
}

/// How `provision` reaches the boards and the terminal.
pub struct Ctx<'a> {
    /// The mw executable whose `ctl` applet talks to a board.
    pub mw: &'a str,
    pub timeout_ms: u32,
    pub run: &'a mut dyn Runner,
    /// Standard output and standard error, a line at a time.
    pub say: &'a mut dyn FnMut(String),
    pub warn: &'a mut dyn FnMut(String),
}

/// `mw fleet provision` over already-discovered boards.
pub fn provision(boards: &[Board], a: &Args, cx: &mut Ctx<'_>, w: &mut World<'_>) -> u8 {
    let Ctx {
        mw,
        timeout_ms,
        run,
        say,
        warn,
    } = cx;
    let (mw, timeout_ms) = (*mw, *timeout_ms);
    let chosen: Vec<usize> = match a.index.as_deref().map(|t| boards::select(boards, t)) {
        Some(Ok((i, _))) => vec![i - 1],
        Some(Err(e)) => {
            warn(format!("mw fleet provision: {e}"));
            return 1;
        }
        None => (0..boards.len()).collect(),
    };
    say(format!("USB: {} board(s)", boards.len()));
    for row in boards::numbered(boards) {
        say(format!("  {row}"));
    }
    let mut failed = 0;
    for i in chosen {
        let b = &boards[i];
        if boards::needs_firmware(b) {
            say(format!(
                "  board {}: {}",
                i + 1,
                boards::next_step(b, i + 1)
            ));
            continue;
        }
        let linux = b.chip().is_some_and(|c| c.starts_with("linux-"));
        let result = if linux {
            enroll(b, mw, timeout_ms, a.dry_run, &mut **run, w)
        } else {
            claim(
                b,
                i + 1,
                a.key.as_deref(),
                mw,
                timeout_ms,
                a.dry_run,
                &mut **run,
            )
        };
        match result {
            Ok(Outcome::Done(what)) => say(format!("  board {}: ok: {what}", i + 1)),
            Ok(Outcome::Skipped(why)) => say(format!("  board {}: {why}", i + 1)),
            Err(e) => {
                say(format!("  board {}: FAILED: {e}", i + 1));
                failed += 1;
            }
        }
    }
    if failed > 0 {
        say(format!("{failed} board(s) not provisioned"));
        return 1;
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::boards::{candidates, parse_fields, testfs::Sys, usb_devices, usb_ttys};
    use crate::fleet::chain::testpki;
    use crate::fleet::run::fake::Fake;
    use std::io::{Read as _, Write as _};

    const NODE: &str = "00112233aabbccdd";
    const CN: &str = "kd240-00112233aabbccdd";

    struct FakeHttp {
        answers: Vec<Result<(u16, String), HttpError>>,
        calls: Vec<(String, String, String)>,
    }

    impl Http for FakeHttp {
        fn post_json(
            &mut self,
            url: &str,
            bearer: &str,
            body: &str,
        ) -> Result<(u16, String), HttpError> {
            self.calls.push((url.into(), bearer.into(), body.into()));
            self.answers.remove(0)
        }
    }

    /// A Linux board on a console port, a Pico, and a silent bridge.
    fn bench(tag: &str) -> (Sys, Vec<Board>) {
        let sys = Sys::new(tag);
        let kd = sys.device("1-1", "0403", "6011", "KD Carrier Card", "KD1");
        sys.tty(&kd, "ttyUSB1", 1, true);
        let pico = sys.device("1-2", "2e8a", "0009", "rp-base", "E661");
        sys.tty(&pico, "ttyACM0", 0, false);
        let bridge = sys.device("1-3", "10c4", "ea60", "CP2102", "0001");
        sys.tty(&bridge, "ttyUSB0", 0, true);
        let mut boards = candidates(&usb_ttys(sys.root()), &usb_devices(sys.root()));
        boards[0].info = Some(parse_fields(
            "chip: rp2350\nfirmware: rp-base 0.9\nABI: v9\npayload status: empty\n",
        ));
        boards[2].info = Some(parse_fields(&format!(
            "chip: linux-aarch64\nABI: v9\nnode: {NODE}\n"
        )));
        (sys, boards)
    }

    struct Pki {
        root_pem: String,
        csr: String,
        answer: String,
    }

    fn pki() -> Pki {
        let root = testpki::root("mesh root");
        let mid = testpki::issuing("mesh issuing", &root);
        let (key, csr) = testpki::csr(CN);
        let leaf = testpki::leaf(CN, &key, &mid);
        let answer =
            serde_json::json!({ "certificate": leaf, "ca": format!("{}{}", mid.pem, root.pem) })
                .to_string();
        Pki {
            root_pem: root.pem,
            csr,
            answer,
        }
    }

    fn now() -> i64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64
    }

    /// Runs `enroll` on the Linux board with the given environment and
    /// server answers; returns the result, the HTTP calls and the runner.
    fn enroll_with(
        vars: &[(&str, &str)],
        answers: Vec<Result<(u16, String), HttpError>>,
        run: Fake,
        dry_run: bool,
        token: Result<&str, &str>,
        p: &Pki,
    ) -> (Result<Outcome, String>, FakeHttp, Fake) {
        let (_sys, boards) = bench(&format!("enroll-{}", vars.len() * 100 + answers.len()));
        let var = |k: &str| {
            vars.iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| (*v).to_string())
        };
        let settings = Settings::new(&var, None);
        let mut http = FakeHttp {
            answers,
            calls: Vec::new(),
        };
        let mut run = run;
        let root_pem = p.root_pem.clone();
        let read = move |path: &str| {
            if path == "/ca.pem" {
                Ok(root_pem.clone())
            } else {
                Err(format!("{path}: no such file"))
            }
        };
        let mut token = || token.map(str::to_string).map_err(str::to_string);
        let mut id = || "0123456789abcdef".to_string();
        let r = {
            let mut w = World {
                settings: &settings,
                http: &mut http,
                token: &mut token,
                read: &read,
                request_id: &mut id,
                now: now(),
            };
            enroll(&boards[2], "mw", 300, dry_run, &mut run, &mut w)
        };
        (r, http, run)
    }

    const FULL: &[(&str, &str)] = &[
        ("MW_ZENOH_ROUTER", "tls/mesh.example:443"),
        ("MW_ADMIN_URL", "https://admin.example/"),
        ("MW_AUTH_ISSUER", "https://auth.example/realms/mw"),
        ("MW_PKI_CA", "/ca.pem"),
    ];

    #[test]
    fn a_linux_board_is_enrolled_end_to_end() {
        let p = pki();
        let run = Fake::default().on("sys/cert/csr", 0, &p.csr, "");
        let (r, http, run) = enroll_with(
            FULL,
            vec![Ok((200, p.answer.clone()))],
            run,
            false,
            Ok("tok-secret"),
            &p,
        );
        assert_eq!(
            r,
            Ok(Outcome::Done(format!(
                "enrolled as {CN}; the node uses it after its next start"
            )))
        );
        assert_eq!(
            run.seen[0],
            "mw ctl --port /dev/ttyUSB1 --timeout 300 request sys/cert/csr"
        );
        assert!(run.seen[1].starts_with("mw ctl --port /dev/ttyUSB1 --timeout 300 request sys/cert/install 'router=tls/mesh.example:443"), "{}", run.seen[1]);
        assert_eq!(
            run.seen[1].matches("BEGIN CERTIFICATE").count(),
            3,
            "leaf, issuing CA, root"
        );
        let (url, bearer, body) = &http.calls[0];
        assert_eq!(url, "https://admin.example/api/enroll");
        assert_eq!(bearer, "tok-secret");
        let sent: serde_json::Value = serde_json::from_str(body).unwrap();
        assert_eq!(sent["cn"], CN);
        assert_eq!(sent["request_id"], "0123456789abcdef");
        assert_eq!(sent["csr"], p.csr.as_str());
        assert!(
            !run.seen.iter().any(|l| l.contains("tok-secret")),
            "the token never reaches a command line"
        );
    }

    #[test]
    fn a_dropped_connection_is_retried_once_with_the_same_id() {
        let p = pki();
        let run = || Fake::default().on("sys/cert/csr", 0, &p.csr, "");
        let (r, http, _) = enroll_with(
            FULL,
            vec![
                Err(HttpError::Unreachable("connection reset".into())),
                Ok((200, p.answer.clone())),
            ],
            run(),
            false,
            Ok("t"),
            &p,
        );
        assert!(matches!(r, Ok(Outcome::Done(_))), "{r:?}");
        assert_eq!(http.calls.len(), 2);
        assert_eq!(
            http.calls[0].2, http.calls[1].2,
            "the same body, so the same request_id"
        );
        let (r, http, run) = enroll_with(
            FULL,
            vec![
                Err(HttpError::Unreachable("refused".into())),
                Err(HttpError::Unreachable("refused again".into())),
            ],
            run(),
            false,
            Ok("t"),
            &p,
        );
        assert_eq!(
            r.unwrap_err(),
            "the enrolment server at https://admin.example did not answer: refused again"
        );
        assert_eq!(http.calls.len(), 2);
        assert_eq!(run.seen.len(), 1, "nothing was installed");
    }

    #[test]
    fn refusals_from_the_server_are_reported_and_nothing_is_installed() {
        let p = pki();
        let run = || Fake::default().on("sys/cert/csr", 0, &p.csr, "");
        let one = |status: u16, body: &str| {
            let (r, _, run) = enroll_with(
                FULL,
                vec![Ok((status, body.to_string()))],
                run(),
                false,
                Ok("t"),
                &p,
            );
            assert_eq!(run.seen.len(), 1, "only the CSR request");
            r.unwrap_err()
        };
        assert_eq!(
            one(403, r#"{"error":"this user may not enrol nodes"}"#),
            "the enrolment server refused: HTTP 403 this user may not enrol nodes"
        );
        assert_eq!(one(500, "<html>"), "the enrolment server refused: HTTP 500");
        assert!(one(302, "").contains("redirect (HTTP 302); not followed"));
        assert_eq!(
            one(200, "[1,2]"),
            "the enrolment server's answer is not a JSON object"
        );
        assert_eq!(one(200, "{}"), "the certificate is not a PEM CERTIFICATE");
        // Another CA's chain: refused by the pin.
        let other = pki();
        assert!(one(200, &other.answer).contains("not the pinned one"));
    }

    #[test]
    fn what_is_missing_is_a_skip_or_a_named_error() {
        let p = pki();
        let csr = || Fake::default().on("sys/cert/csr", 0, &p.csr, "");
        let without = |name: &str| -> Vec<(&str, &str)> {
            FULL.iter().copied().filter(|(n, _)| *n != name).collect()
        };
        let ok = vec![Ok((200, p.answer.clone()))];

        let (r, http, run) = enroll_with(
            &without("MW_ZENOH_ROUTER"),
            ok.clone(),
            csr(),
            false,
            Ok("t"),
            &p,
        );
        assert!(
            matches!(&r, Ok(Outcome::Skipped(w)) if w.contains("MW_ZENOH_ROUTER is not set")),
            "{r:?}"
        );
        assert!(http.calls.is_empty() && run.seen.is_empty());
        let (r, ..) = enroll_with(
            &without("MW_ADMIN_URL"),
            ok.clone(),
            csr(),
            false,
            Ok("t"),
            &p,
        );
        assert!(
            matches!(&r, Ok(Outcome::Skipped(w)) if w.contains("MW_ADMIN_URL is not set")),
            "{r:?}"
        );
        // No pin: refused before the board is asked for anything.
        let (r, _, run) = enroll_with(&without("MW_PKI_CA"), ok.clone(), csr(), false, Ok("t"), &p);
        assert!(
            r.unwrap_err()
                .contains("refusing to enrol without a pinned mesh CA")
        );
        assert!(run.seen.is_empty());
        // The digest pins as well as the file.
        let digest = chain::pinned(Some(&p.root_pem), None).unwrap().unwrap();
        let mut vars = without("MW_PKI_CA");
        vars.push(("MW_MESH_CA_SHA256", &digest));
        let (r, ..) = enroll_with(&vars, ok.clone(), csr(), false, Ok("t"), &p);
        assert!(matches!(r, Ok(Outcome::Done(_))), "{r:?}");
        // An unreadable CA file, a missing issuer, no sign-in, a bad URL.
        let mut vars = without("MW_PKI_CA");
        vars.push(("MW_PKI_CA", "/nope.pem"));
        let (r, ..) = enroll_with(&vars, ok.clone(), csr(), false, Ok("t"), &p);
        assert_eq!(r.unwrap_err(), "MW_PKI_CA: /nope.pem: no such file");
        let (r, http, _) = enroll_with(
            &without("MW_AUTH_ISSUER"),
            ok.clone(),
            csr(),
            false,
            Ok("t"),
            &p,
        );
        assert!(r.unwrap_err().contains("MW_AUTH_ISSUER is not set"));
        assert!(http.calls.is_empty());
        let (r, http, _) = enroll_with(FULL, ok.clone(), csr(), false, Err("not signed in"), &p);
        assert_eq!(
            r.unwrap_err(),
            "no sign-in (not signed in); run: mw ctl auth login"
        );
        assert!(http.calls.is_empty());
        let mut vars = without("MW_ADMIN_URL");
        vars.push(("MW_ADMIN_URL", "http://admin.example"));
        let (r, http, _) = enroll_with(&vars, ok.clone(), csr(), false, Ok("t"), &p);
        assert!(
            r.unwrap_err()
                .contains("MW_ADMIN_URL must be https://<host>")
        );
        assert!(
            http.calls.is_empty(),
            "the token is not sent to a plain-http host"
        );
    }

    #[test]
    fn the_board_side_failures_are_named() {
        let p = pki();
        let ok = || vec![Ok((200, p.answer.clone()))];
        let (r, ..) = enroll_with(
            FULL,
            ok(),
            Fake::default().on("sys/cert/csr", 1, "", "timeout\n"),
            false,
            Ok("t"),
            &p,
        );
        assert_eq!(r.unwrap_err(), "no CSR from the board: timeout");
        let run = Fake::default().on("sys/cert/csr", 0, &p.csr, "").on(
            "sys/cert/install",
            1,
            "",
            "denied\n",
        );
        let (r, ..) = enroll_with(FULL, ok(), run, false, Ok("t"), &p);
        assert_eq!(r.unwrap_err(), "install refused: denied");
        let (r, ..) = enroll_with(
            FULL,
            ok(),
            Fake::default().missing("sys/cert/csr"),
            false,
            Ok("t"),
            &p,
        );
        assert!(r.unwrap_err().contains("not installed"));
        // A dry run asks the board for nothing.
        let (r, http, run) = enroll_with(FULL, ok(), Fake::default(), true, Ok("t"), &p);
        assert_eq!(
            r,
            Ok(Outcome::Skipped(format!(
                "dry run: would enrol it as {CN} through https://admin.example/"
            )))
        );
        assert!(http.calls.is_empty() && run.seen.is_empty());
    }

    #[test]
    fn a_node_id_must_be_sixteen_lowercase_hex() {
        assert!(is_node_id(NODE));
        for bad in [
            "",
            "00112233AABBCCDD",
            "00112233aabbccd",
            "00112233aabbccddee",
            "0011223g aabbccd",
        ] {
            assert!(!is_node_id(bad), "{bad}");
        }
        let (_sys, mut boards) = bench("nodeid");
        boards[2].info = Some(parse_fields("chip: linux-aarch64\nABI: v9\n"));
        let var = |k: &str| {
            FULL.iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| (*v).to_string())
        };
        let settings = Settings::new(&var, None);
        let mut http = FakeHttp {
            answers: vec![],
            calls: vec![],
        };
        let mut token = || Ok("t".to_string());
        let mut id = || "id".to_string();
        let read = |_: &str| Err("unused".to_string());
        let mut w = World {
            settings: &settings,
            http: &mut http,
            token: &mut token,
            read: &read,
            request_id: &mut id,
            now: 0,
        };
        let e = enroll(&boards[2], "mw", 300, false, &mut Fake::default(), &mut w).unwrap_err();
        assert!(e.contains("is not 16 lowercase hex digits"), "{e}");
    }

    #[test]
    fn a_microcontroller_is_claimed_when_unclaimed_and_given_a_key() {
        let (_sys, boards) = bench("claim");
        let pico = &boards[0];
        let unclaimed = || Fake::default().on("trust info", 0, "trust:            unclaimed\n", "");

        let mut run = unclaimed();
        let r = claim(pico, 1, Some("/k/sign.key"), "mw", 300, false, &mut run);
        assert_eq!(
            r,
            Ok(Outcome::Done(
                "claimed: pinned the key in /k/sign.key".into()
            ))
        );
        assert_eq!(
            run.seen,
            [
                "mw ctl --port /dev/ttyACM0 --timeout 300 trust info",
                "mw ctl --port /dev/ttyACM0 --timeout 300 trust claim --key /k/sign.key"
            ]
        );
        // No key: say how; a dry run: say what; neither claims.
        let mut run = unclaimed();
        let r = claim(pico, 1, None, "mw", 300, false, &mut run).unwrap();
        assert!(
            matches!(&r, Outcome::Skipped(w) if w.contains("mw fleet provision 1 --key <keyfile>")),
            "{r:?}"
        );
        let r = claim(pico, 1, Some("k"), "mw", 300, true, &mut run).unwrap();
        assert_eq!(
            r,
            Outcome::Skipped("dry run: would pin the key in k".into())
        );
        assert!(!run.seen.iter().any(|l| l.contains("claim")));
        // Already claimed: nothing to do.
        let mut run = Fake::default().on(
            "trust info",
            0,
            "trust:            claimed\nlast version:     7\n",
            "",
        );
        let r = claim(pico, 1, Some("k"), "mw", 300, false, &mut run).unwrap();
        assert!(
            matches!(&r, Outcome::Skipped(w) if w.starts_with("already claimed (claimed)")),
            "{r:?}"
        );
        assert_eq!(run.seen.len(), 1);
        // Failures.
        let e = claim(
            pico,
            1,
            None,
            "mw",
            300,
            false,
            &mut Fake::default().on("trust info", 1, "", "timeout"),
        )
        .unwrap_err();
        assert_eq!(e, "trust info: timeout");
        let e = claim(
            pico,
            1,
            None,
            "mw",
            300,
            false,
            &mut Fake::default().on("trust info", 0, "nothing\n", ""),
        )
        .unwrap_err();
        assert!(e.contains("did not say"), "{e}");
        let mut run = unclaimed().on("trust claim", 1, "", "refused: hold BOOT for 3 s\n");
        let e = claim(pico, 1, Some("k"), "mw", 300, false, &mut run).unwrap_err();
        assert_eq!(e, "trust claim: refused: hold BOOT for 3 s");
        assert!(
            claim(
                pico,
                1,
                None,
                "mw",
                300,
                false,
                &mut Fake::default().missing("trust info")
            )
            .is_err()
        );
    }

    fn provision_with(
        a: &Args,
        run: &mut Fake,
        boards: &[Board],
    ) -> (u8, Vec<String>, Vec<String>) {
        let var = |_: &str| None;
        let settings = Settings::new(&var, None);
        let mut http = FakeHttp {
            answers: vec![],
            calls: vec![],
        };
        let mut token = || Err("unused".to_string());
        let mut id = || "id".to_string();
        let read = |_: &str| Err("unused".to_string());
        let mut w = World {
            settings: &settings,
            http: &mut http,
            token: &mut token,
            read: &read,
            request_id: &mut id,
            now: 0,
        };
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = {
            let mut cx = Ctx {
                mw: "mw",
                timeout_ms: 300,
                run,
                say: &mut |l| out.push(l),
                warn: &mut |l| err.push(l),
            };
            provision(boards, a, &mut cx, &mut w)
        };
        (code, out, err)
    }

    #[test]
    fn provision_walks_every_board_and_says_what_each_needs() {
        let (_sys, boards) = bench("walk");
        let mut run = Fake::default().on("trust info", 0, "trust:            unclaimed\n", "");
        let (code, out, _) = provision_with(
            &Args {
                key: Some("k".into()),
                ..Args::default()
            },
            &mut run,
            &boards,
        );
        let text = out.join("\n");
        assert_eq!(code, 0, "{text}");
        assert!(text.starts_with("USB: 3 board(s)"), "{text}");
        assert!(
            text.contains("board 1: ok: claimed: pinned the key in k"),
            "{text}"
        );
        assert!(
            text.contains("board 2: next: mw fleet flash 2   (silent"),
            "{text}"
        );
        assert!(
            text.contains("board 3: no mesh identity: MW_ZENOH_ROUTER is not set"),
            "{text}"
        );

        // One board by index; a failure is counted.
        let mut run = Fake::default().on("trust info", 1, "", "timeout");
        let (code, out, _) = provision_with(
            &Args {
                index: Some("1".into()),
                ..Args::default()
            },
            &mut run,
            &boards,
        );
        assert_eq!(code, 1);
        assert!(
            out.iter()
                .any(|l| l == "  board 1: FAILED: trust info: timeout"),
            "{out:?}"
        );
        assert_eq!(out.last().unwrap(), "1 board(s) not provisioned");
        assert!(!out.iter().any(|l| l.contains("board 3:")));

        let (code, _, err) = provision_with(
            &Args {
                index: Some("9".into()),
                ..Args::default()
            },
            &mut Fake::default(),
            &boards,
        );
        assert_eq!(code, 1);
        assert!(err[0].contains("mw fleet provision: no board with index 9"));
    }

    /// One request against a real socket: the real client sends the
    /// bearer token and JSON, reads the status and body, and does not
    /// follow a redirect.
    #[test]
    fn the_real_client_posts_and_never_follows_a_redirect() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let mut seen = Vec::new();
            for reply in [
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}",
                "HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/elsewhere\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            ] {
                let (mut s, _) = listener.accept().unwrap();
                let mut req = Vec::new();
                let mut buf = [0u8; 1024];
                // Headers, then the 9-byte body.
                while !String::from_utf8_lossy(&req).contains("\r\n\r\n{\"a\":\"b\"}") {
                    let n = s.read(&mut buf).unwrap();
                    assert!(n > 0, "the client closed early");
                    req.extend_from_slice(&buf[..n]);
                }
                seen.push(String::from_utf8_lossy(&req).to_lowercase());
                s.write_all(reply.as_bytes()).unwrap();
            }
            seen
        });
        let url = format!("http://127.0.0.1:{port}/api/enroll");
        let mut https = Https;
        assert_eq!(
            https.post_json(&url, "tok", "{\"a\":\"b\"}"),
            Ok((200, "{\"ok\":true}".to_string()))
        );
        assert_eq!(
            https.post_json(&url, "tok", "{\"a\":\"b\"}").unwrap().0,
            302
        );
        let seen = server.join().unwrap();
        assert!(
            seen[0].starts_with("post /api/enroll http/1.1"),
            "{}",
            seen[0]
        );
        assert!(seen[0].contains("authorization: bearer tok"), "{}", seen[0]);
        assert!(
            seen[0].contains("content-type: application/json"),
            "{}",
            seen[0]
        );
        // Nothing listens there: an error, without the URL's query or the token.
        let e = https
            .post_json("http://127.0.0.1:1/api/enroll", "tok", "{}")
            .unwrap_err();
        assert!(!e.to_string().contains("tok"), "{e}");
    }
}
