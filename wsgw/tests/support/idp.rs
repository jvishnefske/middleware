//! The stand-in identity provider: `scripts/demo/idp.py` on a reserved
//! port, plus the RFC 8628 device-code login driven from Rust.
//!
//! # Why the real script and not a mock
//!
//! `docs/wsgw.md` §3 lists eight token checks in order, and five of them
//! read claims an introspection answer either carries or does not:
//! `active`, `iss`, `azp`/`client_id`, `aud`, `email_verified`, `email`.
//! A mock written here would carry whatever this module remembered to put
//! in it, and the first claim it forgot would turn a refusal into a pass.
//! `scripts/demo/idp.py` is the same stand-in `docs/demo.md` runs and it
//! deliberately mirrors the deployed realm — including, in its own words,
//! "the five claims a resource server here actually checks … because the
//! deployed realm does and a stand-in that omitted them would let a check
//! pass in the demo that fails in production".
//!
//! Two of its users matter to this endpoint:
//!
//! * [`OPERATOR_EMAIL`] — verified, and therefore the one that gets past
//!   check 7 (`email_verified`);
//! * [`INTRUDER_EMAIL`] — a real account with a real password whose
//!   address was **never verified**, which is how `403 email-unverified`
//!   gets something real to refuse.
//!
//! # The login, and how it differs from `scripts/demo/demo.sh`
//!
//! `demo.sh`'s `login_as` drives `mwctl auth login` and scrapes the user
//! code out of its output, because its subject is `mwctl`. This rig's
//! subject is a browser: `docs/wsgw.md` §2.1 has the page obtain a bearer
//! and `POST /api/session` with it, and nothing in that path involves
//! `mwctl`. So [`Idp::login`] makes the device-authorization request
//! itself — which returns the `user_code` in JSON, so there is nothing to
//! scrape — and then does the one thing `demo.sh` does that a browser
//! also does: `POST <issuer>/device` with `user_code`, `username` and
//! `password`. It then redeems the device code for an access token. Same
//! three requests, same order, no `mwctl auth` feature needed in the
//! build.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use super::{free_port, wait_until};

/// `scripts/demo/idp.py`, relative to the repository root.
pub const SCRIPT: &str = "scripts/demo/idp.py";

/// The public client the device grant is made as (`PUBLIC_CLIENTS` in the
/// script). This is the value `azp` carries, and therefore what
/// `MW_WSGW_CLIENTS` must list.
pub const CLIENT_ID: &str = "mwctl";

/// The resource server that may introspect, as `id:secret` —
/// `MW_WSGW_INTROSPECT_CLIENT`'s shape (`docs/wsgw.md` §3).
pub const INTROSPECT_CLIENT: &str = "admin-api:admin-secret";

/// The audience `mw-wsgw` must be named in, and therefore the value of
/// `MW_WSGW_AUDIENCE`. The script's `AUDIENCES` is `["admin", "mw-wsgw"]`,
/// a *list*, which is the shape Keycloak sends for more than one.
pub const AUDIENCE: &str = "mw-wsgw";

/// The verified operator. `MW_WSGW_ALLOW` lists this address.
pub const OPERATOR_EMAIL: &str = "operator@demo.local";
/// Its password.
pub const OPERATOR_PASSWORD: &str = "operator-pass";

/// The account whose address the provider never verified.
pub const INTRUDER_EMAIL: &str = "intruder@demo.local";
/// Its password. The sign-in succeeds; `email_verified` is false.
pub const INTRUDER_PASSWORD: &str = "intruder-pass";

/// The realm path the script serves, appended to the origin to make the
/// issuer. A token whose `iss` is not exactly this is refused
/// (`docs/wsgw.md` §3, check 4), so it is spelled once here.
pub const REALM: &str = "/realms/demo";

/// How long the rig waits for `/healthz` to answer.
const HEALTH_BUDGET: Duration = Duration::from_secs(30);

/// How long one HTTP request to the stand-in may take. Loopback and a
/// `ThreadingHTTPServer`, so this is a bound on a hang, not a budget.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);

/// A running `idp.py`, killed and reaped on drop.
pub struct Idp {
    /// `https://127.0.0.1:<port>/realms/demo` — the value of
    /// `MW_AUTH_ISSUER`, and the `iss` every token carries.
    pub issuer: String,
    /// The CA its certificate chains to — the value of `MW_AUTH_CA`.
    pub ca: PathBuf,
    /// The reserved port, for `/healthz` and for an error message.
    pub port: u16,
    /// The script's stderr (it logs one audit line per decision, and
    /// never a token).
    pub log: PathBuf,
    child: Child,
}

impl Idp {
    /// Starts the stand-in on a freshly reserved port and waits for
    /// `/healthz`.
    ///
    /// # Errors
    ///
    /// A string naming the step that failed, with the script's log tail
    /// appended — a `python3` that cannot import something says so there
    /// and nowhere else.
    pub fn up(repo: &Path, dir: &Path, tls: &super::pki::Party) -> Result<Self, String> {
        let script = repo.join(SCRIPT);
        if !script.is_file() {
            return Err(format!(
                "{}: the rig's identity provider is this repository's own stand-in",
                script.display()
            ));
        }
        let port = free_port()?;
        let log = dir.join("idp.log");
        let out = std::fs::File::create(&log).map_err(|e| format!("{}: {e}", log.display()))?;
        let errs = out
            .try_clone()
            .map_err(|e| format!("{}: {e}", log.display()))?;
        // `-I` for an isolated interpreter: no site packages, no
        // PYTHONPATH from the developer's shell, so the stand-in is the
        // same program on every machine.
        let child = Command::new("python3")
            .arg("-I")
            .arg(&script)
            .arg("--host")
            .arg("127.0.0.1")
            .arg("--port")
            .arg(port.to_string())
            .arg("--tls-cert")
            .arg(tls.dir.join("cert"))
            .arg("--tls-key")
            .arg(tls.dir.join("key"))
            .current_dir(repo)
            .stdin(Stdio::null())
            .stdout(Stdio::from(out))
            .stderr(Stdio::from(errs))
            .spawn()
            .map_err(|e| format!("python3 {}: {e}", script.display()))?;

        let idp = Idp {
            issuer: format!("https://127.0.0.1:{port}{REALM}"),
            ca: tls.dir.join("ca"),
            port,
            log,
            child,
        };
        let health = format!("https://127.0.0.1:{port}/healthz");
        wait_until(
            || {
                blocking(async {
                    client(&idp.ca)
                        .ok()?
                        .get(&health)
                        .send()
                        .await
                        .ok()
                        .map(|r| r.status().is_success())
                })
                .ok()
                .flatten()
                .unwrap_or(false)
            },
            HEALTH_BUDGET,
            &format!("the identity provider to answer GET {health}"),
        )
        .map_err(|e| format!("{e}\n--- idp log ---\n{}", idp.tail()))?;
        Ok(idp)
    }

    /// Signs `email` in by the device-code grant and returns the **access
    /// token**.
    ///
    /// Three requests, the same three a browser makes: device
    /// authorization, the approval form, then the token endpoint. The
    /// approval is what a human would do on the verification page, so
    /// nothing here waits on a human and nothing polls.
    ///
    /// Succeeds for [`INTRUDER_EMAIL`] as well as [`OPERATOR_EMAIL`]: the
    /// provider issues it a perfectly good token, and the refusal happens
    /// later, at `mw-wsgw`'s `email_verified` check. A rig that could not
    /// mint the intruder's token could not test that refusal at all.
    ///
    /// # Errors
    ///
    /// A string naming the request that failed and what it answered.
    pub fn login(&self, email: &str, password: &str) -> Result<String, String> {
        let issuer = self.issuer.clone();
        let ca = self.ca.clone();
        let email = email.to_owned();
        let password = password.to_owned();
        blocking(async move {
            let c = client(&ca)?;
            let device: serde_json::Value = post_form(
                &c,
                &format!("{issuer}/protocol/openid-connect/auth/device"),
                &[("client_id", CLIENT_ID), ("scope", "openid email")],
            )
            .await?;
            let user_code = device
                .get("user_code")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| format!("no user_code in the device authorization: {device}"))?;
            let device_code = device
                .get("device_code")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| format!("no device_code in the device authorization: {device}"))?
                .to_owned();

            // What a browser would do: open the verification page and
            // sign in. `scripts/demo/demo.sh` does exactly this POST.
            let approval = c
                .post(format!("{issuer}/device"))
                .form(&[
                    ("user_code", user_code),
                    ("username", email.as_str()),
                    ("password", password.as_str()),
                ])
                .send()
                .await
                .map_err(|e| format!("POST {issuer}/device: {e}"))?;
            let status = approval.status();
            if !status.is_success() {
                let body = approval.text().await.unwrap_or_default();
                return Err(format!(
                    "POST {issuer}/device for {email} answered {status}: {body}"
                ));
            }

            let token: serde_json::Value = post_form(
                &c,
                &format!("{issuer}/protocol/openid-connect/token"),
                &[
                    ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                    ("device_code", &device_code),
                    ("client_id", CLIENT_ID),
                ],
            )
            .await?;
            token
                .get("access_token")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
                // `token` holds no secret when this branch is taken: the
                // only shape without `access_token` is an OAuth error
                // object.
                .ok_or_else(|| format!("no access_token for {email}: {token}"))
        })?
    }

    /// Introspects `token` as the resource server (RFC 7662, HTTP Basic
    /// as [`INTROSPECT_CLIENT`]) and returns the answer.
    ///
    /// This is the same request `mw_wsgw::auth` makes, against the same
    /// endpoint, so a test can assert on the claims the endpoint's eight
    /// checks read without reaching into the endpoint.
    ///
    /// # Errors
    ///
    /// A string naming the failure. A *refused* introspection (wrong
    /// credentials) is an error, not an `active: false` answer: the
    /// script answers 401, and `docs/wsgw.md` §3 distinguishes that case
    /// (`502 idp-unreachable`) from a refusal.
    pub fn introspect(&self, token: &str) -> Result<serde_json::Value, String> {
        let url = format!("{}/protocol/openid-connect/token/introspect", self.issuer);
        let token = token.to_owned();
        let ca = self.ca.clone();
        let (id, secret) = INTROSPECT_CLIENT
            .split_once(':')
            .ok_or_else(|| format!("{INTROSPECT_CLIENT:?} is not id:secret"))?;
        blocking(async move {
            let c = client(&ca)?;
            let r = c
                .post(&url)
                .basic_auth(id, Some(secret))
                .form(&[("token", token.as_str())])
                .send()
                .await
                .map_err(|e| format!("POST {url}: {e}"))?;
            let status = r.status();
            let body = r
                .text()
                .await
                .map_err(|e| format!("POST {url}: reading the answer: {e}"))?;
            if !status.is_success() {
                // The body of a 401 from the stand-in is
                // `{"error":"invalid_client"}` and holds no token.
                return Err(format!("POST {url} answered {status}: {body}"));
            }
            serde_json::from_str(&body).map_err(|e| format!("POST {url}: not JSON: {e}"))
        })?
    }

    /// The last lines of the stand-in's log.
    pub fn tail(&self) -> String {
        std::fs::read_to_string(&self.log)
            .map(|s| {
                let mut lines: Vec<&str> = s.lines().rev().take(25).collect();
                lines.reverse();
                lines.join("\n")
            })
            .unwrap_or_default()
    }

    /// Writes the stand-in's log tail to stderr (for a failing test).
    pub fn dump(&self) {
        let mut err = std::io::stderr();
        let _ = writeln!(
            err,
            "--- idp log ({}) ---\n{}",
            self.log.display(),
            self.tail()
        );
    }
}

impl Drop for Idp {
    /// Kill and reap, so no `python3` outlives the test binary.
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// An HTTP client for the stand-in: HTTPS to loopback, trusting the rig's
/// root (`ca`) and nothing else, bounded, and with no proxy from the
/// environment (a developer's `HTTPS_PROXY` must not be consulted for
/// 127.0.0.1).
fn client(ca: &Path) -> Result<reqwest::Client, String> {
    let pem = std::fs::read(ca).map_err(|e| format!("{}: {e}", ca.display()))?;
    let roots = reqwest::Certificate::from_pem_bundle(&pem)
        .map_err(|e| format!("{}: {e}", ca.display()))?;
    reqwest::Client::builder()
        .no_proxy()
        .timeout(REQUEST_TIMEOUT)
        .tls_certs_only(roots)
        .build()
        .map_err(|e| format!("http client: {e}"))
}

/// `POST url` as a form, expecting a JSON object back.
async fn post_form(
    c: &reqwest::Client,
    url: &str,
    form: &[(&str, &str)],
) -> Result<serde_json::Value, String> {
    let r = c
        .post(url)
        .form(form)
        .send()
        .await
        .map_err(|e| format!("POST {url}: {e}"))?;
    let status = r.status();
    let body = r
        .text()
        .await
        .map_err(|e| format!("POST {url}: reading the answer: {e}"))?;
    if !status.is_success() {
        return Err(format!("POST {url} answered {status}: {body}"));
    }
    serde_json::from_str(&body).map_err(|e| format!("POST {url}: not JSON: {e}"))
}

/// Runs `f` to completion on a scratch current-thread runtime in a thread
/// of its own.
///
/// The rig's constructor is synchronous so that every test can open with
/// `let Some(rig) = support::rig() else { return };` — no `.await`, so a
/// plain `#[test]` can use it too. `reqwest`'s blocking client would need
/// its `blocking` feature, which would be a new feature on a *normal*
/// dependency of this crate purely for the benefit of tests. Running the
/// async client on a borrowed thread costs nothing and changes no
/// dependency: `std::thread::scope` lets `f` borrow, and the thread has
/// no ambient runtime, so creating one inside it is safe even when the
/// caller is itself inside `#[tokio::test]`.
fn blocking<T: Send>(f: impl Future<Output = T> + Send) -> Result<T, String> {
    std::thread::scope(|s| {
        s.spawn(|| {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| format!("tokio runtime for the IdP request: {e}"))
                .map(|rt| rt.block_on(f))
        })
        .join()
        .map_err(|_| "the IdP request thread panicked".to_owned())?
    })
}
