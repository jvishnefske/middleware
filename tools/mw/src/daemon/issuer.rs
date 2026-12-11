//! The built-in issuer: OAuth for one owner, with no password anywhere.
//!
//! When the daemon is given no external issuer it is its own: the same
//! endpoints `mw ctl auth` uses against Keycloak (and `scripts/demo/idp.py`
//! stubs), for exactly one user, the owner.
//!
//! ```text
//! GET  /realms/home/.well-known/openid-configuration
//! POST /realms/home/protocol/openid-connect/auth/device       RFC 8628
//! POST /realms/home/protocol/openid-connect/token             device_code, refresh_token
//! POST /realms/home/protocol/openid-connect/revoke            RFC 7009
//! POST /realms/home/protocol/openid-connect/token/introspect  RFC 7662 (HTTP basic)
//! GET  /realms/home/device                                    the approval page
//! POST /realms/home/webauthn/{options,register,approve}       what the page calls
//! ```
//!
//! A sign-in is a device grant the owner approves in a browser **with a
//! passkey** (WebAuthn, ES256, user verification required). There is no
//! password form and no password to steal. The first passkey is enrolled
//! with a one-time setup code the daemon writes to its own log — proof of
//! access to the machine, used once, then gone.
//!
//! What is kept: the passkeys' public keys, in a file only the owner can
//! read. Tokens are opaque, random, held in memory as their SHA-256 and
//! gone at a restart (sign in again). The registration takes the public
//! key the browser reports (attestation `none`): the setup code is what
//! vouches for it, not the authenticator's maker.

use super::enroll::Introspect;
use super::http::{Request, Response};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use p256::ecdsa::signature::Verifier as _;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;

/// The realm's path: the issuer is `<url>/realms/home`.
pub const REALM: &str = "/realms/home";
/// The one public client: `mw ctl auth`'s default.
pub const CLIENT: &str = "mwctl";
const SCOPES: &[&str] = &["openid", "email", "offline_access"];
/// The audiences a token names (the enrolment server, the WebSocket
/// gateway), as the deployed realm's mappers do.
const AUDIENCES: &[&str] = &["admin", "mw-wsgw"];
/// Seconds a device code, a challenge lives.
pub const DEVICE_TTL: u64 = 300;
/// Seconds between a client's polls.
pub const INTERVAL: u64 = 2;
/// Seconds an access token lives.
pub const ACCESS_TTL: u64 = 300;
/// Seconds an offline session's refresh token lives (30 days).
pub const OFFLINE_TTL: u64 = 2_592_000;
/// Seconds a short session's refresh token lives.
pub const SHORT_TTL: u64 = 1800;
/// Sign-ins that may wait for approval at once.
pub const MAX_PENDING: usize = 16;
/// Wrong setup codes before a new one is made.
pub const SETUP_TRIES: u8 = 5;
/// Sessions held at once; the oldest goes first.
const MAX_SESSIONS: usize = 64;

/// The fixed head of a P-256 SubjectPublicKeyInfo; the 65-byte SEC1 point
/// follows it.
const SPKI_P256: [u8; 26] = [
    0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08, 0x2a,
    0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
];

fn b64(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

fn unb64(text: &str) -> Option<Vec<u8>> {
    URL_SAFE_NO_PAD.decode(text.trim_end_matches('=')).ok()
}

fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// `application/x-www-form-urlencoded` as its pairs.
pub fn form(body: &[u8]) -> HashMap<String, String> {
    fn dec(s: &str) -> String {
        let b = s.as_bytes();
        let mut out = Vec::with_capacity(b.len());
        let mut i = 0;
        while i < b.len() {
            let pair = (b[i] == b'%').then(|| s.get(i + 1..i + 3)).flatten();
            match pair.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                Some(byte) => {
                    out.push(byte);
                    i += 3;
                }
                None => {
                    out.push(if b[i] == b'+' { b' ' } else { b[i] });
                    i += 1;
                }
            }
        }
        String::from_utf8_lossy(&out).into_owned()
    }
    String::from_utf8_lossy(body)
        .split('&')
        .filter_map(|kv| kv.split_once('='))
        .map(|(k, v)| (dec(k), dec(v)))
        .collect()
}

/// The SEC1 point of a P-256 SubjectPublicKeyInfo, checked to be a key.
pub fn spki_point(spki: &[u8]) -> Result<Vec<u8>, String> {
    let point = spki
        .strip_prefix(&SPKI_P256[..])
        .filter(|p| p.len() == 65)
        .ok_or("the passkey's public key is not P-256 (ES256)")?;
    p256::ecdsa::VerifyingKey::from_sec1_bytes(point)
        .map_err(|_| "the passkey's public key is not a point on P-256")?;
    Ok(point.to_vec())
}

/// Checks a WebAuthn `clientDataJSON`: its type, our challenge, our origin.
pub fn check_client_data(
    client_data: &[u8],
    kind: &str,
    challenge: &[u8],
    origin: &str,
) -> Result<(), String> {
    let v: Value = serde_json::from_slice(client_data).map_err(|_| "clientDataJSON is not JSON")?;
    if v["type"] != kind {
        return Err(format!("clientDataJSON is not a {kind}"));
    }
    if v["challenge"].as_str().and_then(unb64).as_deref() != Some(challenge) {
        return Err("the challenge is not the one this sign-in was given".into());
    }
    if v["origin"] != origin {
        return Err(format!(
            "the page's origin is {}, not {origin}",
            v["origin"]
        ));
    }
    if v["crossOrigin"] == true {
        return Err("the request came from an embedded page".into());
    }
    Ok(())
}

/// Checks authenticator data: made for our relying party, with the user
/// present and verified. The signature counter.
pub fn check_auth_data(auth_data: &[u8], rp_id: &str) -> Result<u32, String> {
    if auth_data.len() < 37 {
        return Err("the authenticator data is too short".into());
    }
    if auth_data[..32] != sha256(rp_id.as_bytes()) {
        return Err(format!(
            "the passkey answered for another site, not {rp_id}"
        ));
    }
    let flags = auth_data[32];
    if flags & 0x01 == 0 {
        return Err("the authenticator did not see the user".into());
    }
    if flags & 0x04 == 0 {
        return Err("the authenticator did not verify the user (PIN or biometric)".into());
    }
    Ok(u32::from_be_bytes([
        auth_data[33],
        auth_data[34],
        auth_data[35],
        auth_data[36],
    ]))
}

/// Verifies an assertion's ES256 signature over
/// `authenticatorData || SHA-256(clientDataJSON)`.
pub fn check_signature(
    point: &[u8],
    auth_data: &[u8],
    client_data: &[u8],
    signature: &[u8],
) -> Result<(), String> {
    let key = p256::ecdsa::VerifyingKey::from_sec1_bytes(point)
        .map_err(|_| "the stored passkey is not a P-256 key")?;
    let sig = p256::ecdsa::Signature::from_der(signature)
        .map_err(|_| "the signature is not DER ECDSA")?;
    let mut message = auth_data.to_vec();
    message.extend_from_slice(&sha256(client_data));
    key.verify(&message, &sig)
        .map_err(|_| "the passkey's signature does not verify".to_string())
}

/// A registered passkey: its credential id and its public key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Passkey {
    /// The credential id, base64url.
    pub id: String,
    /// The SEC1 point.
    pub point: Vec<u8>,
    /// The last signature counter seen.
    pub count: u32,
}

fn passkeys_json(keys: &[Passkey]) -> String {
    let list: Vec<Value> = keys
        .iter()
        .map(|k| json!({ "id": k.id, "public_key": b64(&k.point), "count": k.count }))
        .collect();
    format!("{:#}\n", json!({ "passkeys": list }))
}

fn passkeys_from(text: &str) -> Result<Vec<Passkey>, String> {
    let v: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let list = v["passkeys"].as_array().ok_or("no passkeys list")?;
    list.iter()
        .map(|k| {
            let id = k["id"].as_str().ok_or("a passkey has no id")?.to_string();
            let point = k["public_key"]
                .as_str()
                .and_then(unb64)
                .ok_or("a passkey has no public_key")?;
            p256::ecdsa::VerifyingKey::from_sec1_bytes(&point)
                .map_err(|_| "a passkey's public_key is not a P-256 key")?;
            let count = u32::try_from(k["count"].as_u64().unwrap_or(0)).unwrap_or(u32::MAX);
            Ok(Passkey { id, point, count })
        })
        .collect()
}

/// Where the passkeys are kept.
pub trait Store: Sync {
    /// The file's text, `None` when there is none yet.
    fn load(&self) -> Result<Option<String>, String>;
    /// Replaces the file.
    fn save(&self, text: &str) -> Result<(), String>;
}

/// A file only its owner can read, replaced atomically.
pub struct FileStore(pub PathBuf);

impl Store for FileStore {
    fn load(&self) -> Result<Option<String>, String> {
        match std::fs::read_to_string(&self.0) {
            Ok(t) => Ok(Some(t)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("{}: {e}", self.0.display())),
        }
    }

    fn save(&self, text: &str) -> Result<(), String> {
        use std::io::Write as _;
        use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _};
        let named = |e: std::io::Error| format!("{}: {e}", self.0.display());
        if let Some(dir) = self.0.parent() {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)
                .map_err(named)?;
        }
        let tmp = self.0.with_extension("new");
        let _ = std::fs::remove_file(&tmp);
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(named)?;
        f.write_all(text.as_bytes())
            .and_then(|()| f.sync_all())
            .map_err(named)?;
        std::fs::rename(&tmp, &self.0).map_err(named)
    }
}

/// The default store: `$XDG_STATE_HOME/mw/passkeys.json`, else
/// `~/.local/state/mw/passkeys.json`.
pub fn store_path(var: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let set = |k: &str| var(k).filter(|v| v.starts_with('/'));
    set("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| set("HOME").map(|h| PathBuf::from(h).join(".local/state")))
        .map(|d| d.join("mw/passkeys.json"))
}

/// The origin's host: the WebAuthn relying party id.
pub fn rp_id(url: &str) -> Option<String> {
    let rest = url.split_once("://")?.1;
    let authority = rest.split('/').next()?;
    let host = match authority.strip_prefix('[') {
        Some(v6) => v6.split(']').next()?,
        None => authority.split(':').next()?,
    };
    (!host.is_empty()).then(|| host.to_string())
}

struct Device {
    code: [u8; 32],
    user_code: String,
    exp: u64,
    offline: bool,
    approved: bool,
    challenge: Option<[u8; 32]>,
}

struct Session {
    refresh: [u8; 32],
    refresh_exp: u64,
    offline: bool,
    /// The access tokens of this session, each with its expiry.
    access: Vec<([u8; 32], u64)>,
}

#[derive(Default)]
struct State {
    devices: Vec<Device>,
    sessions: Vec<Session>,
    passkeys: Vec<Passkey>,
    /// The one-time setup code and the wrong tries so far.
    setup: Option<(String, u8)>,
    register: Option<([u8; 32], u64)>,
}

/// The issuer and what it needs from outside.
pub struct Issuer<'a> {
    /// The URL the owner's browser and `mw ctl` reach this server at,
    /// `scheme://host[:port]`: the WebAuthn origin.
    pub url: String,
    /// The owner: the email every token carries.
    pub owner: String,
    /// `id`, `secret` of the client that may introspect over HTTP.
    pub client: Option<(String, String)>,
    pub store: &'a dyn Store,
    pub log: &'a (dyn Fn(String) + Sync),
    /// Unix seconds.
    pub now: &'a (dyn Fn() -> u64 + Sync),
    /// Fills a buffer with random bytes.
    pub random: &'a (dyn Fn(&mut [u8]) + Sync),
    state: Mutex<State>,
}

fn oauth_error(status: u16, error: &str) -> Response {
    Response::json(status, &json!({ "error": error }))
}

impl<'a> Issuer<'a> {
    /// Loads the passkeys; with none yet, makes the setup code and logs
    /// how to enrol the first.
    pub fn open(
        url: &str,
        owner: &str,
        client: Option<(String, String)>,
        store: &'a dyn Store,
        log: &'a (dyn Fn(String) + Sync),
        now: &'a (dyn Fn() -> u64 + Sync),
        random: &'a (dyn Fn(&mut [u8]) + Sync),
    ) -> Result<Issuer<'a>, String> {
        let passkeys = match store.load()? {
            Some(text) => passkeys_from(&text).map_err(|e| format!("the passkey file: {e}"))?,
            None => Vec::new(),
        };
        let issuer = Issuer {
            url: url.trim_end_matches('/').to_string(),
            owner: owner.to_string(),
            client,
            store,
            log,
            now,
            random,
            state: Mutex::new(State {
                passkeys,
                ..State::default()
            }),
        };
        if issuer.rp_id().is_none() {
            return Err(format!("{url}: not a URL with a host"));
        }
        let mut st = issuer.lock();
        if st.passkeys.is_empty() {
            issuer.new_setup(&mut st);
        }
        drop(st);
        Ok(issuer)
    }

    /// The issuer URL tokens name.
    pub fn issuer(&self) -> String {
        format!("{}{REALM}", self.url)
    }

    fn rp_id(&self) -> Option<String> {
        rp_id(&self.url)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn token(&self) -> [u8; 32] {
        let mut t = [0u8; 32];
        (self.random)(&mut t);
        t
    }

    /// A new setup code, in the log: four groups of five letters and
    /// digits (100 bits).
    fn new_setup(&self, st: &mut State) {
        const ALPHABET: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
        let mut raw = [0u8; 20];
        (self.random)(&mut raw);
        let letters: Vec<char> = raw
            .iter()
            .map(|b| char::from(ALPHABET[usize::from(b & 31)]))
            .collect();
        let code = letters
            .chunks(5)
            .map(|c| c.iter().collect::<String>())
            .collect::<Vec<_>>()
            .join("-");
        (self.log)(format!(
            "no passkey is enrolled yet. To enrol the owner's: sign in (mw ctl auth login), open the page it \
             names, and enter this one-time setup code: {code}"
        ));
        st.setup = Some((code, 0));
    }

    /// Answers a request for the issuer; `None` when the path is not its.
    pub fn handle(&self, req: &Request) -> Option<Response> {
        let path = req.path.strip_prefix(REALM)?;
        let oidc = path.strip_prefix("/protocol/openid-connect");
        let webauthn = path.strip_prefix("/webauthn");
        Some(match (req.method.as_str(), path, oidc, webauthn) {
            ("GET", "/.well-known/openid-configuration", ..) => self.discovery(),
            ("GET", "/device", ..) => self.page(&req.query),
            ("POST", _, Some("/auth/device"), _) => self.device_authorization(&form(&req.body)),
            ("POST", _, Some("/token"), _) => self.token_grant(&form(&req.body)),
            ("POST", _, Some("/revoke"), _) => self.revoke(&form(&req.body)),
            ("POST", _, Some("/token/introspect"), _) => self.introspect_http(req),
            ("POST", _, _, Some(step @ ("/options" | "/register" | "/approve"))) => {
                let body: Value = serde_json::from_slice(&req.body).unwrap_or(Value::Null);
                let done = match step {
                    "/options" => self.options(&body),
                    "/register" => self.register(&body),
                    _ => self.approve(&body),
                };
                match done {
                    Ok(v) => Response::json(200, &v),
                    Err((status, why)) => Response::error(status, &why),
                }
            }
            _ => oauth_error(404, "not_found"),
        })
    }

    fn discovery(&self) -> Response {
        let iss = self.issuer();
        let oidc = format!("{iss}/protocol/openid-connect");
        Response::json(
            200,
            &json!({
                "issuer": iss,
                "device_authorization_endpoint": format!("{oidc}/auth/device"),
                "token_endpoint": format!("{oidc}/token"),
                "revocation_endpoint": format!("{oidc}/revoke"),
                "introspection_endpoint": format!("{oidc}/token/introspect"),
                "grant_types_supported": ["urn:ietf:params:oauth:grant-type:device_code", "refresh_token"],
                "scopes_supported": SCOPES,
            }),
        )
    }

    fn device_authorization(&self, f: &HashMap<String, String>) -> Response {
        if f.get("client_id").map(String::as_str) != Some(CLIENT) {
            return oauth_error(400, "invalid_client");
        }
        let asked: Vec<&str> = f
            .get("scope")
            .map(|s| s.split_whitespace().collect())
            .unwrap_or_default();
        if asked.iter().any(|s| !SCOPES.contains(s)) {
            return oauth_error(400, "invalid_scope");
        }
        let offline = asked.contains(&"offline_access");
        let now = (self.now)();
        let mut st = self.lock();
        st.devices.retain(|d| d.exp > now);
        if st.devices.len() >= MAX_PENDING {
            return oauth_error(429, "slow_down");
        }
        let code = self.token();
        let mut raw = [0u8; 4];
        (self.random)(&mut raw);
        let user_code = format!("{}-{}", hex(&raw[..2]), hex(&raw[2..])).to_uppercase();
        st.devices.push(Device {
            code: sha256(&code),
            user_code: user_code.clone(),
            exp: now + DEVICE_TTL,
            offline,
            approved: false,
            challenge: None,
        });
        drop(st);
        let page = format!("{}/device", self.issuer());
        (self.log)(format!(
            "sign-in started, code {user_code}, {} session",
            if offline { "offline" } else { "short" }
        ));
        Response::json(
            200,
            &json!({
                "device_code": b64(&code),
                "user_code": user_code,
                "verification_uri": page,
                "verification_uri_complete": format!("{page}?user_code={user_code}"),
                "expires_in": DEVICE_TTL,
                "interval": INTERVAL,
            }),
        )
    }

    /// New tokens for a session; `refresh` is restated only at sign-in.
    fn issue(&self, session: &mut Session, refresh: Option<[u8; 32]>, now: u64) -> Value {
        let access = self.token();
        session.access.retain(|(_, exp)| *exp > now);
        session.access.push((sha256(&access), now + ACCESS_TTL));
        let scope = if session.offline {
            "openid email offline_access"
        } else {
            "openid email"
        };
        let mut v = json!({ "access_token": b64(&access), "token_type": "Bearer", "expires_in": ACCESS_TTL, "scope": scope });
        if let Some(r) = refresh {
            v["refresh_token"] = json!(b64(&r));
            v["refresh_expires_in"] = json!(session.refresh_exp - now);
        }
        v
    }

    fn token_grant(&self, f: &HashMap<String, String>) -> Response {
        if f.get("client_id").map(String::as_str) != Some(CLIENT) {
            return oauth_error(400, "invalid_client");
        }
        let now = (self.now)();
        let secret = |k: &str| f.get(k).and_then(|t| unb64(t)).map(|t| sha256(&t));
        let mut st = self.lock();
        match f.get("grant_type").map(String::as_str) {
            Some("urn:ietf:params:oauth:grant-type:device_code") => {
                let Some(at) =
                    secret("device_code").and_then(|h| st.devices.iter().position(|d| d.code == h))
                else {
                    return oauth_error(400, "invalid_grant");
                };
                if st.devices[at].exp <= now {
                    st.devices.remove(at);
                    return oauth_error(400, "expired_token");
                }
                if !st.devices[at].approved {
                    return oauth_error(400, "authorization_pending");
                }
                let device = st.devices.remove(at);
                let refresh = self.token();
                let ttl = if device.offline {
                    OFFLINE_TTL
                } else {
                    SHORT_TTL
                };
                let mut session = Session {
                    refresh: sha256(&refresh),
                    refresh_exp: now + ttl,
                    offline: device.offline,
                    access: Vec::new(),
                };
                let tokens = self.issue(&mut session, Some(refresh), now);
                st.sessions.retain(|s| s.refresh_exp > now);
                if st.sessions.len() >= MAX_SESSIONS {
                    st.sessions.remove(0);
                }
                st.sessions.push(session);
                (self.log)(format!("tokens issued to {}", self.owner));
                Response::json(200, &tokens)
            }
            Some("refresh_token") => {
                let found = secret("refresh_token").and_then(|h| {
                    st.sessions
                        .iter_mut()
                        .find(|s| s.refresh == h && s.refresh_exp > now)
                });
                let Some(session) = found else {
                    return oauth_error(400, "invalid_grant");
                };
                // The refresh token stays valid and is not restated: its
                // lifetime runs from the sign-in, not from the last use.
                let tokens = self.issue(session, None, now);
                (self.log)(format!("access token refreshed for {}", self.owner));
                Response::json(200, &tokens)
            }
            _ => oauth_error(400, "unsupported_grant_type"),
        }
    }

    /// RFC 7009: always 200. A refresh token ends its session; an access
    /// token ends itself.
    fn revoke(&self, f: &HashMap<String, String>) -> Response {
        if let Some(h) = f.get("token").and_then(|t| unb64(t)).map(|t| sha256(&t)) {
            let mut st = self.lock();
            let before = st.sessions.len();
            st.sessions.retain(|s| s.refresh != h);
            let mut gone = st.sessions.len() != before;
            for s in &mut st.sessions {
                let had = s.access.len();
                s.access.retain(|(a, _)| *a != h);
                gone |= s.access.len() != had;
            }
            if gone {
                (self.log)(format!("token revoked for {}", self.owner));
            }
        }
        Response::json(200, &json!({}))
    }

    fn introspect_http(&self, req: &Request) -> Response {
        let given = req
            .header("authorization")
            .and_then(|h| h.split_once(' '))
            .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("basic"))
            .and_then(|(_, b)| STANDARD.decode(b.trim()).ok())
            .and_then(|raw| String::from_utf8(raw).ok());
        let allowed = match (
            &self.client,
            given.as_deref().and_then(|g| g.split_once(':')),
        ) {
            // Digests are compared, so the time taken says nothing of where
            // the secrets first differ.
            (Some((id, secret)), Some((gid, gsecret))) => {
                id == gid && sha256(secret.as_bytes()) == sha256(gsecret.as_bytes())
            }
            _ => false,
        };
        if !allowed {
            return oauth_error(401, "invalid_client");
        }
        let token = form(&req.body).remove("token").unwrap_or_default();
        Response::json(200, &self.introspection(&token))
    }

    /// The RFC 7662 answer for `token`.
    pub fn introspection(&self, token: &str) -> Value {
        let now = (self.now)();
        let Some(h) = unb64(token).map(|t| sha256(&t)) else {
            return json!({ "active": false });
        };
        let st = self.lock();
        let live = st
            .sessions
            .iter()
            .filter(|s| s.refresh_exp > now)
            .flat_map(|s| s.access.iter())
            .find(|(a, exp)| *a == h && *exp > now);
        match live {
            None => json!({ "active": false }),
            Some((_, exp)) => json!({
                "active": true,
                "iss": self.issuer(),
                "client_id": CLIENT,
                "azp": CLIENT,
                "aud": AUDIENCES,
                "email": self.owner,
                "email_verified": true,
                "scope": "openid email",
                "exp": exp,
                "token_type": "Bearer",
            }),
        }
    }

    fn page(&self, query: &str) -> Response {
        let asked = form(query.as_bytes())
            .remove("user_code")
            .unwrap_or_default();
        // Only a well-formed code reaches the page's markup.
        let code = if user_code_ok(&asked) {
            asked
        } else {
            String::new()
        };
        Response {
            status: 200,
            content_type: "text/html; charset=utf-8",
            body: PAGE.replace("{CODE}", &code).into_bytes(),
        }
    }

    fn pending<'s>(
        &self,
        st: &'s mut State,
        body: &Value,
    ) -> Result<&'s mut Device, (u16, String)> {
        let now = (self.now)();
        let code = body["user_code"]
            .as_str()
            .unwrap_or_default()
            .trim()
            .to_uppercase();
        st.devices
            .iter_mut()
            .find(|d| d.user_code == code && d.exp > now && !d.approved)
            .ok_or((400, "unknown or expired code".to_string()))
    }

    /// What the page needs to ask the browser for: a registration when no
    /// passkey is enrolled, else an assertion for this sign-in.
    fn options(&self, body: &Value) -> Result<Value, (u16, String)> {
        let now = (self.now)();
        let challenge = self.token();
        let rp = self.rp_id().unwrap_or_default();
        let mut st = self.lock();
        self.pending(&mut st, body)?;
        if st.passkeys.is_empty() {
            st.register = Some((challenge, now + DEVICE_TTL));
            return Ok(json!({
                "register": true,
                "challenge": b64(&challenge),
                "rp_id": rp,
                "owner": self.owner,
                "user_id": b64(&sha256(self.owner.as_bytes())[..16]),
            }));
        }
        let credentials: Vec<String> = st.passkeys.iter().map(|k| k.id.clone()).collect();
        self.pending(&mut st, body)?.challenge = Some(challenge);
        Ok(
            json!({ "register": false, "challenge": b64(&challenge), "rp_id": rp, "credentials": credentials }),
        )
    }

    fn register(&self, body: &Value) -> Result<Value, (u16, String)> {
        let now = (self.now)();
        let bytes = |k: &str| {
            body[k]
                .as_str()
                .and_then(unb64)
                .ok_or((400, format!("expected {k}")))
        };
        let mut st = self.lock();
        let Some((code, tries)) = st.setup.clone() else {
            return Err((403, "a passkey is already enrolled; to replace it remove the passkey file and restart the daemon".into()));
        };
        let given = body["setup_code"]
            .as_str()
            .unwrap_or_default()
            .trim()
            .to_uppercase();
        if sha256(given.as_bytes()) != sha256(code.as_bytes()) {
            (self.log)("refused: wrong setup code".into());
            if tries + 1 >= SETUP_TRIES {
                self.new_setup(&mut st);
            } else {
                st.setup = Some((code, tries + 1));
            }
            return Err((403, "wrong setup code".into()));
        }
        let Some((challenge, _)) = st.register.take().filter(|(_, exp)| *exp > now) else {
            return Err((
                400,
                "no registration is in progress; reload the page".into(),
            ));
        };
        let refuse = |why: String| (400, why);
        check_client_data(
            &bytes("client_data")?,
            "webauthn.create",
            &challenge,
            &self.url,
        )
        .map_err(refuse)?;
        check_auth_data(&bytes("auth_data")?, &self.rp_id().unwrap_or_default()).map_err(refuse)?;
        let point = spki_point(&bytes("public_key")?).map_err(refuse)?;
        let id = body["id"]
            .as_str()
            .filter(|i| !i.is_empty() && unb64(i).is_some())
            .ok_or((400, "expected id".to_string()))?;
        let keys = vec![Passkey {
            id: id.to_string(),
            point,
            count: 0,
        }];
        self.store.save(&passkeys_json(&keys)).map_err(|e| {
            (self.log)(format!("the passkey could not be saved: {e}"));
            (500, "the passkey could not be saved".to_string())
        })?;
        st.passkeys = keys;
        st.setup = None;
        (self.log)(format!(
            "passkey enrolled for {}; the setup code is spent",
            self.owner
        ));
        Ok(json!({ "registered": true }))
    }

    fn approve(&self, body: &Value) -> Result<Value, (u16, String)> {
        let bytes = |k: &str| {
            body[k]
                .as_str()
                .and_then(unb64)
                .ok_or((400, format!("expected {k}")))
        };
        let rp = self.rp_id().unwrap_or_default();
        let mut st = self.lock();
        // The challenge is spent by this attempt, whatever comes of it.
        let (user_code, challenge) = {
            let device = self.pending(&mut st, body)?;
            let challenge = device.challenge.take().ok_or((
                400,
                "no approval is in progress; reload the page".to_string(),
            ))?;
            (device.user_code.clone(), challenge)
        };
        let refuse = |why: String| {
            (self.log)(format!("approval of {user_code} refused: {why}"));
            (403, why)
        };
        let id = body["id"].as_str().unwrap_or_default();
        let at = st
            .passkeys
            .iter()
            .position(|k| k.id == id)
            .ok_or_else(|| refuse("not a passkey enrolled here".into()))?;
        let (client_data, auth_data, signature) = (
            bytes("client_data")?,
            bytes("auth_data")?,
            bytes("signature")?,
        );
        check_client_data(&client_data, "webauthn.get", &challenge, &self.url).map_err(refuse)?;
        let count = check_auth_data(&auth_data, &rp).map_err(refuse)?;
        check_signature(&st.passkeys[at].point, &auth_data, &client_data, &signature)
            .map_err(refuse)?;
        let last = st.passkeys[at].count;
        if (count != 0 || last != 0) && count <= last {
            return Err(refuse(
                "the passkey's counter went backwards: it may have been copied".into(),
            ));
        }
        if count != last {
            st.passkeys[at].count = count;
            // The counter is advisory: failing to record it must not turn
            // a good approval into a refusal.
            if let Err(e) = self.store.save(&passkeys_json(&st.passkeys)) {
                (self.log)(format!("the passkey counter could not be saved: {e}"));
            }
        }
        self.pending(&mut st, body)?.approved = true;
        (self.log)(format!(
            "code {user_code} approved by {} with a passkey",
            self.owner
        ));
        Ok(json!({ "approved": true }))
    }
}

impl Introspect for Issuer<'_> {
    fn introspect(&self, token: &str) -> Option<Value> {
        Some(self.introspection(token))
    }
}

/// `XXXX-XXXX`, uppercase hex.
pub fn user_code_ok(code: &str) -> bool {
    let b = code.as_bytes();
    b.len() == 9
        && b[4] == b'-'
        && b.iter()
            .enumerate()
            .all(|(i, c)| i == 4 || c.is_ascii_digit() || (b'A'..=b'F').contains(c))
}

/// The approval page: a code, a button, a passkey. No password field.
const PAGE: &str = r#"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<title>mw: approve a sign-in</title>
<style>body{font:16px system-ui,sans-serif;max-width:34em;margin:3em auto;padding:0 1em}input{font:inherit}button{font:inherit;padding:.4em 1em}</style>
</head><body>
<h1>Approve a sign-in</h1>
<p><label>Code shown by <code>mw ctl auth login</code> <input id="code" value="{CODE}" size="10" autocomplete="off"></label></p>
<p id="setup" hidden><label>First use: the one-time setup code from the daemon's log <input id="sc" size="26" autocomplete="off"></label></p>
<p><button id="go">Approve with a passkey</button></p>
<p id="msg" role="status"></p>
<script>
const B='/realms/home/webauthn/';
const enc=b=>btoa(String.fromCharCode(...new Uint8Array(b))).replace(/\+/g,'-').replace(/\//g,'_').replace(/=+$/,'');
const dec=s=>Uint8Array.from(atob(s.replace(/-/g,'+').replace(/_/g,'/')),c=>c.charCodeAt(0));
const el=i=>document.getElementById(i);
const say=t=>{el('msg').textContent=t};
const post=async(p,b)=>{const r=await fetch(B+p,{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify(b)});const j=await r.json();if(!r.ok)throw new Error(j.error);return j};
async function run(){
  const code=el('code').value.trim().toUpperCase();
  let o=await post('options',{user_code:code});
  if(o.register){
    el('setup').hidden=false;
    const sc=el('sc').value.trim();
    if(!sc){say('Enter the setup code, then press the button again.');return}
    const c=await navigator.credentials.create({publicKey:{challenge:dec(o.challenge),rp:{id:o.rp_id,name:'mw'},user:{id:dec(o.user_id),name:o.owner,displayName:o.owner},pubKeyCredParams:[{type:'public-key',alg:-7}],authenticatorSelection:{residentKey:'preferred',userVerification:'required'},attestation:'none'}});
    await post('register',{setup_code:sc,id:c.id,public_key:enc(c.response.getPublicKey()),client_data:enc(c.response.clientDataJSON),auth_data:enc(c.response.getAuthenticatorData())});
    o=await post('options',{user_code:code});
  }
  const a=await navigator.credentials.get({publicKey:{challenge:dec(o.challenge),rpId:o.rp_id,allowCredentials:o.credentials.map(id=>({type:'public-key',id:dec(id)})),userVerification:'required'}});
  await post('approve',{user_code:code,id:a.id,client_data:enc(a.response.clientDataJSON),auth_data:enc(a.response.authenticatorData),signature:enc(a.response.signature)});
  say('Approved. You can close this page.');
}
el('go').onclick=()=>run().catch(x=>say('Not approved: '+x.message));
</script></body></html>
"#;

/// A software authenticator and an in-memory store, for this module's
/// tests and the daemon's.
#[cfg(test)]
pub mod soft {
    use super::*;
    use p256::ecdsa::signature::Signer as _;

    /// Keeps the file in memory; `broken` makes saving fail.
    #[derive(Default)]
    pub struct MemStore {
        pub text: Mutex<Option<String>>,
        pub broken: bool,
    }

    impl Store for MemStore {
        fn load(&self) -> Result<Option<String>, String> {
            Ok(self.text.lock().unwrap().clone())
        }
        fn save(&self, text: &str) -> Result<(), String> {
            if self.broken {
                return Err("read-only file system".into());
            }
            *self.text.lock().unwrap() = Some(text.to_string());
            Ok(())
        }
    }

    /// A passkey in software: one P-256 key, a counter.
    pub struct Authenticator {
        pub key: p256::ecdsa::SigningKey,
        pub id: String,
        pub count: u32,
        pub flags: u8,
    }

    impl Authenticator {
        pub fn new(seed: u8) -> Authenticator {
            Authenticator {
                key: p256::ecdsa::SigningKey::from_slice(&[seed; 32]).unwrap(),
                id: b64(&[seed; 16]),
                count: 0,
                flags: 0x05,
            }
        }

        pub fn spki(&self) -> Vec<u8> {
            let mut spki = SPKI_P256.to_vec();
            spki.extend_from_slice(self.key.verifying_key().to_encoded_point(false).as_bytes());
            spki
        }

        pub fn auth_data(&self, rp: &str) -> Vec<u8> {
            let mut a = sha256(rp.as_bytes()).to_vec();
            a.push(self.flags);
            a.extend_from_slice(&self.count.to_be_bytes());
            a
        }

        pub fn client_data(kind: &str, challenge: &str, origin: &str) -> Vec<u8> {
            json!({ "type": kind, "challenge": challenge, "origin": origin, "crossOrigin": false })
                .to_string()
                .into_bytes()
        }

        /// The body of a `register` call.
        pub fn registration(&self, setup: &str, challenge: &str, origin: &str, rp: &str) -> Value {
            json!({
                "setup_code": setup,
                "id": self.id,
                "public_key": b64(&self.spki()),
                "client_data": b64(&Self::client_data("webauthn.create", challenge, origin)),
                "auth_data": b64(&self.auth_data(rp)),
            })
        }

        /// The body of an `approve` call.
        pub fn assertion(&self, user_code: &str, challenge: &str, origin: &str, rp: &str) -> Value {
            let client_data = Self::client_data("webauthn.get", challenge, origin);
            let auth_data = self.auth_data(rp);
            let mut message = auth_data.clone();
            message.extend_from_slice(&sha256(&client_data));
            let sig: p256::ecdsa::Signature = self.key.sign(&message);
            json!({
                "user_code": user_code,
                "id": self.id,
                "client_data": b64(&client_data),
                "auth_data": b64(&auth_data),
                "signature": b64(sig.to_der().as_bytes()),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::soft::*;
    use super::*;
    use std::collections::BTreeMap;
    use std::sync::atomic::{AtomicU64, Ordering};

    const URL: &str = "http://localhost:18081";
    const OWNER: &str = "owner@home.example";

    struct Rig {
        store: MemStore,
        lines: Mutex<Vec<String>>,
        clock: AtomicU64,
        counter: AtomicU64,
    }

    impl Rig {
        fn new() -> Rig {
            Rig {
                store: MemStore::default(),
                lines: Mutex::new(Vec::new()),
                clock: AtomicU64::new(1_800_000_000),
                counter: AtomicU64::new(1),
            }
        }

        fn said(&self, needle: &str) -> bool {
            self.lines
                .lock()
                .unwrap()
                .iter()
                .any(|l| l.contains(needle))
        }

        /// The setup code in the log.
        fn setup(&self) -> String {
            let lines = self.lines.lock().unwrap();
            let line = lines
                .iter()
                .rev()
                .find(|l| l.contains("setup code: "))
                .expect("a setup code was logged");
            line.rsplit("setup code: ").next().unwrap().to_string()
        }
    }

    fn with<R>(rig: &Rig, f: impl FnOnce(&Issuer<'_>) -> R) -> R {
        let log = |l: String| rig.lines.lock().unwrap().push(l);
        let now = || rig.clock.load(Ordering::SeqCst);
        // Distinct, repeatable "random" bytes: a counter, hashed.
        let random = |buf: &mut [u8]| {
            let n = rig.counter.fetch_add(1, Ordering::SeqCst);
            let block = sha256(&n.to_be_bytes());
            for (i, b) in buf.iter_mut().enumerate() {
                *b = block[i % 32];
            }
        };
        let issuer = Issuer::open(
            &format!("{URL}/"),
            OWNER,
            Some(("admin-api".into(), "admin-secret".into())),
            &rig.store,
            &log,
            &now,
            &random,
        )
        .unwrap();
        f(&issuer)
    }

    fn req(method: &str, path: &str, body: &str) -> Request {
        let (path, query) = path.split_once('?').unwrap_or((path, ""));
        Request {
            method: method.into(),
            path: path.into(),
            query: query.into(),
            headers: BTreeMap::new(),
            body: body.as_bytes().to_vec(),
        }
    }

    fn call(i: &Issuer<'_>, method: &str, path: &str, body: &str) -> (u16, Value) {
        let r = i
            .handle(&req(method, &format!("{REALM}{path}"), body))
            .expect("an issuer path");
        (
            r.status,
            serde_json::from_slice(&r.body).unwrap_or(Value::Null),
        )
    }

    fn oidc(i: &Issuer<'_>, endpoint: &str, body: &str) -> (u16, Value) {
        call(
            i,
            "POST",
            &format!("/protocol/openid-connect{endpoint}"),
            body,
        )
    }

    /// Starts a sign-in: the device code and the user code.
    fn start(i: &Issuer<'_>, scope: &str) -> (String, String) {
        let (status, d) = oidc(i, "/auth/device", &format!("client_id=mwctl&scope={scope}"));
        assert_eq!(status, 200, "{d}");
        (
            d["device_code"].as_str().unwrap().to_string(),
            d["user_code"].as_str().unwrap().to_string(),
        )
    }

    fn poll(i: &Issuer<'_>, device: &str) -> (u16, Value) {
        oidc(
            i,
            "/token",
            &format!(
                "grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Adevice_code&client_id=mwctl&device_code={device}"
            ),
        )
    }

    /// Enrols `a` (when none is enrolled) and approves `user_code` with it.
    fn approve(rig: &Rig, i: &Issuer<'_>, a: &mut Authenticator, user_code: &str) -> (u16, Value) {
        let ask = json!({ "user_code": user_code }).to_string();
        let (_, mut o) = call(i, "POST", "/webauthn/options", &ask);
        if o["register"] == true {
            let reg = a.registration(
                &rig.setup(),
                o["challenge"].as_str().unwrap(),
                URL,
                "localhost",
            );
            assert_eq!(
                call(i, "POST", "/webauthn/register", &reg.to_string()),
                (200, json!({ "registered": true }))
            );
            o = call(i, "POST", "/webauthn/options", &ask).1;
        }
        a.count += 1;
        let assertion = a.assertion(
            user_code,
            o["challenge"].as_str().unwrap(),
            URL,
            "localhost",
        );
        call(i, "POST", "/webauthn/approve", &assertion.to_string())
    }

    /// A signed-in session: its access and refresh tokens.
    fn sign_in(rig: &Rig, i: &Issuer<'_>, a: &mut Authenticator, scope: &str) -> (String, String) {
        let (device, user) = start(i, scope);
        assert_eq!(
            approve(rig, i, a, &user),
            (200, json!({ "approved": true }))
        );
        let (status, t) = poll(i, &device);
        assert_eq!(status, 200, "{t}");
        (
            t["access_token"].as_str().unwrap().to_string(),
            t["refresh_token"].as_str().unwrap().to_string(),
        )
    }

    #[test]
    fn forms_and_codes_parse() {
        let f = form(b"a=1&b=x+y%2Fz&c=%zz&d&e=%C3%A9&f=%4");
        assert_eq!(f["a"], "1");
        assert_eq!(f["b"], "x y/z");
        assert_eq!(f["c"], "%zz");
        assert_eq!(f["e"], "é");
        assert_eq!(f["f"], "%4");
        assert!(!f.contains_key("d"));
        assert!(user_code_ok("0A1B-C2D3"));
        for bad in [
            "0a1b-c2d3",
            "0A1BC2D3",
            "0A1B-C2D",
            "0A1B-C2D3E",
            "0A1G-C2D3",
            "<b>x</b>-1",
        ] {
            assert!(!user_code_ok(bad), "{bad}");
        }
        assert_eq!(
            rp_id("http://localhost:18081").as_deref(),
            Some("localhost")
        );
        assert_eq!(
            rp_id("https://mw.home.example/x").as_deref(),
            Some("mw.home.example")
        );
        assert_eq!(rp_id("http://[::1]:9").as_deref(), Some("::1"));
        assert_eq!(rp_id("localhost"), None);
        assert_eq!(rp_id("http://"), None);
        let xdg = |k: &str| (k == "XDG_STATE_HOME").then(|| "/s".to_string());
        assert_eq!(store_path(&xdg), Some("/s/mw/passkeys.json".into()));
        let home = |k: &str| (k == "HOME").then(|| "/h".to_string());
        assert_eq!(
            store_path(&home),
            Some("/h/.local/state/mw/passkeys.json".into())
        );
        assert_eq!(store_path(&|_| None), None);
    }

    #[test]
    fn discovery_names_this_issuer() {
        let rig = Rig::new();
        with(&rig, |i| {
            let (status, d) = call(i, "GET", "/.well-known/openid-configuration", "");
            assert_eq!(status, 200);
            assert_eq!(d["issuer"], "http://localhost:18081/realms/home");
            assert_eq!(
                d["device_authorization_endpoint"],
                "http://localhost:18081/realms/home/protocol/openid-connect/auth/device"
            );
            assert_eq!(
                d["token_endpoint"],
                "http://localhost:18081/realms/home/protocol/openid-connect/token"
            );
            assert_eq!(
                d["revocation_endpoint"],
                "http://localhost:18081/realms/home/protocol/openid-connect/revoke"
            );
            // mwctl's own reading of it.
            let ends = mwctl::auth::endpoints(&d, &i.issuer()).unwrap();
            assert!(ends.device.ends_with("/auth/device") && ends.revoke.is_some());
            assert_eq!(
                call(i, "GET", "/nothing", ""),
                (404, json!({ "error": "not_found" }))
            );
            assert_eq!(call(i, "PUT", "/device", "").0, 404);
            assert!(
                i.handle(&req("GET", "/healthz", "")).is_none(),
                "not the issuer's path"
            );
            assert!(i.handle(&req("POST", "/api/enroll", "")).is_none());
        });
        assert!(
            Issuer::open("nonsense", OWNER, None, &rig.store, &|_| {}, &|| 0, &|_| {}).is_err()
        );
    }

    #[test]
    fn the_first_passkey_needs_the_setup_code_then_approves_a_sign_in() {
        let rig = Rig::new();
        let mut a = Authenticator::new(7);
        with(&rig, |i| {
            assert!(rig.said("no passkey is enrolled yet"));
            let (device, user) = start(i, "openid+email+offline_access");
            assert!(user_code_ok(&user), "{user}");
            assert_eq!(
                poll(i, &device),
                (400, json!({ "error": "authorization_pending" }))
            );
            let (status, o) = call(
                i,
                "POST",
                "/webauthn/options",
                &json!({ "user_code": user.to_lowercase() }).to_string(),
            );
            assert_eq!(status, 200);
            assert_eq!(
                (&o["register"], &o["rp_id"], &o["owner"]),
                (&json!(true), &json!("localhost"), &json!(OWNER))
            );
            assert_eq!(
                approve(&rig, i, &mut a, &user),
                (200, json!({ "approved": true }))
            );
            let (status, t) = poll(i, &device);
            assert_eq!(status, 200, "{t}");
            assert_eq!(
                (&t["token_type"], &t["expires_in"], &t["refresh_expires_in"]),
                (&json!("Bearer"), &json!(ACCESS_TTL), &json!(OFFLINE_TTL))
            );
            assert_eq!(t["scope"], "openid email offline_access");
            // mwctl's own reading of the answer.
            let read = mwctl::auth::tokens(&t, 0).unwrap();
            assert!(read.refresh.is_some());
            // The device code is spent.
            assert_eq!(poll(i, &device), (400, json!({ "error": "invalid_grant" })));
            let info = i.introspect(t["access_token"].as_str().unwrap()).unwrap();
            assert_eq!(
                (&info["active"], &info["email"], &info["email_verified"]),
                (&json!(true), &json!(OWNER), &json!(true))
            );
            assert_eq!(info["iss"], "http://localhost:18081/realms/home");
            assert_eq!(info["aud"], json!(["admin", "mw-wsgw"]));
            assert_eq!(info["exp"], 1_800_000_000u64 + ACCESS_TTL);
        });
        // What was saved is the public key only, and it loads again.
        let saved = rig.store.text.lock().unwrap().clone().unwrap();
        let keys = passkeys_from(&saved).unwrap();
        assert_eq!(
            (keys.len(), keys[0].id.as_str(), keys[0].count),
            (1, a.id.as_str(), 1)
        );
        assert!(rig.said("passkey enrolled for owner@home.example; the setup code is spent"));
        assert!(rig.said("approved by owner@home.example with a passkey"));
        let lines = rig.lines.lock().unwrap().join("\n");
        assert_eq!(lines.matches("setup code: ").count(), 1);
        // A restart with a passkey enrolled makes no setup code.
        drop(lines);
        let before = rig.lines.lock().unwrap().len();
        with(&rig, |i| {
            let (_, user) = start(i, "openid");
            let (_, o) = call(
                i,
                "POST",
                "/webauthn/options",
                &json!({ "user_code": user }).to_string(),
            );
            assert_eq!(
                (&o["register"], &o["credentials"]),
                (&json!(false), &json!([a.id]))
            );
            let reg = a.registration("ANY", "x", URL, "localhost");
            let (status, e) = call(i, "POST", "/webauthn/register", &reg.to_string());
            assert_eq!(status, 403);
            assert!(
                e["error"]
                    .as_str()
                    .unwrap()
                    .starts_with("a passkey is already enrolled")
            );
        });
        assert!(
            !rig.lines.lock().unwrap()[before..]
                .iter()
                .any(|l| l.contains("setup code"))
        );
    }

    #[test]
    fn a_wrong_setup_code_is_refused_and_five_make_a_new_one() {
        let rig = Rig::new();
        let a = Authenticator::new(9);
        with(&rig, |i| {
            let first = rig.setup();
            assert_eq!(first.len(), 23, "{first}");
            let (_, user) = start(i, "openid");
            let ask = json!({ "user_code": user }).to_string();
            for n in 1..=SETUP_TRIES {
                let (_, o) = call(i, "POST", "/webauthn/options", &ask);
                let reg = a.registration(
                    "AAAAA-AAAAA-AAAAA-AAAAA",
                    o["challenge"].as_str().unwrap(),
                    URL,
                    "localhost",
                );
                assert_eq!(
                    call(i, "POST", "/webauthn/register", &reg.to_string()),
                    (403, json!({ "error": "wrong setup code" })),
                    "try {n}"
                );
            }
            let second = rig.setup();
            assert_ne!(first, second);
            // The old code is dead; the new one enrols (lowercase is fine).
            let (_, o) = call(i, "POST", "/webauthn/options", &ask);
            let challenge = o["challenge"].as_str().unwrap();
            assert_eq!(
                call(
                    i,
                    "POST",
                    "/webauthn/register",
                    &a.registration(&first, challenge, URL, "localhost")
                        .to_string()
                )
                .0,
                403
            );
            let ok = a.registration(&second.to_lowercase(), challenge, URL, "localhost");
            assert_eq!(
                call(i, "POST", "/webauthn/register", &ok.to_string()).0,
                200
            );
        });
        assert!(rig.store.text.lock().unwrap().is_some());
    }

    #[test]
    fn a_registration_must_be_ours_and_whole() {
        let rig = Rig::new();
        let a = Authenticator::new(3);
        with(&rig, |i| {
            let setup = rig.setup();
            let (_, user) = start(i, "openid");
            let ask = json!({ "user_code": user }).to_string();
            // No registration in progress.
            let reg = a.registration(&setup, "x", URL, "localhost");
            assert_eq!(
                call(i, "POST", "/webauthn/register", &reg.to_string()).1["error"],
                "no registration is in progress; reload the page"
            );
            let fresh = || {
                call(i, "POST", "/webauthn/options", &ask).1["challenge"]
                    .as_str()
                    .unwrap()
                    .to_string()
            };
            let try_with = |edit: &dyn Fn(&mut Value, &str)| {
                let challenge = fresh();
                let mut reg = a.registration(&setup, &challenge, URL, "localhost");
                edit(&mut reg, &challenge);
                call(i, "POST", "/webauthn/register", &reg.to_string())
            };
            let why = |edit: &dyn Fn(&mut Value, &str)| {
                try_with(edit).1["error"].as_str().unwrap().to_string()
            };
            assert_eq!(
                why(&|r, c| r["client_data"] =
                    json!(b64(&Authenticator::client_data("webauthn.get", c, URL)))),
                "clientDataJSON is not a webauthn.create"
            );
            assert_eq!(
                why(
                    &|r, _| r["client_data"] = json!(b64(&Authenticator::client_data(
                        "webauthn.create",
                        "AAAA",
                        URL
                    )))
                ),
                "the challenge is not the one this sign-in was given"
            );
            assert_eq!(
                why(
                    &|r, c| r["client_data"] = json!(b64(&Authenticator::client_data(
                        "webauthn.create",
                        c,
                        "https://evil.example"
                    )))
                ),
                "the page's origin is \"https://evil.example\", not http://localhost:18081"
            );
            assert_eq!(
                why(&|r, _| r["client_data"] = json!(b64(b"not json"))),
                "clientDataJSON is not JSON"
            );
            assert_eq!(
                why(&|r, c| {
                    r["client_data"] = json!(b64(json!({ "type": "webauthn.create", "challenge": c, "origin": URL, "crossOrigin": true }).to_string().as_bytes()))
                }),
                "the request came from an embedded page"
            );
            assert_eq!(
                why(&|r, _| r["auth_data"] = json!(b64(&a.auth_data("other.example")))),
                "the passkey answered for another site, not localhost"
            );
            assert_eq!(
                why(&|r, _| r["auth_data"] = json!(b64(&[0u8; 10]))),
                "the authenticator data is too short"
            );
            assert_eq!(
                why(&|r, _| r["public_key"] = json!(b64(&[0u8; 91]))),
                "the passkey's public key is not P-256 (ES256)"
            );
            let mut off_curve = SPKI_P256.to_vec();
            off_curve.extend_from_slice(&[4u8; 65]);
            assert_eq!(
                why(&|r, _| r["public_key"] = json!(b64(&off_curve))),
                "the passkey's public key is not a point on P-256"
            );
            assert_eq!(why(&|r, _| r["id"] = json!("")), "expected id");
            assert_eq!(
                why(&|r, _| r["auth_data"] = Value::Null),
                "expected auth_data"
            );
            for flags in [0x04u8, 0x01] {
                let weak = Authenticator {
                    flags,
                    ..Authenticator::new(3)
                };
                let e = why(&|r, _| r["auth_data"] = json!(b64(&weak.auth_data("localhost"))));
                assert!(e.starts_with("the authenticator did not"), "{e}");
            }
            assert!(
                rig.store.text.lock().unwrap().is_none(),
                "nothing refused was enrolled"
            );
        });
        // A store that cannot be written: 500, and still not enrolled.
        let mut rig = Rig::new();
        rig.store.broken = true;
        with(&rig, |i| {
            let (_, user) = start(i, "openid");
            let (_, o) = call(
                i,
                "POST",
                "/webauthn/options",
                &json!({ "user_code": user }).to_string(),
            );
            let reg = a.registration(
                &rig.setup(),
                o["challenge"].as_str().unwrap(),
                URL,
                "localhost",
            );
            assert_eq!(
                call(i, "POST", "/webauthn/register", &reg.to_string()),
                (500, json!({ "error": "the passkey could not be saved" }))
            );
        });
        assert!(rig.said("the passkey could not be saved: read-only file system"));
    }

    #[test]
    fn only_the_enrolled_passkey_approves_and_only_once_per_challenge() {
        let rig = Rig::new();
        let mut a = Authenticator::new(7);
        with(&rig, |i| {
            sign_in(&rig, i, &mut a, "openid");
            let (device, user) = start(i, "openid");
            let ask = json!({ "user_code": user }).to_string();
            let fresh = || {
                call(i, "POST", "/webauthn/options", &ask).1["challenge"]
                    .as_str()
                    .unwrap()
                    .to_string()
            };
            // Another authenticator claiming the enrolled id.
            let mut thief = Authenticator::new(8);
            thief.id = a.id.clone();
            thief.count = 50;
            let r = call(
                i,
                "POST",
                "/webauthn/approve",
                &thief
                    .assertion(&user, &fresh(), URL, "localhost")
                    .to_string(),
            );
            assert_eq!(
                r,
                (
                    403,
                    json!({ "error": "the passkey's signature does not verify" })
                )
            );
            // An unknown credential.
            let stranger = Authenticator::new(8);
            let r = call(
                i,
                "POST",
                "/webauthn/approve",
                &stranger
                    .assertion(&user, &fresh(), URL, "localhost")
                    .to_string(),
            );
            assert_eq!(r.1["error"], "not a passkey enrolled here");
            // A stale counter: a copy.
            let r = call(
                i,
                "POST",
                "/webauthn/approve",
                &a.assertion(&user, &fresh(), URL, "localhost").to_string(),
            );
            assert_eq!(
                r.1["error"],
                "the passkey's counter went backwards: it may have been copied"
            );
            // Wrong origin, wrong type, garbage signature.
            a.count += 1;
            let c = fresh();
            let r = call(
                i,
                "POST",
                "/webauthn/approve",
                &a.assertion(&user, &c, "http://localhost:9", "localhost")
                    .to_string(),
            );
            assert!(
                r.1["error"]
                    .as_str()
                    .unwrap()
                    .starts_with("the page's origin is"),
                "{r:?}"
            );
            let mut bad = a.assertion(&user, &fresh(), URL, "localhost");
            bad["signature"] = json!(b64(b"junk"));
            assert_eq!(
                call(i, "POST", "/webauthn/approve", &bad.to_string()).1["error"],
                "the signature is not DER ECDSA"
            );
            let mut bad = a.assertion(&user, &fresh(), URL, "localhost");
            bad["signature"] = Value::Null;
            assert_eq!(
                call(i, "POST", "/webauthn/approve", &bad.to_string()),
                (400, json!({ "error": "expected signature" }))
            );
            // A good assertion, replayed: the challenge was spent.
            let good = a.assertion(&user, &fresh(), URL, "localhost").to_string();
            assert_eq!(
                poll(i, &device).1["error"],
                "authorization_pending",
                "nothing above approved it"
            );
            assert_eq!(
                call(i, "POST", "/webauthn/approve", &good),
                (200, json!({ "approved": true }))
            );
            assert_eq!(
                call(i, "POST", "/webauthn/approve", &good),
                (400, json!({ "error": "unknown or expired code" }))
            );
            // Before any options call there is no challenge to answer.
            let (_, user2) = start(i, "openid");
            let early = a.assertion(&user2, "AAAA", URL, "localhost").to_string();
            assert_eq!(
                call(i, "POST", "/webauthn/approve", &early).1["error"],
                "no approval is in progress; reload the page"
            );
            assert_eq!(
                call(i, "POST", "/webauthn/options", "{}"),
                (400, json!({ "error": "unknown or expired code" }))
            );
            assert_eq!(call(i, "POST", "/webauthn/options", "not json").0, 400);
        });
        assert!(rig.said("refused: the passkey's signature does not verify"));
    }

    #[test]
    fn a_synced_passkey_without_a_counter_is_accepted() {
        let rig = Rig::new();
        let mut a = Authenticator::new(7);
        with(&rig, |i| {
            let (_, user) = start(i, "openid");
            let ask = json!({ "user_code": user }).to_string();
            let (_, o) = call(i, "POST", "/webauthn/options", &ask);
            let reg = a.registration(
                &rig.setup(),
                o["challenge"].as_str().unwrap(),
                URL,
                "localhost",
            );
            assert_eq!(
                call(i, "POST", "/webauthn/register", &reg.to_string()).0,
                200
            );
            for _ in 0..2 {
                let (_, user) = start(i, "openid");
                let (_, o) = call(
                    i,
                    "POST",
                    "/webauthn/options",
                    &json!({ "user_code": user }).to_string(),
                );
                a.count = 0;
                let r = call(
                    i,
                    "POST",
                    "/webauthn/approve",
                    &a.assertion(&user, o["challenge"].as_str().unwrap(), URL, "localhost")
                        .to_string(),
                );
                assert_eq!(r.0, 200, "{r:?}");
            }
        });
    }

    #[test]
    fn tokens_refresh_expire_and_are_revoked() {
        let rig = Rig::new();
        let mut a = Authenticator::new(7);
        with(&rig, |i| {
            let (access, refresh) = sign_in(&rig, i, &mut a, "openid+email");
            let grant = |r: &str| {
                oidc(
                    i,
                    "/token",
                    &format!("grant_type=refresh_token&client_id=mwctl&refresh_token={r}"),
                )
            };
            let (status, t) = grant(&refresh);
            assert_eq!(status, 200);
            assert!(t.get("refresh_token").is_none() && t.get("refresh_expires_in").is_none());
            assert_eq!(t["scope"], "openid email");
            let second = t["access_token"].as_str().unwrap().to_string();
            assert_ne!(second, access);
            assert_eq!(i.introspection(&access)["active"], true);
            assert_eq!(i.introspection(&second)["active"], true);
            // An access token dies at its expiry; the session refreshes on.
            rig.clock.fetch_add(ACCESS_TTL, Ordering::SeqCst);
            assert_eq!(i.introspection(&second), json!({ "active": false }));
            let third = grant(&refresh).1["access_token"]
                .as_str()
                .unwrap()
                .to_string();
            assert_eq!(i.introspection(&third)["active"], true);
            // Revoking an access token ends it; the refresh token, the session.
            assert_eq!(
                oidc(i, "/revoke", &format!("token={third}")),
                (200, json!({}))
            );
            assert_eq!(i.introspection(&third)["active"], false);
            let fourth = grant(&refresh).1["access_token"]
                .as_str()
                .unwrap()
                .to_string();
            assert_eq!(
                oidc(i, "/revoke", &format!("token={refresh}")),
                (200, json!({}))
            );
            assert_eq!(i.introspection(&fourth)["active"], false);
            assert_eq!(grant(&refresh), (400, json!({ "error": "invalid_grant" })));
            assert_eq!(oidc(i, "/revoke", "token=unknown"), (200, json!({})));
            assert_eq!(oidc(i, "/revoke", ""), (200, json!({})));
            // A short session's refresh token lasts SHORT_TTL.
            let (access, refresh) = sign_in(&rig, i, &mut a, "openid");
            rig.clock.fetch_add(SHORT_TTL, Ordering::SeqCst);
            assert_eq!(grant(&refresh).1["error"], "invalid_grant");
            assert_eq!(i.introspection(&access)["active"], false);
            assert_eq!(i.introspection("not base64 !"), json!({ "active": false }));
        });
        assert_eq!(
            rig.lines
                .lock()
                .unwrap()
                .iter()
                .filter(|l| l.starts_with("token revoked"))
                .count(),
            2
        );
    }

    #[test]
    fn the_oauth_errors_are_the_rfc_ones() {
        let rig = Rig::new();
        with(&rig, |i| {
            assert_eq!(
                oidc(i, "/auth/device", "client_id=other"),
                (400, json!({ "error": "invalid_client" }))
            );
            assert_eq!(
                oidc(i, "/auth/device", "client_id=mwctl&scope=openid+admin"),
                (400, json!({ "error": "invalid_scope" }))
            );
            assert_eq!(
                oidc(i, "/token", "client_id=other&grant_type=refresh_token"),
                (400, json!({ "error": "invalid_client" }))
            );
            assert_eq!(
                oidc(
                    i,
                    "/token",
                    "client_id=mwctl&grant_type=password&username=a&password=b"
                ),
                (400, json!({ "error": "unsupported_grant_type" }))
            );
            assert_eq!(
                oidc(i, "/token", "client_id=mwctl"),
                (400, json!({ "error": "unsupported_grant_type" }))
            );
            assert_eq!(poll(i, "AAAA"), (400, json!({ "error": "invalid_grant" })));
            assert_eq!(
                poll(i, "not base64 !"),
                (400, json!({ "error": "invalid_grant" }))
            );
            // A code nobody approved expires.
            let (device, user) = start(i, "");
            rig.clock.fetch_add(DEVICE_TTL, Ordering::SeqCst);
            assert_eq!(
                call(
                    i,
                    "POST",
                    "/webauthn/options",
                    &json!({ "user_code": user }).to_string()
                )
                .0,
                400
            );
            assert_eq!(poll(i, &device), (400, json!({ "error": "expired_token" })));
            assert_eq!(poll(i, &device), (400, json!({ "error": "invalid_grant" })));
            // Only so many sign-ins wait at once; expiry makes room.
            for _ in 0..MAX_PENDING {
                start(i, "openid");
            }
            assert_eq!(
                oidc(i, "/auth/device", "client_id=mwctl"),
                (429, json!({ "error": "slow_down" }))
            );
            rig.clock.fetch_add(DEVICE_TTL, Ordering::SeqCst);
            start(i, "openid");
        });
    }

    #[test]
    fn introspection_over_http_needs_the_resource_servers_secret() {
        let rig = Rig::new();
        let mut a = Authenticator::new(7);
        with(&rig, |i| {
            let (access, _) = sign_in(&rig, i, &mut a, "openid");
            let ask = |auth: Option<&str>| {
                let mut r = req(
                    "POST",
                    &format!("{REALM}/protocol/openid-connect/token/introspect"),
                    &format!("token={access}"),
                );
                if let Some(a) = auth {
                    r.headers.insert("authorization".into(), a.into());
                }
                let resp = i.handle(&r).unwrap();
                (
                    resp.status,
                    serde_json::from_slice::<Value>(&resp.body).unwrap(),
                )
            };
            let basic = |pair: &str| format!("Basic {}", STANDARD.encode(pair));
            let (status, info) = ask(Some(&basic("admin-api:admin-secret")));
            assert_eq!(
                (status, &info["active"], &info["email"]),
                (200, &json!(true), &json!(OWNER))
            );
            for bad in [
                None,
                Some(basic("admin-api:wrong")),
                Some(basic("other:admin-secret")),
                Some(basic("no-colon")),
                Some("Bearer x".to_string()),
                Some("Basic !!!".to_string()),
            ] {
                assert_eq!(
                    ask(bad.as_deref()),
                    (401, json!({ "error": "invalid_client" })),
                    "{bad:?}"
                );
            }
        });
        // Without a configured client nobody may ask over HTTP.
        let log = |_: String| {};
        let (now, random) = (|| 0u64, |b: &mut [u8]| b.fill(1));
        let closed = Issuer::open(URL, OWNER, None, &rig.store, &log, &now, &random).unwrap();
        let mut r = req(
            "POST",
            &format!("{REALM}/protocol/openid-connect/token/introspect"),
            "token=x",
        );
        r.headers.insert(
            "authorization".into(),
            format!("Basic {}", STANDARD.encode(":")),
        );
        assert_eq!(closed.handle(&r).unwrap().status, 401);
    }

    #[test]
    fn the_page_has_a_passkey_button_and_no_password_field() {
        let rig = Rig::new();
        with(&rig, |i| {
            let page = |q: &str| {
                let r = i
                    .handle(&req("GET", &format!("{REALM}/device{q}"), ""))
                    .unwrap();
                assert_eq!(
                    (r.status, r.content_type),
                    (200, "text/html; charset=utf-8")
                );
                String::from_utf8(r.body).unwrap()
            };
            let html = page("?user_code=0A1B-C2D3");
            assert!(html.contains(r#"id="code" value="0A1B-C2D3""#), "{html}");
            assert!(
                html.contains("navigator.credentials.get")
                    && html.contains("navigator.credentials.create")
            );
            assert!(html.contains("userVerification:'required'"));
            assert!(
                !html.to_lowercase().contains("password"),
                "a password field"
            );
            // Nothing but a well-formed code is reflected.
            let html = page("?user_code=%22%3E%3Cscript%3Ealert(1)%3C/script%3E");
            assert!(html.contains(r#"id="code" value="""#) && !html.contains("alert(1)"));
            assert!(page("").contains(r#"id="code" value="""#));
        });
    }

    #[test]
    fn the_passkey_file_is_private_and_a_bad_one_is_an_error() {
        let dir = std::env::temp_dir().join(format!("mw-issuer-store-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = FileStore(dir.join("state/mw/passkeys.json"));
        assert_eq!(store.load().unwrap(), None);
        let a = Authenticator::new(5);
        let keys = vec![Passkey {
            id: a.id.clone(),
            point: spki_point(&a.spki()).unwrap(),
            count: 4,
        }];
        store.save(&passkeys_json(&keys)).unwrap();
        store.save(&passkeys_json(&keys)).unwrap();
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            std::fs::metadata(&store.0).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(dir.join("state/mw"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert_eq!(
            passkeys_from(&store.load().unwrap().unwrap()).unwrap(),
            keys
        );
        for (bad, why) in [
            ("not json", "expected"),
            ("{}", "no passkeys list"),
            (r#"{"passkeys":[{}]}"#, "a passkey has no id"),
            (
                r#"{"passkeys":[{"id":"a"}]}"#,
                "a passkey has no public_key",
            ),
            (
                r#"{"passkeys":[{"id":"a","public_key":"AAAA"}]}"#,
                "a passkey's public_key is not a P-256 key",
            ),
        ] {
            let e = passkeys_from(bad).unwrap_err();
            assert!(e.contains(why), "{bad}: {e}");
        }
        let broken = MemStore {
            text: Mutex::new(Some("{}".into())),
            broken: false,
        };
        let e = Issuer::open(URL, OWNER, None, &broken, &|_| {}, &|| 0, &|_| {})
            .err()
            .unwrap();
        assert_eq!(e, "the passkey file: no passkeys list");
        // A directory where the file should be: load and save say so.
        let blocked = FileStore(dir.join("state"));
        assert!(blocked.load().unwrap_err().contains("state: "));
        assert!(
            FileStore(dir.join("state/mw/passkeys.json/x"))
                .save("x")
                .is_err()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
