//! The enrolment API: the server a middleware node provisions to.
//!
//! The same contract `scripts/demo/admin.py` implements and
//! `mw fleet provision` (and `mw ctl enroll`) speaks:
//!
//! ```text
//! POST /api/enroll   {"cn": "kd240-<16 hex>", "csr": "<PEM>"[, "request_id": "..."]}
//!                    Authorization: Bearer <the owner's access token>
//!                    -> {"certificate": PEM, "ca": PEM}
//! GET  /healthz      -> {"ok": true}
//! ```
//!
//! For each request it asks the issuer whether the token is active (RFC
//! 7662), requires the token's email to be **the owner's** — one owner,
//! no groups — checks the CN is a node name, and has the issuing CA sign
//! the CSR. A repeated `request_id` gets the first answer again, not a
//! second signature; the same id for another request is refused. Every
//! decision is logged with the email and the CN, never a token.

use super::http::{Request, Response};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::Mutex;

/// Answers remembered for `request_id` repeats.
pub const SEEN_MAX: usize = 256;
/// Enrolment requests accepted per [`RATE_WINDOW_S`], from anyone: a
/// home has a handful of nodes, and each request costs an introspection.
pub const RATE_MAX: usize = 30;
/// The rate limit's window.
pub const RATE_WINDOW_S: u64 = 60;

/// Asks the issuer about a token.
pub trait Introspect: Sync {
    /// The issuer's RFC 7662 answer, or `None` when it cannot be asked.
    fn introspect(&self, token: &str) -> Option<Value>;
}

/// Signs a node's certificate request.
pub trait Sign: Sync {
    /// The certificate for `csr` as `cn`, and the CA chain that goes with
    /// it (the issuing CA, then the root when there is one), both PEM.
    fn sign(&self, csr: &str, cn: &str) -> Result<(String, String), String>;
}

/// `kd240-` and 16 lowercase hex digits: a node's name.
pub fn cn_ok(cn: &str) -> bool {
    cn.strip_prefix("kd240-").is_some_and(|id| {
        id.len() == 16
            && id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

/// 8 to 64 of `[A-Za-z0-9-]`.
pub fn request_id_ok(id: &str) -> bool {
    (8..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

struct Seen {
    id: String,
    cn: String,
    csr: String,
    answer: Value,
}

/// The enrolment server's state and its collaborators.
pub struct Enrol<'a> {
    /// The issuer a token must name (`iss`).
    pub issuer: String,
    /// The one email that may enrol nodes.
    pub owner: String,
    pub auth: &'a dyn Introspect,
    pub signer: &'a dyn Sign,
    /// The journal: one line per decision.
    pub log: &'a (dyn Fn(String) + Sync),
    /// Seconds, monotonic enough for a rate window.
    pub now: &'a (dyn Fn() -> u64 + Sync),
    seen: Mutex<VecDeque<Seen>>,
    recent: Mutex<VecDeque<u64>>,
}

impl<'a> Enrol<'a> {
    pub fn new(
        issuer: &str,
        owner: &str,
        auth: &'a dyn Introspect,
        signer: &'a dyn Sign,
        log: &'a (dyn Fn(String) + Sync),
        now: &'a (dyn Fn() -> u64 + Sync),
    ) -> Enrol<'a> {
        Enrol {
            issuer: issuer.trim_end_matches('/').to_string(),
            owner: owner.to_string(),
            auth,
            signer,
            log,
            now,
            seen: Mutex::new(VecDeque::new()),
            recent: Mutex::new(VecDeque::new()),
        }
    }

    /// Whether one more request fits the window; counts it when it does.
    fn admit(&self) -> bool {
        let now = (self.now)();
        let mut recent = self.recent.lock().unwrap_or_else(|e| e.into_inner());
        while recent
            .front()
            .is_some_and(|t| now.saturating_sub(*t) >= RATE_WINDOW_S)
        {
            recent.pop_front();
        }
        if recent.len() >= RATE_MAX {
            return false;
        }
        recent.push_back(now);
        true
    }

    /// Answers one request.
    pub fn handle(&self, req: &Request) -> Response {
        match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/healthz") => Response::json(200, &json!({ "ok": true })),
            ("POST", "/api/enroll") => self.enroll(req),
            _ => Response::error(404, "not found"),
        }
    }

    fn enroll(&self, req: &Request) -> Response {
        let log = self.log;
        if !self.admit() {
            log("refused: too many enrolment requests".into());
            return Response::error(429, "too many requests; try again in a minute");
        }
        let Some(token) = req.bearer().filter(|t| t.len() >= 8) else {
            log("refused: no bearer token".into());
            return Response::error(401, "a bearer token is required");
        };
        let Some(info) = self.auth.introspect(token) else {
            return Response::error(502, "the identity provider did not answer");
        };
        let issuer = info
            .get("iss")
            .and_then(Value::as_str)
            .map(|s| s.trim_end_matches('/'));
        if info.get("active") != Some(&Value::Bool(true)) || issuer != Some(self.issuer.as_str()) {
            log("refused: token not active".into());
            return Response::error(401, "the token is not valid");
        }
        let email = info
            .get("email")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if email.is_empty() || email != self.owner {
            log(format!("refused: {email:?} may not enrol nodes"));
            return Response::error(403, "this user may not enrol nodes");
        }
        if req.body.is_empty() {
            return Response::error(400, "bad request size");
        }
        let body: Option<Value> = serde_json::from_slice(&req.body).ok();
        let field = |k: &str| body.as_ref()?.get(k)?.as_str().map(str::to_string);
        let (Some(cn), Some(csr)) = (field("cn"), field("csr")) else {
            return Response::error(400, "expected {cn, csr}");
        };
        let rid = match body.as_ref().and_then(|b| b.get("request_id")) {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if request_id_ok(s) => Some(s.clone()),
            Some(_) => return Response::error(400, "request_id must be 8-64 of [A-Za-z0-9-]"),
        };
        if !cn_ok(&cn) {
            let shown: String = cn.chars().take(40).collect();
            log(format!("refused: {email} asked for CN {shown:?}"));
            return Response::error(400, "the CN must be kd240-<16 lowercase hex digits>");
        }
        if !csr.contains("BEGIN CERTIFICATE REQUEST") {
            return Response::error(400, "csr is not a PEM certificate request");
        }
        // Held across the signature: one token session at a time, and a
        // retry that races its own first attempt waits for that answer.
        let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(prior) = rid
            .as_ref()
            .and_then(|id| seen.iter().find(|s| &s.id == id))
        {
            if prior.cn != cn || prior.csr != csr {
                log(format!(
                    "refused: request_id reused by {email} for another request"
                ));
                return Response::error(409, "request_id was used for another request");
            }
            log(format!(
                "{email} repeated the enrolment of {cn}: the first answer again"
            ));
            return Response::json(200, &prior.answer);
        }
        let (certificate, ca) = match self.signer.sign(&csr, &cn) {
            Ok(pair) => pair,
            Err(e) => {
                let tail: String = e
                    .chars()
                    .rev()
                    .take(300)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect();
                log(format!("signing {cn} failed: {tail}"));
                return Response::error(500, "signing failed");
            }
        };
        let answer = json!({ "certificate": certificate, "ca": ca });
        if let Some(id) = rid {
            if seen.len() >= SEEN_MAX {
                seen.pop_front();
            }
            seen.push_back(Seen {
                id,
                cn: cn.clone(),
                csr,
                answer: answer.clone(),
            });
        }
        log(format!("{email} enrolled {cn}"));
        Response::json(200, &answer)
    }
}

#[cfg(test)]
pub mod fakes {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// An issuer that knows two tokens: the owner's and a stranger's.
    pub struct Issuer {
        pub up: bool,
    }
    pub const ISS: &str = "http://127.0.0.1:1/realms/home";
    pub const OWNER: &str = "owner@home.example";

    impl Introspect for Issuer {
        fn introspect(&self, token: &str) -> Option<Value> {
            if !self.up {
                return None;
            }
            Some(match token {
                "owner-token" => json!({ "active": true, "iss": ISS, "email": OWNER }),
                "stranger-token" => {
                    json!({ "active": true, "iss": ISS, "email": "guest@home.example" })
                }
                "nameless-token" => json!({ "active": true, "iss": ISS }),
                "elsewhere-token" => {
                    json!({ "active": true, "iss": "http://127.0.0.1:2/realms/other", "email": OWNER })
                }
                "truthy-token" => json!({ "active": "true", "iss": ISS, "email": OWNER }),
                _ => json!({ "active": false }),
            })
        }
    }

    /// A signer that counts its signatures.
    #[derive(Default)]
    pub struct Signer {
        pub signed: AtomicUsize,
        pub broken: bool,
    }

    impl Sign for Signer {
        fn sign(&self, _csr: &str, cn: &str) -> Result<(String, String), String> {
            if self.broken {
                return Err("the token said no".into());
            }
            let n = self.signed.fetch_add(1, Ordering::SeqCst) + 1;
            Ok((format!("CERT {cn} #{n}"), "ISSUING\nROOT\n".into()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fakes::*;
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicU64, Ordering};

    const CN: &str = "kd240-0011223344556677";
    const CSR: &str =
        "-----BEGIN CERTIFICATE REQUEST-----\\nAAAA\\n-----END CERTIFICATE REQUEST-----\\n";

    fn post(token: Option<&str>, body: &str) -> Request {
        let mut headers = BTreeMap::new();
        if let Some(t) = token {
            headers.insert("authorization".to_string(), format!("Bearer {t}"));
        }
        Request {
            method: "POST".into(),
            path: "/api/enroll".into(),
            query: String::new(),
            headers,
            body: body.as_bytes().to_vec(),
        }
    }

    fn body(cn: &str, csr: &str, rid: Option<&str>) -> String {
        match rid {
            Some(r) => format!(r#"{{"cn":"{cn}","csr":"{csr}","request_id":"{r}"}}"#),
            None => format!(r#"{{"cn":"{cn}","csr":"{csr}"}}"#),
        }
    }

    struct Rig {
        issuer: Issuer,
        signer: Signer,
        lines: Mutex<Vec<String>>,
        clock: AtomicU64,
    }

    impl Rig {
        fn new() -> Rig {
            Rig {
                issuer: Issuer { up: true },
                signer: Signer::default(),
                lines: Mutex::new(Vec::new()),
                clock: AtomicU64::new(1000),
            }
        }
    }

    /// Runs `f` against a server over `rig`.
    fn with<R>(rig: &Rig, f: impl FnOnce(&Enrol<'_>) -> R) -> R {
        let log = |l: String| rig.lines.lock().unwrap().push(l);
        let now = || rig.clock.load(Ordering::SeqCst);
        f(&Enrol::new(
            &format!("{ISS}/"),
            OWNER,
            &rig.issuer,
            &rig.signer,
            &log,
            &now,
        ))
    }

    fn said(resp: &Response) -> (u16, Value) {
        (resp.status, serde_json::from_slice(&resp.body).unwrap())
    }

    #[test]
    fn names_are_checked() {
        assert!(cn_ok(CN));
        for bad in [
            "kd240-001122334455667",
            "kd240-00112233445566778",
            "kd240-001122334455667G",
            "kd240-001122334455667A",
            "tool-0011223344556677",
            "",
            "kd240-",
        ] {
            assert!(!cn_ok(bad), "{bad}");
        }
        assert!(request_id_ok("abcd-1234") && request_id_ok(&"a".repeat(64)));
        for bad in ["short", "has space1", "under_score1", &"a".repeat(65)] {
            assert!(!request_id_ok(bad), "{bad}");
        }
    }

    #[test]
    fn the_owner_enrols_a_node() {
        let rig = Rig::new();
        with(&rig, |e| {
            let (status, v) = said(&e.handle(&post(Some("owner-token"), &body(CN, CSR, None))));
            assert_eq!(status, 200);
            assert_eq!(
                v,
                json!({ "certificate": format!("CERT {CN} #1"), "ca": "ISSUING\nROOT\n" })
            );
            let health = Request {
                method: "GET".into(),
                path: "/healthz".into(),
                query: String::new(),
                headers: BTreeMap::new(),
                body: vec![],
            };
            assert_eq!(said(&e.handle(&health)), (200, json!({ "ok": true })));
        });
        assert_eq!(
            *rig.lines.lock().unwrap(),
            [format!("{OWNER} enrolled {CN}")]
        );
    }

    /// `admin.py`'s behaviour table, row for row.
    #[test]
    fn every_refusal_has_its_status() {
        let rig = Rig::new();
        with(&rig, |e| {
            let ok = body(CN, CSR, None);
            let cases: Vec<(Request, u16, &str)> = vec![
                (post(None, &ok), 401, "a bearer token is required"),
                (post(Some("short"), &ok), 401, "a bearer token is required"),
                (
                    post(Some("expired-token"), &ok),
                    401,
                    "the token is not valid",
                ),
                (
                    post(Some("elsewhere-token"), &ok),
                    401,
                    "the token is not valid",
                ),
                (
                    post(Some("truthy-token"), &ok),
                    401,
                    "the token is not valid",
                ),
                (
                    post(Some("stranger-token"), &ok),
                    403,
                    "this user may not enrol nodes",
                ),
                (
                    post(Some("nameless-token"), &ok),
                    403,
                    "this user may not enrol nodes",
                ),
                (post(Some("owner-token"), ""), 400, "bad request size"),
                (
                    post(Some("owner-token"), "not json"),
                    400,
                    "expected {cn, csr}",
                ),
                (
                    post(Some("owner-token"), r#"{"cn":"x"}"#),
                    400,
                    "expected {cn, csr}",
                ),
                (
                    post(Some("owner-token"), r#"{"cn":5,"csr":"x"}"#),
                    400,
                    "expected {cn, csr}",
                ),
                (
                    post(Some("owner-token"), r#"[1,2]"#),
                    400,
                    "expected {cn, csr}",
                ),
                (
                    post(Some("owner-token"), &body(CN, CSR, Some("short"))),
                    400,
                    "request_id must be 8-64 of [A-Za-z0-9-]",
                ),
                (
                    post(
                        Some("owner-token"),
                        &format!(r#"{{"cn":"{CN}","csr":"{CSR}","request_id":7}}"#),
                    ),
                    400,
                    "request_id must be 8-64 of [A-Za-z0-9-]",
                ),
                (
                    post(Some("owner-token"), &body("kd240-XYZ", CSR, None)),
                    400,
                    "the CN must be kd240-<16 lowercase hex digits>",
                ),
                (
                    post(Some("owner-token"), &body(CN, "not a csr", None)),
                    400,
                    "csr is not a PEM certificate request",
                ),
            ];
            for (req, status, why) in cases {
                assert_eq!(
                    said(&e.handle(&req)),
                    (status, json!({ "error": why })),
                    "{:?}",
                    String::from_utf8_lossy(&req.body)
                );
            }
            for (method, path) in [
                ("GET", "/"),
                ("GET", "/api/enroll"),
                ("POST", "/healthz"),
                ("PUT", "/api/enroll"),
                ("POST", "/api/other"),
            ] {
                let req = Request {
                    method: method.into(),
                    path: path.into(),
                    query: String::new(),
                    headers: BTreeMap::new(),
                    body: vec![],
                };
                assert_eq!(
                    said(&e.handle(&req)),
                    (404, json!({ "error": "not found" })),
                    "{method} {path}"
                );
            }
        });
        assert_eq!(
            rig.signer.signed.load(Ordering::SeqCst),
            0,
            "nothing refused was signed"
        );
        let lines = rig.lines.lock().unwrap().join("\n");
        assert!(
            lines.contains("refused: \"guest@home.example\" may not enrol nodes"),
            "{lines}"
        );
        assert!(
            lines.contains(&format!("refused: {OWNER} asked for CN \"kd240-XYZ\"")),
            "{lines}"
        );
        assert!(
            !lines.contains("-token"),
            "a token reached the log: {lines}"
        );
    }

    #[test]
    fn a_silent_issuer_and_a_failing_signer_are_server_errors() {
        let mut rig = Rig::new();
        rig.issuer.up = false;
        with(&rig, |e| {
            let r = e.handle(&post(Some("owner-token"), &body(CN, CSR, None)));
            assert_eq!(
                said(&r),
                (
                    502,
                    json!({ "error": "the identity provider did not answer" })
                )
            );
        });
        let mut rig = Rig::new();
        rig.signer.broken = true;
        with(&rig, |e| {
            let r = e.handle(&post(
                Some("owner-token"),
                &body(CN, CSR, Some("retry-0001")),
            ));
            assert_eq!(said(&r), (500, json!({ "error": "signing failed" })));
            // A failure is not remembered: the retry signs.
            assert!(e.seen.lock().unwrap().is_empty());
        });
        assert_eq!(
            *rig.lines.lock().unwrap(),
            [format!("signing {CN} failed: the token said no")]
        );
    }

    #[test]
    fn a_repeat_gets_the_first_answer_and_a_reused_id_is_refused() {
        let rig = Rig::new();
        with(&rig, |e| {
            let first = said(&e.handle(&post(
                Some("owner-token"),
                &body(CN, CSR, Some("retry-0001")),
            )));
            let again = said(&e.handle(&post(
                Some("owner-token"),
                &body(CN, CSR, Some("retry-0001")),
            )));
            assert_eq!(first, again);
            assert_eq!(first.1["certificate"], format!("CERT {CN} #1"));
            let other = said(&e.handle(&post(
                Some("owner-token"),
                &body("kd240-ffffffffffffffff", CSR, Some("retry-0001")),
            )));
            assert_eq!(
                other,
                (
                    409,
                    json!({ "error": "request_id was used for another request" })
                )
            );
            let other = said(&e.handle(&post(
                Some("owner-token"),
                &body(CN, &format!("{CSR}x"), Some("retry-0001")),
            )));
            assert_eq!(other.0, 409);
            // Without an id every request is its own signature; null is no id.
            let plain = said(&e.handle(&post(Some("owner-token"), &body(CN, CSR, None))));
            assert_eq!(plain.1["certificate"], format!("CERT {CN} #2"));
            let null = format!(r#"{{"cn":"{CN}","csr":"{CSR}","request_id":null}}"#);
            assert_eq!(
                said(&e.handle(&post(Some("owner-token"), &null))).1["certificate"],
                format!("CERT {CN} #3")
            );
        });
        assert_eq!(rig.signer.signed.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn the_replay_cache_forgets_the_oldest() {
        let rig = Rig::new();
        with(&rig, |e| {
            for i in 0..=SEEN_MAX {
                rig.clock.fetch_add(RATE_WINDOW_S, Ordering::SeqCst);
                let r = e.handle(&post(
                    Some("owner-token"),
                    &body(CN, CSR, Some(&format!("request-{i:04}"))),
                ));
                assert_eq!(r.status, 200);
            }
            assert_eq!(e.seen.lock().unwrap().len(), SEEN_MAX);
            rig.clock.fetch_add(RATE_WINDOW_S, Ordering::SeqCst);
            // The newest is remembered, the first is signed afresh.
            let n = rig.signer.signed.load(Ordering::SeqCst);
            e.handle(&post(
                Some("owner-token"),
                &body(CN, CSR, Some(&format!("request-{SEEN_MAX:04}"))),
            ));
            assert_eq!(rig.signer.signed.load(Ordering::SeqCst), n);
            e.handle(&post(
                Some("owner-token"),
                &body(CN, CSR, Some("request-0000")),
            ));
            assert_eq!(rig.signer.signed.load(Ordering::SeqCst), n + 1);
        });
    }

    #[test]
    fn requests_are_rate_limited_before_the_issuer_is_asked() {
        let rig = Rig::new();
        with(&rig, |e| {
            for _ in 0..RATE_MAX {
                assert_eq!(e.handle(&post(Some("expired-token"), "{}")).status, 401);
            }
            let r = e.handle(&post(Some("owner-token"), &body(CN, CSR, None)));
            assert_eq!(
                said(&r),
                (
                    429,
                    json!({ "error": "too many requests; try again in a minute" })
                )
            );
            // Health is never limited, and the window moves on.
            let health = Request {
                method: "GET".into(),
                path: "/healthz".into(),
                query: String::new(),
                headers: BTreeMap::new(),
                body: vec![],
            };
            assert_eq!(e.handle(&health).status, 200);
            rig.clock.fetch_add(RATE_WINDOW_S, Ordering::SeqCst);
            assert_eq!(
                e.handle(&post(Some("owner-token"), &body(CN, CSR, None)))
                    .status,
                200
            );
        });
        assert!(
            rig.lines
                .lock()
                .unwrap()
                .contains(&"refused: too many enrolment requests".to_string())
        );
    }
}
