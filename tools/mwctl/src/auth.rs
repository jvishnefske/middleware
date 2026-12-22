//! `mwctl auth`: sign in to an OpenID Connect provider (Keycloak) from the
//! command line, for services that take a bearer token (the admin server's
//! certificate enrolment).
//!
//! The provider is named only by the environment, never in this repository:
//! [`ENV_ISSUER`] is the issuer URL (for Keycloak,
//! `https://<auth host>/realms/<realm>`), [`ENV_CLIENT_ID`] the public client
//! (default [`DEFAULT_CLIENT_ID`]).
//!
//! `login` uses the OAuth 2.0 Device Authorization Grant (RFC 8628): mwctl
//! prints a URL and a code, the operator approves in any browser (the
//! machine running mwctl needs none, so it works over SSH), and mwctl polls
//! for the tokens. `token` prints a valid access token, refreshing it first
//! when it is about to expire; it is the only command that prints a token.
//! `logout` forgets the sign-in and revokes the refresh token where the
//! provider offers revocation.
//!
//! `login` asks for one scope beyond the ones the services need,
//! [`OFFLINE_SCOPE`], which on Keycloak means an OFFLINE session: a refresh
//! token that keeps working after the browser session the login was approved
//! in has gone, so a machine driven over SSH does not need the operator and
//! their phone every half hour. How long it lasts is the provider's to say
//! and not mwctl's -- on this realm it is 30 days, idle or not -- and mwctl
//! only records and reports the expiry the provider names in
//! `refresh_expires_in`. That is the default because the sign-in exists to
//! be used unattended, and a half-hour one asks the operator for their
//! passkey in the middle of the work it was meant to authorise.
//! `login --short` asks for the browser-session-length one instead, for a
//! machine that should not hold a weeks-long bearer credential on disk.
//! `logout` revokes the session at the provider BEFORE it forgets it
//! locally: an offline session outlives the store, and the stored refresh
//! token is the only thing that can end it.
//!
//! Tokens are kept in [`ENV_STORE`] (default
//! `$XDG_CONFIG_HOME/mwctl/auth.json`, else `~/.config/mwctl/auth.json`),
//! mode 0600 in a 0700 directory, one entry per issuer and client. The
//! directory must not be a symlink nor group- or world-writable; every write
//! goes to a new private file that is renamed over the store, and each
//! read-modify-write (a refresh included) holds an exclusive lock file
//! beside the store, so concurrent `mwctl auth token` runs do not race.
//! Every URL
//! must be `https://`, except plain `http://` to `localhost` or `127.0.0.1`
//! (tests, a local proxy). Errors never contain a token.

use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The issuer URL.
pub const ENV_ISSUER: &str = "MW_AUTH_ISSUER";
/// The public client mwctl signs in as.
pub const ENV_CLIENT_ID: &str = "MW_AUTH_CLIENT_ID";
/// Where the tokens are kept.
pub const ENV_STORE: &str = "MW_AUTH_STORE";
/// A PEM file of the CA certificate(s) that the issuer's and the
/// enrolment server's HTTPS certificates chain to. Set, mwctl trusts those
/// and nothing else for both; unset, the system's trusted CAs. For a
/// provider whose CA is not a public one, such as the demo's
/// (`scripts/demo/demo.sh`). The same variable `mw-wsgw` reads.
pub const ENV_CA: &str = "MW_AUTH_CA";
/// Optional: an audience the access token must carry, asked for as the scope
/// `audience:server:client_id:<id>` (Dex's way to add a trusted peer's client
/// id to `aud`, so a service that checks for its own audience accepts the
/// token). Unset, no audience scope is asked for.
pub const ENV_AUDIENCE: &str = "MW_AUTH_AUDIENCE";
/// The client when [`ENV_CLIENT_ID`] is unset.
pub const DEFAULT_CLIENT_ID: &str = "mwctl";
/// The scopes asked for: the services check the email.
pub const SCOPE: &str = "openid email";
/// The scope `login` asks for as well, unless `--short`: an offline
/// session, whose refresh token outlives the browser session that approved
/// the login. The provider has to offer it to the client -- on this realm it
/// is an *optional* client scope of `mwctl`, so asking is what grants it.
pub const OFFLINE_SCOPE: &str = "offline_access";
/// An access token this close to expiry (seconds) is refreshed before use.
pub const EARLY: u64 = 30;
/// RFC 8628's grant type.
pub const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";
/// The longest `expires_in` believed (seconds): a day.
pub const MAX_EXPIRES_IN: u64 = 86_400;
/// The longest `refresh_expires_in` believed (seconds): a year. It is not
/// [`MAX_EXPIRES_IN`], because an offline session is meant to outlast a day
/// (30 days on this realm) -- but it is still bounded, so a nonsense answer
/// cannot become a date `status` prints with a straight face.
pub const MAX_REFRESH_EXPIRES_IN: u64 = 31_536_000;
/// The longest device-login polling interval (seconds), `slow_down` included.
pub const MAX_INTERVAL: u64 = 60;
/// How long a store lock held by another mwctl is waited for: longer than
/// one refresh (the HTTP timeout is 20 s).
const LOCK_WAIT: Duration = Duration::from_secs(25);

/// Which provider and client, and where the tokens are kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// The issuer, without a trailing `/`.
    pub issuer: String,
    /// The client id.
    pub client_id: String,
    /// The token store file.
    pub store: PathBuf,
    /// An extra audience to request (see [`ENV_AUDIENCE`]).
    pub audience: Option<String>,
}

impl Config {
    /// From the environment (`var` looks a name up).
    pub fn from_env(var: impl Fn(&str) -> Option<String>) -> Result<Config, String> {
        let issuer = var(ENV_ISSUER).filter(|s| !s.is_empty()).ok_or_else(|| {
            format!("{ENV_ISSUER} is not set: the OpenID Connect issuer, e.g. https://<auth host>/realms/<realm>")
        })?;
        let issuer = issuer.trim_end_matches('/').to_owned();
        check_url(&issuer)?;
        let client_id = var(ENV_CLIENT_ID)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_CLIENT_ID.to_owned());
        let store = match var(ENV_STORE).filter(|s| !s.is_empty()) {
            Some(p) => PathBuf::from(p),
            None => {
                let base = var("XDG_CONFIG_HOME")
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)
                    .or_else(|| {
                        var("HOME")
                            .filter(|s| !s.is_empty())
                            .map(|h| PathBuf::from(h).join(".config"))
                    })
                    .ok_or_else(|| {
                        format!("neither XDG_CONFIG_HOME nor HOME is set; set {ENV_STORE}")
                    })?;
                base.join("mwctl").join("auth.json")
            }
        };
        let audience = var(ENV_AUDIENCE).filter(|s| !s.is_empty());
        if let Some(a) = &audience
            && a.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(format!(
                "{ENV_AUDIENCE} must be one client id, without spaces"
            ));
        }
        Ok(Config {
            issuer,
            client_id,
            store,
            audience,
        })
    }

    fn entry(&self) -> String {
        format!("{} {}", self.issuer, self.client_id)
    }
}

/// `https://` with a host, or `http://` to this machine only.
pub fn check_url(url: &str) -> Result<(), String> {
    if url
        .strip_prefix("https://")
        .is_some_and(|rest| !rest.is_empty() && !rest.starts_with('/'))
    {
        return Ok(());
    }
    if let Some(rest) = url.strip_prefix("http://") {
        let authority = rest.split('/').next().unwrap_or("");
        let host = authority.rsplit_once(':').map_or(authority, |(h, _)| h);
        if !authority.contains('@') && (host == "localhost" || host == "127.0.0.1") {
            return Ok(());
        }
    }
    Err(format!(
        "'{url}' is not an https URL (plain http is allowed only to localhost)"
    ))
}

/// The provider's endpoints, from its discovery document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoints {
    /// RFC 8628's device authorization endpoint.
    pub device: String,
    /// The token endpoint.
    pub token: String,
    /// RFC 7009's revocation endpoint, where offered.
    pub revoke: Option<String>,
}

/// The endpoints in `doc`, which must name `issuer` as its issuer.
pub fn endpoints(doc: &Value, issuer: &str) -> Result<Endpoints, String> {
    match doc["issuer"].as_str() {
        Some(i) if i.trim_end_matches('/') == issuer => {}
        Some(i) => {
            return Err(format!(
                "the discovery document is for issuer '{i}', not '{issuer}'"
            ));
        }
        None => return Err("the discovery document names no issuer".into()),
    }
    let get = |k: &str| doc[k].as_str().map(str::to_owned);
    let device = get("device_authorization_endpoint").ok_or(
        "the provider offers no device login: enable the OAuth 2.0 Device Authorization Grant on the client",
    )?;
    let token = get("token_endpoint").ok_or("the discovery document has no token_endpoint")?;
    check_url(&device)?;
    check_url(&token)?;
    let revoke = get("revocation_endpoint").filter(|u| check_url(u).is_ok());
    Ok(Endpoints {
        device,
        token,
        revoke,
    })
}

/// A sign-in's tokens.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct Tokens {
    /// The bearer token.
    pub access: String,
    /// The refresh token, if the provider gave one.
    pub refresh: Option<String>,
    /// When the access token expires (Unix seconds).
    pub expires_at: u64,
    /// This is an offline session ([`login`] with `offline`). A token
    /// response does not say so -- the request did -- so [`tokens`] leaves
    /// this `false` and the caller sets it.
    pub offline: bool,
    /// When the refresh token expires (Unix seconds), where the provider
    /// named it in `refresh_expires_in`. `None` is "it named none": Keycloak
    /// answers 0 for an offline session with no maximum lifespan.
    pub refresh_expires_at: Option<u64>,
}

impl std::fmt::Debug for Tokens {
    // Never the tokens themselves.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Tokens(expires_at {}, refresh: {}, offline: {}, refresh_expires_at: {:?})",
            self.expires_at,
            self.refresh.is_some(),
            self.offline,
            self.refresh_expires_at
        )
    }
}

/// The tokens in a successful token response received at `now`. `offline` is
/// left `false`: only the request knows, and [`login`] sets it.
pub fn tokens(body: &Value, now: u64) -> Result<Tokens, String> {
    let access = body["access_token"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("the token response has no access_token")?;
    if let Some(t) = body["token_type"].as_str()
        && !t.eq_ignore_ascii_case("bearer")
    {
        return Err(format!("the token is of type '{t}', not Bearer"));
    }
    Ok(Tokens {
        access: access.to_owned(),
        refresh: body["refresh_token"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        expires_at: now.saturating_add(
            body["expires_in"]
                .as_u64()
                .unwrap_or(60)
                .min(MAX_EXPIRES_IN),
        ),
        offline: false,
        refresh_expires_at: body["refresh_expires_in"]
            .as_u64()
            .filter(|s| *s > 0)
            .map(|s| now.saturating_add(s.min(MAX_REFRESH_EXPIRES_IN))),
    })
}

/// `secs` (Unix seconds) as a UTC date, `YYYY-MM-DD`: a 30-day expiry is
/// worth a date and not a number of seconds. Days to a civil date by Howard
/// Hinnant's `civil_from_days`.
pub fn utc_date(secs: u64) -> String {
    let z = (secs / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

/// What `t` is worth from here on, as a clause for [`status`] and for
/// `login`'s last word; empty when there is nothing to say. An offline
/// session is named as one, because what it means for the operator is that a
/// bearer credential now sits on this disk until that date.
pub fn renewal(t: &Tokens) -> String {
    match (t.offline, t.refresh_expires_at) {
        (true, Some(until)) => {
            format!(", offline session, refresh valid until {}", utc_date(until))
        }
        (true, None) => ", offline session".to_owned(),
        (false, _) if t.refresh.is_some() => ", renewable".to_owned(),
        (false, _) => String::new(),
    }
}

/// What one poll of the token endpoint during a device login means.
#[derive(Debug, PartialEq, Eq)]
pub enum Poll {
    /// Approved: the tokens.
    Done(Tokens),
    /// Not approved yet: poll again after the interval.
    Pending,
    /// Polled too fast: add 5 s to the interval (RFC 8628 3.5).
    SlowDown,
    /// The login is over without tokens.
    Failed(String),
}

/// The meaning of a token endpoint answer (`status`, `body`) at `now`.
pub fn poll_outcome(status: u16, body: &Value, now: u64) -> Poll {
    if (200..300).contains(&status) {
        return match tokens(body, now) {
            Ok(t) => Poll::Done(t),
            Err(e) => Poll::Failed(e),
        };
    }
    match body["error"].as_str() {
        Some("authorization_pending") => Poll::Pending,
        Some("slow_down") => Poll::SlowDown,
        Some("access_denied") => Poll::Failed("the sign-in was refused".into()),
        Some("expired_token") => Poll::Failed(
            "the code expired before it was approved; run `mwctl auth login` again".into(),
        ),
        _ => Poll::Failed(provider_error(status, body)),
    }
}

/// An error answer as text: the error code and description, never a token.
fn provider_error(status: u16, body: &Value) -> String {
    match (body["error"].as_str(), body["error_description"].as_str()) {
        (Some(e), Some(d)) => format!("the provider answered {e}: {d}"),
        (Some(e), None) => format!("the provider answered {e}"),
        _ => format!("the provider answered HTTP {status}"),
    }
}

/// `application/x-www-form-urlencoded` of `pairs`.
pub fn form(pairs: &[(&str, &str)]) -> String {
    fn enc(s: &str, out: &mut String) {
        for b in s.bytes() {
            match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                    out.push(b as char)
                }
                b' ' => out.push('+'),
                _ => out.push_str(&format!("%{b:02X}")),
            }
        }
    }
    let mut out = String::new();
    for (i, (k, v)) in pairs.iter().enumerate() {
        if i > 0 {
            out.push('&');
        }
        enc(k, &mut out);
        out.push('=');
        enc(v, &mut out);
    }
    out
}

/// The polling interval a device authorization answer asks for: 5 s by
/// default, at least 1 s and at most [`MAX_INTERVAL`].
pub fn device_interval(d: &Value) -> u64 {
    d["interval"].as_u64().unwrap_or(5).clamp(1, MAX_INTERVAL)
}

/// The interval after a `slow_down` answer (RFC 8628 3.5: 5 s more), at most
/// [`MAX_INTERVAL`].
pub fn slowed(interval: u64) -> u64 {
    interval.saturating_add(5).min(MAX_INTERVAL)
}

/// Unix seconds now.
pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

// ---------------------------------------------------------------------------
// The token store
// ---------------------------------------------------------------------------

fn load(path: &Path) -> Result<Map<String, Value>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => match serde_json::from_str::<Value>(&text) {
            Ok(Value::Object(m)) => Ok(m),
            _ => Err(format!(
                "{} is not a token store; remove it and sign in again",
                path.display()
            )),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Map::new()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// The store's directory, made (mode 0700) if missing. Refused when it is a
/// symlink or, on unix, writable by the group or others: whoever can write
/// it could swap the store or its lock.
fn store_dir(path: &Path) -> Result<PathBuf, String> {
    let dir = match path.parent() {
        Some(d) if !d.as_os_str().is_empty() => d.to_path_buf(),
        _ => PathBuf::from("."),
    };
    let err = |e: std::io::Error| format!("{}: {e}", dir.display());
    let mut b = std::fs::DirBuilder::new();
    b.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    b.create(&dir).map_err(err)?;
    let meta = std::fs::symlink_metadata(&dir).map_err(err)?;
    if meta.file_type().is_symlink() {
        return Err(format!(
            "{} is a symlink; the token store needs a real directory",
            dir.display()
        ));
    }
    if !meta.is_dir() {
        return Err(format!("{} is not a directory", dir.display()));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = meta.permissions().mode() & 0o777;
        if mode & 0o022 != 0 {
            return Err(format!(
                "{} is writable by the group or others (mode {mode:o}); run: chmod 700 {}",
                dir.display(),
                dir.display()
            ));
        }
    }
    Ok(dir)
}

/// `bytes` in a new file at `p`, mode 0600 on unix, synced to disk. Refuses
/// a path that already exists, a symlink included (`create_new`), so a file
/// planted there is neither reused nor followed.
fn write_new_private(p: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    let mut f = o.open(p)?;
    #[cfg(unix)]
    {
        // Explicitly, whatever the umask or the platform did with the mode.
        use std::os::unix::fs::PermissionsExt;
        f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    std::io::Write::write_all(&mut f, bytes)?;
    f.sync_all()
}

/// A name for a new file beside `path` that no other writer uses.
fn unique_beside(path: &Path, suffix: &str) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    let name = path
        .file_name()
        .map_or_else(|| "auth.json".into(), |n| n.to_string_lossy().into_owned());
    let n = N.fetch_add(1, Ordering::Relaxed);
    path.with_file_name(format!(
        ".{name}.{}.{nanos}.{n}.{suffix}",
        std::process::id()
    ))
}

fn store(path: &Path, all: &Map<String, Value>) -> Result<(), String> {
    let err = |e: std::io::Error| format!("{}: {e}", path.display());
    let dir = store_dir(path)?;
    let text =
        serde_json::to_string_pretty(&Value::Object(all.clone())).map_err(|e| e.to_string())?;
    let mut tmp = unique_beside(path, "tmp");
    let mut tries = 0;
    loop {
        match write_new_private(&tmp, text.as_bytes()) {
            Ok(()) => break,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && tries < 8 => {
                tries += 1;
                tmp = unique_beside(path, "tmp");
            }
            Err(e) => {
                if e.kind() != std::io::ErrorKind::AlreadyExists {
                    let _ = std::fs::remove_file(&tmp);
                }
                return Err(format!("{}: {e}", tmp.display()));
            }
        }
    }
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(err(e));
    }
    // The rename itself survives a crash once the directory is synced.
    #[cfg(unix)]
    if let Ok(d) = std::fs::File::open(&dir) {
        let _ = d.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dir;
    Ok(())
}

/// An exclusive hold on the token store: a lock file beside it, made with
/// `create_new` and removed when dropped.
struct StoreLock(PathBuf);

impl StoreLock {
    /// Takes the lock for the store at `path`, waiting up to `wait` for
    /// another mwctl to release it.
    fn take(path: &Path, wait: Duration) -> Result<StoreLock, String> {
        store_dir(path)?;
        let name = path
            .file_name()
            .map_or_else(|| "auth.json".into(), |n| n.to_string_lossy().into_owned());
        let lock = path.with_file_name(format!("{name}.lock"));
        let start = std::time::Instant::now();
        loop {
            match write_new_private(&lock, std::process::id().to_string().as_bytes()) {
                Ok(()) => return Ok(StoreLock(lock)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    if start.elapsed() >= wait {
                        return Err(format!(
                            "{} is locked by another mwctl; if none is running, remove {}",
                            path.display(),
                            lock.display()
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
                Err(e) => return Err(format!("{}: {e}", lock.display())),
            }
        }
    }
}

impl Drop for StoreLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn lock(cfg: &Config) -> Result<StoreLock, String> {
    StoreLock::take(&cfg.store, LOCK_WAIT)
}

/// The saved sign-in for `cfg`, if any.
pub fn saved(cfg: &Config) -> Result<Option<Tokens>, String> {
    let all = load(&cfg.store)?;
    let Some(e) = all.get(&cfg.entry()) else {
        return Ok(None);
    };
    let access = e["access_token"].as_str().unwrap_or_default().to_owned();
    Ok(Some(Tokens {
        access,
        refresh: e["refresh_token"].as_str().map(str::to_owned),
        expires_at: e["expires_at"].as_u64().unwrap_or(0),
        // Both are absent from an entry an older mwctl wrote, and from every
        // ordinary sign-in's entry, which reads as the short session it is.
        offline: e["offline"].as_bool().unwrap_or(false),
        refresh_expires_at: e["refresh_expires_at"].as_u64(),
    }))
}

/// Saves `t` as `cfg`'s sign-in; the caller holds the store lock.
fn save_locked(cfg: &Config, t: &Tokens) -> Result<(), String> {
    let mut all = load(&cfg.store)?;
    let mut e = Map::new();
    e.insert("access_token".into(), json!(t.access));
    e.insert("refresh_token".into(), json!(t.refresh));
    e.insert("expires_at".into(), json!(t.expires_at));
    // Written only when there is something to write, so an ordinary sign-in's
    // entry is byte for byte the entry it always was.
    if t.offline {
        e.insert("offline".into(), json!(true));
    }
    if let Some(until) = t.refresh_expires_at {
        e.insert("refresh_expires_at".into(), json!(until));
    }
    all.insert(cfg.entry(), Value::Object(e));
    store(&cfg.store, &all)
}

/// Saves `t` as `cfg`'s sign-in.
pub fn save(cfg: &Config, t: &Tokens) -> Result<(), String> {
    let _lock = lock(cfg)?;
    save_locked(cfg, t)
}

/// Removes `cfg`'s sign-in and returns it; the caller holds the store lock.
fn forget_locked(cfg: &Config) -> Result<Option<Tokens>, String> {
    let old = saved(cfg)?;
    if old.is_some() {
        let mut all = load(&cfg.store)?;
        all.remove(&cfg.entry());
        store(&cfg.store, &all)?;
    }
    Ok(old)
}

/// Removes `cfg`'s sign-in and returns it.
pub fn forget(cfg: &Config) -> Result<Option<Tokens>, String> {
    let _lock = lock(cfg)?;
    forget_locked(cfg)
}

// ---------------------------------------------------------------------------
// The provider
// ---------------------------------------------------------------------------

/// The HTTP client every request here and in [`crate::enroll`] uses:
/// 20-second timeout, no redirects (one could carry a POSTed token
/// elsewhere), mwctl's user agent, and the CAs [`ENV_CA`] names when it is
/// set.
pub(crate) fn client() -> Result<reqwest::blocking::Client, String> {
    let ca = std::env::var_os(ENV_CA)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from);
    client_trusting(ca.as_deref())
}

/// [`client`], trusting only the CA certificates in `ca` when given.
fn client_trusting(ca: Option<&Path>) -> Result<reqwest::blocking::Client, String> {
    let mut builder = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(20))
        // A redirect could carry a POSTed code or refresh token elsewhere.
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("mwctl/", env!("CARGO_PKG_VERSION")));
    if let Some(path) = ca {
        builder = builder.tls_certs_only(ca_roots(path)?);
    }
    builder.build().map_err(|e| format!("HTTP client: {e}"))
}

/// The CA certificates in the PEM file at `path`, for [`ENV_CA`].
///
/// # Errors
///
/// A sentence naming the variable and the file when it cannot be read, is
/// not PEM, or holds no certificate: a CA file that silently trusted
/// nothing would fail every request with an error about TLS.
fn ca_roots(path: &Path) -> Result<Vec<reqwest::Certificate>, String> {
    let pem = std::fs::read(path).map_err(|e| format!("{ENV_CA} {}: {e}", path.display()))?;
    let roots = reqwest::Certificate::from_pem_bundle(&pem)
        .map_err(|e| format!("{ENV_CA} {}: {}", path.display(), e.without_url()))?;
    if roots.is_empty() {
        return Err(format!(
            "{ENV_CA} {}: no PEM certificate in it",
            path.display()
        ));
    }
    Ok(roots)
}

fn send(req: reqwest::blocking::RequestBuilder, what: &str) -> Result<(u16, Value), String> {
    let resp = req
        .send()
        .map_err(|e| format!("{what}: {}", e.without_url()))?;
    let status = resp.status().as_u16();
    let bytes = resp
        .bytes()
        .map_err(|e| format!("{what}: {}", e.without_url()))?;
    Ok((
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    ))
}

fn post(
    c: &reqwest::blocking::Client,
    url: &str,
    pairs: &[(&str, &str)],
    what: &str,
) -> Result<(u16, Value), String> {
    let req = c
        .post(url)
        .header(
            reqwest::header::CONTENT_TYPE,
            "application/x-www-form-urlencoded",
        )
        .header(reqwest::header::ACCEPT, "application/json")
        .body(form(pairs));
    send(req, what)
}

/// The provider's endpoints for `cfg`.
pub fn discover(c: &reqwest::blocking::Client, cfg: &Config) -> Result<Endpoints, String> {
    let url = format!("{}/.well-known/openid-configuration", cfg.issuer);
    let (status, doc) = send(
        c.get(&url)
            .header(reqwest::header::ACCEPT, "application/json"),
        "discovery",
    )?;
    if status != 200 {
        return Err(format!("discovery at {url} answered HTTP {status}"));
    }
    endpoints(&doc, &cfg.issuer)
}

/// The scope string of a device login: [`SCOPE`], then [`OFFLINE_SCOPE`] when
/// `offline`, then `audience:server:client_id:<audience>` when one is set.
pub fn scope(offline: bool, audience: Option<&str>) -> String {
    let mut s = SCOPE.to_owned();
    if offline {
        s.push(' ');
        s.push_str(OFFLINE_SCOPE);
    }
    if let Some(a) = audience {
        s.push_str(" audience:server:client_id:");
        s.push_str(a);
    }
    s
}

/// The device login: `show` is given the line telling the operator where to
/// approve. With `offline` -- what `mwctl auth login` passes unless
/// `--short` -- asks for [`OFFLINE_SCOPE`] as well, so the refresh token
/// outlives the session that approved it. Saves and returns the tokens.
pub fn login(cfg: &Config, offline: bool, show: &mut dyn FnMut(&str)) -> Result<Tokens, String> {
    let c = client()?;
    let ep = discover(&c, cfg)?;
    // One scope string, built here: a provider that does not offer the
    // offline scope to this client refuses the whole request with
    // invalid_scope, which is the right answer and not a quiet downgrade to a
    // short session the operator did not ask for.
    let scope = scope(offline, cfg.audience.as_deref());
    let (status, d) = post(
        &c,
        &ep.device,
        &[("client_id", &cfg.client_id), ("scope", &scope)],
        "device login",
    )?;
    if !(200..300).contains(&status) {
        return Err(provider_error(status, &d));
    }
    let field = |k: &str| d[k].as_str().filter(|s| !s.is_empty()).map(str::to_owned);
    let device_code = field("device_code").ok_or("the device login answer has no device_code")?;
    let user_code = field("user_code").ok_or("the device login answer has no user_code")?;
    let uri = field("verification_uri").ok_or("the device login answer has no verification_uri")?;
    check_url(&uri)?;
    let open = field("verification_uri_complete")
        .filter(|u| check_url(u).is_ok())
        .unwrap_or(uri);
    let mut interval = device_interval(&d);
    let deadline =
        now().saturating_add(d["expires_in"].as_u64().unwrap_or(600).min(MAX_EXPIRES_IN));
    show(&format!(
        "To sign in, open {open} and confirm the code {user_code}"
    ));
    loop {
        if now() >= deadline {
            return Err(
                "the code expired before it was approved; run `mwctl auth login` again".into(),
            );
        }
        std::thread::sleep(Duration::from_secs(interval));
        let pairs = [
            ("grant_type", DEVICE_GRANT),
            ("device_code", device_code.as_str()),
            ("client_id", &cfg.client_id),
        ];
        let (status, body) = post(&c, &ep.token, &pairs, "token")?;
        match poll_outcome(status, &body, now()) {
            Poll::Done(mut t) => {
                t.offline = offline;
                save(cfg, &t)?;
                return Ok(t);
            }
            Poll::Pending => {}
            Poll::SlowDown => interval = slowed(interval),
            Poll::Failed(e) => return Err(e),
        }
    }
}

fn not_signed_in(cfg: &Config) -> String {
    format!("not signed in to {}: run `mwctl auth login`", cfg.issuer)
}

/// A valid access token for `cfg`: the saved one, or a refreshed one when it
/// expires within [`EARLY`] seconds.
pub fn access_token(cfg: &Config) -> Result<String, String> {
    let t = saved(cfg)?.ok_or_else(|| not_signed_in(cfg))?;
    if t.expires_at > now().saturating_add(EARLY) && !t.access.is_empty() {
        return Ok(t.access);
    }
    // One refresh at a time: another mwctl may be renewing (and the provider
    // rotating) this refresh token. Read it again under the lock; it may be
    // fresh now.
    let _lock = lock(cfg)?;
    let t = saved(cfg)?.ok_or_else(|| not_signed_in(cfg))?;
    if t.expires_at > now().saturating_add(EARLY) && !t.access.is_empty() {
        return Ok(t.access);
    }
    let refresh = t.refresh.ok_or_else(|| {
        format!(
            "the sign-in to {} has expired: run `mwctl auth login`",
            cfg.issuer
        )
    })?;
    let c = client()?;
    let ep = discover(&c, cfg)?;
    let pairs = [
        ("grant_type", "refresh_token"),
        ("refresh_token", refresh.as_str()),
        ("client_id", &cfg.client_id),
    ];
    let (status, body) = post(&c, &ep.token, &pairs, "token refresh")?;
    if !(200..300).contains(&status) {
        return Err(format!(
            "the sign-in to {} could not be renewed ({}): run `mwctl auth login`",
            cfg.issuer,
            provider_error(status, &body)
        ));
    }
    let mut new = tokens(&body, now())?;
    if new.refresh.is_none() {
        new.refresh = Some(refresh);
    }
    // A refresh answer says nothing about which kind of session it renewed,
    // so the kind is carried over. The expiry is carried over too when the
    // answer names none: an offline session's maximum lifespan runs from the
    // sign-in and not from the last refresh, so the date from the sign-in is
    // the one that is still true.
    new.offline = t.offline;
    new.refresh_expires_at = new.refresh_expires_at.or(t.refresh_expires_at);
    save_locked(cfg, &new)?;
    Ok(new.access)
}

/// Asks the provider to revoke `refresh`. `false` when the provider offers
/// no revocation endpoint, refuses, or cannot be reached.
fn revoke(cfg: &Config, refresh: &str) -> bool {
    client()
        .and_then(|c| {
            let ep = discover(&c, cfg)?;
            let url = ep.revoke.ok_or_else(String::new)?;
            let pairs = [
                ("token", refresh),
                ("token_type_hint", "refresh_token"),
                ("client_id", &cfg.client_id),
            ];
            post(&c, &url, &pairs, "revocation").map(|(s, _)| (200..300).contains(&s))
        })
        .unwrap_or(false)
}

/// Forgets `cfg`'s sign-in, revoking its refresh token where the provider
/// offers revocation. Says what was done.
///
/// Revoked first and forgotten second, under one hold on the store. An
/// offline session lives at the provider until it is revoked or its maximum
/// lifespan is up -- 30 days here -- and the refresh token in the store is
/// the only thing that can end it, so dropping the entry first and then
/// failing the revocation would leave a sign-in nothing on this machine can
/// reach. That is also why an unrevoked offline session is reported in those
/// words rather than as a quiet "forgotten here".
///
/// The lock is therefore held across the revocation's two HTTP calls, which
/// a concurrent `mwctl auth token` can now wait out ([`LOCK_WAIT`] is 25 s)
/// and give up on, where before it only ever waited for the store write.
/// That is the right way round: the one thing a refresh racing a logout must
/// not do is quietly re-save a token the operator has just asked to have
/// revoked.
pub fn logout(cfg: &Config) -> Result<String, String> {
    let _lock = lock(cfg)?;
    let Some(t) = saved(cfg)? else {
        return Ok(format!("not signed in to {}", cfg.issuer));
    };
    let revoked = t.refresh.as_deref().is_some_and(|r| revoke(cfg, r));
    forget_locked(cfg)?;
    Ok(match (revoked, t.offline) {
        (true, true) => format!(
            "signed out of {} (the offline session is revoked)",
            cfg.issuer
        ),
        (true, false) => format!(
            "signed out of {} (the refresh token is revoked)",
            cfg.issuer
        ),
        (false, true) => format!(
            "signed out of {} (forgotten here, but the provider did NOT revoke the offline session: it lives on{} unless it is ended in the provider's account console)",
            cfg.issuer,
            match t.refresh_expires_at {
                Some(until) => format!(" until {}", utc_date(until)),
                None => String::new(),
            }
        ),
        (false, false) => format!(
            "signed out of {} (forgotten here; the provider did not revoke it)",
            cfg.issuer
        ),
    })
}

/// One line about `cfg`'s sign-in; never a token.
pub fn status(cfg: &Config) -> Result<String, String> {
    Ok(match saved(cfg)? {
        None => not_signed_in(cfg),
        Some(t) => {
            let left = t.expires_at.saturating_sub(now());
            let renew = renewal(&t);
            if left == 0 {
                format!(
                    "signed in to {} as client {}: the access token has expired{renew}",
                    cfg.issuer, cfg.client_id
                )
            } else {
                format!(
                    "signed in to {} as client {}: the access token expires in {left} s{renew}",
                    cfg.issuer, cfg.client_id
                )
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| {
            pairs
                .iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| (*v).to_owned())
        }
    }

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mwctl-auth-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    /// A self-signed CA certificate (public half only, no key kept), for
    /// the [`ENV_CA`] tests.
    const TEST_CA: &str = "-----BEGIN CERTIFICATE-----\nMIIBvzCCAWWgAwIBAgIUAMWh0PA8eZLqbHpc8KicuuuCpP8wCgYIKoZIzj0EAwIw\nLTErMCkGA1UEAwwibXdjdGwgdGVzdCBDQSAoTVdfQVVUSF9DQSBmaXh0dXJlKTAe\nFw0yNjEyMTMxNDM4MjhaFw0zNjEyMTAxNDM4MjhaMC0xKzApBgNVBAMMIm13Y3Rs\nIHRlc3QgQ0EgKE1XX0FVVEhfQ0EgZml4dHVyZSkwWTATBgcqhkjOPQIBBggqhkjO\nPQMBBwNCAAQMNECPIIdcPZzLQhtgMjahK+SkXw5vMqrtJ2pQMSQULL/AnYiZY3cE\na+5b+5PzLdC7f7+7HbNlGs/zj51MS5MJo2MwYTAdBgNVHQ4EFgQU+A6vzIauPC3F\nA9hw3ZjR+w+vwOIwHwYDVR0jBBgwFoAU+A6vzIauPC3FA9hw3ZjR+w+vwOIwDwYD\nVR0TAQH/BAUwAwEB/zAOBgNVHQ8BAf8EBAMCAgQwCgYIKoZIzj0EAwIDSAAwRQIg\nZI35vVF80y6sVHiQZ31R7OQSH+U5cmybvGMr50DnlR8CIQD6JQ+KGNAJarZSikfC\n7cJtOsYou6JXblIxU61eGvRgyg==\n-----END CERTIFICATE-----\n";

    #[test]
    fn the_ca_file_is_optional_and_must_hold_a_certificate() {
        client_trusting(None).expect("the system's CAs");
        let d = tmp("ca");
        std::fs::create_dir_all(&d).unwrap();

        let e = client_trusting(Some(&d.join("missing.pem"))).expect_err("no file");
        assert!(
            e.starts_with("MW_AUTH_CA ") && e.contains("missing.pem"),
            "{e}"
        );

        let empty = d.join("empty.pem");
        std::fs::write(&empty, "not a certificate\n").unwrap();
        let e = client_trusting(Some(&empty)).expect_err("no certificate in it");
        assert!(e.contains("no PEM certificate"), "{e}");

        let good = d.join("ca.pem");
        std::fs::write(&good, TEST_CA).unwrap();
        assert_eq!(ca_roots(&good).expect("one root").len(), 1);
        client_trusting(Some(&good)).expect("a client trusting that CA alone");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_scope_adds_the_audience_only_when_one_is_configured() {
        assert_eq!(scope(false, None), "openid email");
        assert_eq!(scope(true, None), "openid email offline_access");
        assert_eq!(
            scope(false, Some("svc")),
            "openid email audience:server:client_id:svc"
        );
        assert_eq!(
            scope(true, Some("svc")),
            "openid email offline_access audience:server:client_id:svc"
        );
        let base = [(ENV_ISSUER, "https://a.example"), ("HOME", "/h")];
        let c = Config::from_env(env(&base)).unwrap();
        assert_eq!(c.audience, None);
        let mut with = base.to_vec();
        with.push((ENV_AUDIENCE, "svc"));
        assert_eq!(
            Config::from_env(env(&with)).unwrap().audience.as_deref(),
            Some("svc")
        );
        with[2] = (ENV_AUDIENCE, "a b");
        assert!(
            Config::from_env(env(&with))
                .unwrap_err()
                .contains(ENV_AUDIENCE)
        );
        with[2] = (ENV_AUDIENCE, "");
        assert_eq!(Config::from_env(env(&with)).unwrap().audience, None);
    }

    #[test]
    fn the_issuer_comes_only_from_the_environment() {
        let e = Config::from_env(env(&[("HOME", "/h")])).unwrap_err();
        assert!(e.contains(ENV_ISSUER), "{e}");
        let c = Config::from_env(env(&[
            (ENV_ISSUER, "https://auth.example/realms/r/"),
            ("HOME", "/h"),
        ]))
        .unwrap();
        assert_eq!(c.issuer, "https://auth.example/realms/r");
        assert_eq!(c.client_id, DEFAULT_CLIENT_ID);
        assert_eq!(c.store, PathBuf::from("/h/.config/mwctl/auth.json"));
        let c = Config::from_env(env(&[
            (ENV_ISSUER, "https://a.example"),
            (ENV_CLIENT_ID, "tools"),
            ("XDG_CONFIG_HOME", "/x"),
            ("HOME", "/h"),
        ]))
        .unwrap();
        assert_eq!(
            (c.client_id.as_str(), c.store),
            ("tools", PathBuf::from("/x/mwctl/auth.json"))
        );
    }

    #[test]
    fn only_https_or_local_http_is_accepted() {
        for ok in [
            "https://auth.example/realms/r",
            "http://localhost:8080/r",
            "http://127.0.0.1/x",
        ] {
            assert!(check_url(ok).is_ok(), "{ok}");
        }
        for bad in [
            "http://auth.example/r",
            "http://localhost.evil.example/r",
            "http://127.0.0.1@evil.example/r",
            "ftp://x",
            "https://",
            "https:///path",
            "auth.example",
        ] {
            assert!(check_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn discovery_must_be_for_the_issuer_and_offer_a_device_login() {
        let iss = "https://auth.example/realms/r";
        let good = json!({ "issuer": iss, "device_authorization_endpoint": format!("{iss}/device"),
                           "token_endpoint": format!("{iss}/token"), "revocation_endpoint": "http://evil.example/revoke" });
        let ep = endpoints(&good, iss).unwrap();
        assert_eq!(ep.token, format!("{iss}/token"));
        assert_eq!(
            ep.revoke, None,
            "a plain-http revocation endpoint is not used"
        );
        let other = json!({ "issuer": "https://evil.example", "device_authorization_endpoint": "https://e/d", "token_endpoint": "https://e/t" });
        assert!(endpoints(&other, iss).unwrap_err().contains("not"));
        let no_device = json!({ "issuer": iss, "token_endpoint": format!("{iss}/token") });
        assert!(
            endpoints(&no_device, iss)
                .unwrap_err()
                .contains("Device Authorization")
        );
        let http_token = json!({ "issuer": iss, "device_authorization_endpoint": format!("{iss}/d"), "token_endpoint": "http://evil.example/t" });
        assert!(endpoints(&http_token, iss).is_err());
    }

    #[test]
    fn polls_mean_what_rfc_8628_says() {
        let ok = json!({ "access_token": "a", "refresh_token": "r", "expires_in": 300, "token_type": "Bearer" });
        assert_eq!(
            poll_outcome(200, &ok, 1000),
            Poll::Done(Tokens {
                access: "a".into(),
                refresh: Some("r".into()),
                expires_at: 1300,
                ..Tokens::default()
            })
        );
        assert_eq!(
            poll_outcome(400, &json!({ "error": "authorization_pending" }), 0),
            Poll::Pending
        );
        assert_eq!(
            poll_outcome(400, &json!({ "error": "slow_down" }), 0),
            Poll::SlowDown
        );
        assert!(
            matches!(poll_outcome(400, &json!({ "error": "access_denied" }), 0), Poll::Failed(e) if e.contains("refused"))
        );
        assert!(
            matches!(poll_outcome(400, &json!({ "error": "expired_token" }), 0), Poll::Failed(e) if e.contains("expired"))
        );
        assert!(matches!(poll_outcome(500, &Value::Null, 0), Poll::Failed(e) if e.contains("500")));
        let huge = json!({ "access_token": "a", "expires_in": u64::MAX });
        assert!(
            matches!(poll_outcome(200, &huge, 1000), Poll::Done(t) if t.expires_at == 1000 + MAX_EXPIRES_IN),
            "expires_in is capped at a day"
        );
        let t = tokens(&json!({ "access_token": "a", "expires_in": 300 }), u64::MAX).unwrap();
        assert_eq!(t.expires_at, u64::MAX, "saturates instead of overflowing");
        let mac = json!({ "access_token": "a", "token_type": "MAC" });
        assert!(matches!(poll_outcome(200, &mac, 0), Poll::Failed(e) if e.contains("Bearer")));
    }

    #[test]
    fn the_polling_interval_is_bounded() {
        assert_eq!(device_interval(&json!({})), 5);
        assert_eq!(device_interval(&json!({ "interval": 0 })), 1);
        assert_eq!(
            device_interval(&json!({ "interval": u64::MAX })),
            MAX_INTERVAL
        );
        assert_eq!(slowed(5), 10);
        assert_eq!(slowed(58), MAX_INTERVAL);
        assert_eq!(slowed(u64::MAX), MAX_INTERVAL);
    }

    #[test]
    fn forms_are_url_encoded() {
        assert_eq!(
            form(&[("a", "b c"), ("u", "urn:x/y&z=1")]),
            "a=b+c&u=urn%3Ax%2Fy%26z%3D1"
        );
    }

    #[test]
    fn tokens_are_never_printed() {
        let t = Tokens {
            access: "secret-access".into(),
            refresh: Some("secret-refresh".into()),
            expires_at: 5,
            offline: true,
            refresh_expires_at: Some(1_767_225_600),
        };
        let s = format!("{t:?}");
        assert!(!s.contains("secret"), "{s}");
        assert!(s.contains("offline: true"), "{s}");
    }

    #[test]
    fn the_store_is_private_and_keeps_issuers_apart() {
        let dir = tmp("store");
        let path = dir.join("cfg/mwctl/auth.json");
        let a = Config {
            issuer: "https://a".into(),
            client_id: "mwctl".into(),
            store: path.clone(),
            audience: None,
        };
        let b = Config {
            issuer: "https://b".into(),
            ..a.clone()
        };
        assert_eq!(saved(&a).unwrap(), None);
        let ta = Tokens {
            access: "A".into(),
            refresh: Some("RA".into()),
            expires_at: 9,
            ..Tokens::default()
        };
        save(&a, &ta).unwrap();
        save(
            &b,
            &Tokens {
                access: "B".into(),
                expires_at: 7,
                ..Tokens::default()
            },
        )
        .unwrap();
        assert_eq!(saved(&a).unwrap(), Some(ta.clone()));
        assert_eq!(saved(&b).unwrap().unwrap().access, "B");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
            assert_eq!(
                std::fs::metadata(path.parent().unwrap())
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o700
            );
        }
        assert_eq!(forget(&a).unwrap(), Some(ta));
        assert_eq!(saved(&a).unwrap(), None);
        assert!(
            saved(&b).unwrap().is_some(),
            "the other issuer's sign-in is kept"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A one-thread HTTP/1.1 provider on 127.0.0.1: discovery, device
    /// authorization, and a token endpoint that is pending once, then
    /// approves; refresh and revocation. Records the token requests, and the
    /// device requests separately, so a test can read the scope that was
    /// asked for. Like Keycloak, it answers a 30-day `refresh_expires_in`
    /// when the device request asked for the offline scope and half an hour
    /// when it did not.
    struct FakeProvider {
        issuer: String,
        seen: Arc<Mutex<Vec<String>>>,
        devices: Arc<Mutex<Vec<String>>>,
    }

    impl FakeProvider {
        fn start() -> FakeProvider {
            FakeProvider::with_revocation(200)
        }

        /// `revoke_status` is what the revocation endpoint answers, so a
        /// logout the provider will not honour can be tested too.
        fn with_revocation(revoke_status: u16) -> FakeProvider {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let issuer = format!(
                "http://127.0.0.1:{}/realms/test",
                listener.local_addr().unwrap().port()
            );
            let seen = Arc::new(Mutex::new(Vec::new()));
            let devices = Arc::new(Mutex::new(Vec::new()));
            let (iss, log, dev_log) = (issuer.clone(), seen.clone(), devices.clone());
            std::thread::spawn(move || {
                let mut polls = 0;
                let mut offline = false;
                for stream in listener.incoming() {
                    let Ok(mut s) = stream else { continue };
                    let mut r = BufReader::new(s.try_clone().unwrap());
                    let mut line = String::new();
                    r.read_line(&mut line).unwrap();
                    let path = line.split_whitespace().nth(1).unwrap_or("").to_owned();
                    let mut len = 0;
                    loop {
                        let mut h = String::new();
                        r.read_line(&mut h).unwrap();
                        if h == "\r\n" || h.is_empty() {
                            break;
                        }
                        if let Some(v) = h.to_ascii_lowercase().strip_prefix("content-length:") {
                            len = v.trim().parse().unwrap();
                        }
                    }
                    let mut body = vec![0; len];
                    r.read_exact(&mut body).unwrap();
                    let body = String::from_utf8(body).unwrap();
                    let (code, out) = match path.trim_start_matches("/realms/test") {
                        "/.well-known/openid-configuration" => (
                            200,
                            json!({
                                "issuer": iss,
                                "device_authorization_endpoint": format!("{iss}/device"),
                                "token_endpoint": format!("{iss}/token"),
                                "revocation_endpoint": format!("{iss}/revoke"),
                            }),
                        ),
                        "/device" => {
                            offline = body.contains("offline_access");
                            dev_log.lock().unwrap().push(body.clone());
                            (
                                200,
                                json!({
                                    "device_code": "dc-1", "user_code": "WXYZ-1234",
                                    "verification_uri": format!("{iss}/device-ui"), "interval": 1, "expires_in": 30,
                                }),
                            )
                        }
                        "/token" => {
                            log.lock().unwrap().push(body.clone());
                            if body.contains("grant_type=refresh_token") {
                                (
                                    200,
                                    json!({ "access_token": "access-2", "expires_in": 300, "token_type": "Bearer" }),
                                )
                            } else {
                                polls += 1;
                                if polls == 1 {
                                    (400, json!({ "error": "authorization_pending" }))
                                } else {
                                    // Already expired, so the next `token` must refresh.
                                    (
                                        200,
                                        json!({ "access_token": "access-1", "refresh_token": "refresh-1",
                                                  "expires_in": 0, "token_type": "Bearer",
                                                  "refresh_expires_in": if offline { 2_592_000 } else { 1_800 } }),
                                    )
                                }
                            }
                        }
                        "/revoke" => {
                            log.lock().unwrap().push(format!("revoke {body}"));
                            (revoke_status, Value::Null)
                        }
                        _ => (404, Value::Null),
                    };
                    let text = if out.is_null() {
                        String::new()
                    } else {
                        out.to_string()
                    };
                    let _ = write!(
                        s,
                        "HTTP/1.1 {code} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{text}",
                        text.len()
                    );
                }
            });
            FakeProvider {
                issuer,
                seen,
                devices,
            }
        }

        fn cfg(&self, dir: &Path) -> Config {
            Config {
                issuer: self.issuer.clone(),
                client_id: "mwctl".into(),
                store: dir.join("auth.json"),
                audience: None,
            }
        }
    }

    #[test]
    fn a_short_login_token_refresh_and_logout_against_a_provider() {
        let p = FakeProvider::start();
        let dir = tmp("flow");
        let cfg = p.cfg(&dir);
        assert!(access_token(&cfg).unwrap_err().contains("auth login"));

        let mut shown = Vec::new();
        let t = login(&cfg, false, &mut |l| shown.push(l.to_owned())).unwrap();
        assert_eq!(t.access, "access-1");
        assert!(!t.offline);
        assert!(
            shown[0].contains("WXYZ-1234") && shown[0].contains("/device-ui"),
            "{shown:?}"
        );
        let asked = p.devices.lock().unwrap().clone();
        assert_eq!(asked.len(), 1);
        assert!(
            asked[0].contains("scope=openid+email") && !asked[0].contains("offline_access"),
            "a short login (auth login --short) asks for no offline scope: {:?}",
            asked[0]
        );
        let polls = p.seen.lock().unwrap().clone();
        assert_eq!(polls.len(), 2, "pending once, then approved");
        assert!(
            polls[1].contains("grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Adevice_code")
        );
        assert!(polls[1].contains("device_code=dc-1") && polls[1].contains("client_id=mwctl"));

        // Expired at once: `token` refreshes, keeps the refresh token the
        // provider did not rotate, and saves the new access token.
        assert_eq!(access_token(&cfg).unwrap(), "access-2");
        assert!(
            p.seen
                .lock()
                .unwrap()
                .last()
                .unwrap()
                .contains("refresh_token=refresh-1")
        );
        assert_eq!(
            saved(&cfg).unwrap().unwrap().refresh.as_deref(),
            Some("refresh-1")
        );
        assert_eq!(
            access_token(&cfg).unwrap(),
            "access-2",
            "valid now: no second refresh"
        );
        let s = status(&cfg).unwrap();
        assert!(s.contains("expires in") && s.contains(", renewable"), "{s}");
        assert!(!s.contains("offline"), "a short sign-in is not one: {s}");

        let out = logout(&cfg).unwrap();
        assert!(out.contains("the refresh token is revoked"), "{out}");
        assert!(
            p.seen
                .lock()
                .unwrap()
                .last()
                .unwrap()
                .starts_with("revoke token=refresh-1")
        );
        assert_eq!(saved(&cfg).unwrap(), None);
        assert!(logout(&cfg).unwrap().contains("not signed in"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_default_login_asks_for_the_offline_scope_keeps_it_and_revokes_it() {
        let p = FakeProvider::start();
        let dir = tmp("offline-flow");
        let cfg = p.cfg(&dir);

        let t = login(&cfg, true, &mut |_| {}).unwrap();
        assert!(t.offline, "the login asked for an offline session");
        let asked = p.devices.lock().unwrap().clone();
        assert_eq!(asked.len(), 1);
        assert!(
            asked[0].contains("scope=openid+email+offline_access"),
            "a plain login adds the offline scope to the ones the services need: {:?}",
            asked[0]
        );
        // The provider named a 30-day refresh expiry; status prints the date.
        let until = t.refresh_expires_at.expect("the provider named an expiry");
        let s = status(&cfg).unwrap();
        assert!(
            s.contains(&format!(
                "offline session, refresh valid until {}",
                utc_date(until)
            )),
            "{s}"
        );

        // A refresh is what it always was, and both facts survive it: the
        // renewed session is still an offline one, and the maximum lifespan
        // still runs from the sign-in, so the date does not slide forward.
        assert_eq!(access_token(&cfg).unwrap(), "access-2");
        assert!(
            p.seen
                .lock()
                .unwrap()
                .last()
                .unwrap()
                .contains("refresh_token=refresh-1")
        );
        let after = saved(&cfg).unwrap().unwrap();
        assert!(after.offline, "{after:?}");
        assert_eq!(after.refresh_expires_at, Some(until), "{after:?}");

        // Logout revokes it AT THE PROVIDER: an offline session would
        // otherwise outlive the store it was forgotten from.
        let out = logout(&cfg).unwrap();
        assert!(out.contains("the offline session is revoked"), "{out}");
        assert!(
            p.seen
                .lock()
                .unwrap()
                .last()
                .unwrap()
                .starts_with("revoke token=refresh-1"),
            "{:?}",
            p.seen.lock().unwrap()
        );
        assert_eq!(saved(&cfg).unwrap(), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_offline_session_the_provider_will_not_revoke_is_reported_as_still_alive() {
        let p = FakeProvider::with_revocation(503);
        let dir = tmp("offline-unrevoked");
        let cfg = p.cfg(&dir);
        let t = login(&cfg, true, &mut |_| {}).unwrap();
        let out = logout(&cfg).unwrap();
        assert!(out.contains("did NOT revoke the offline session"), "{out}");
        assert!(
            out.contains(&format!(
                "until {}",
                utc_date(t.refresh_expires_at.unwrap())
            )),
            "it says how long the thing it could not revoke lasts: {out}"
        );
        assert_eq!(
            saved(&cfg).unwrap(),
            None,
            "forgotten here all the same, so logout is not a dead end"
        );

        // A plain sign-in the provider will not revoke says the milder thing
        // it always said: what is left behind is a session that was going to
        // expire within the hour anyway.
        let plain = p.cfg(&tmp("plain-unrevoked"));
        login(&plain, false, &mut |_| {}).unwrap();
        let out = logout(&plain).unwrap();
        assert!(out.contains("the provider did not revoke it"), "{out}");
        assert!(!out.contains("offline"), "{out}");
        let _ = std::fs::remove_dir_all(plain.store.parent().unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_refresh_expiry_is_read_bounded_and_zero_means_none() {
        let at = 1_000;
        let read = |b: Value| tokens(&b, at).unwrap();
        let t = read(json!({ "access_token": "a", "refresh_expires_in": 2_592_000 }));
        assert_eq!(t.refresh_expires_at, Some(at + 2_592_000));
        assert!(
            !t.offline,
            "a token response does not say which kind of session it is"
        );
        // Keycloak answers 0 for an offline session with no maximum lifespan.
        assert_eq!(
            read(json!({ "access_token": "a", "refresh_expires_in": 0 })).refresh_expires_at,
            None
        );
        assert_eq!(
            read(json!({ "access_token": "a" })).refresh_expires_at,
            None
        );
        assert_eq!(
            read(json!({ "access_token": "a", "refresh_expires_in": u64::MAX })).refresh_expires_at,
            Some(at + MAX_REFRESH_EXPIRES_IN),
            "bounded at a year"
        );
        // And the access token's own clamp is untouched by any of it.
        let both =
            read(json!({ "access_token": "a", "expires_in": u64::MAX, "refresh_expires_in": 60 }));
        assert_eq!(
            (both.expires_at, both.refresh_expires_at),
            (at + MAX_EXPIRES_IN, Some(at + 60))
        );
        let late = tokens(
            &json!({ "access_token": "a", "refresh_expires_in": 60 }),
            u64::MAX,
        )
        .unwrap();
        assert_eq!(
            late.refresh_expires_at,
            Some(u64::MAX),
            "saturates instead of overflowing"
        );
    }

    #[test]
    fn a_refresh_expiry_is_printed_as_a_utc_date() {
        assert_eq!(utc_date(0), "1970-01-01");
        assert_eq!(utc_date(86_399), "1970-01-01");
        assert_eq!(utc_date(86_400), "1970-01-02");
        assert_eq!(utc_date(951_782_400), "2000-02-29", "a leap day");
        assert_eq!(utc_date(1_767_225_600), "2026-01-01");
        assert_eq!(
            utc_date(4_107_542_400),
            "2100-03-01",
            "2100 is not a leap year"
        );
    }

    #[test]
    fn what_a_sign_in_is_worth_is_said_in_one_clause() {
        assert_eq!(renewal(&Tokens::default()), "");
        assert_eq!(
            renewal(&Tokens {
                refresh: Some("r".into()),
                ..Tokens::default()
            }),
            ", renewable"
        );
        assert_eq!(
            renewal(&Tokens {
                offline: true,
                refresh: Some("r".into()),
                refresh_expires_at: Some(1_767_225_600),
                ..Tokens::default()
            }),
            ", offline session, refresh valid until 2026-01-01"
        );
        assert_eq!(
            renewal(&Tokens {
                offline: true,
                refresh: Some("r".into()),
                ..Tokens::default()
            }),
            ", offline session",
            "a provider that names no expiry is not given a date"
        );
    }

    #[test]
    fn an_offline_session_is_remembered_and_an_older_store_is_not_one() {
        let dir = tmp("offline-store");
        let cfg = one(&dir);
        let t = Tokens {
            access: "A".into(),
            refresh: Some("R".into()),
            expires_at: 9,
            offline: true,
            refresh_expires_at: Some(1_767_225_600),
        };
        save(&cfg, &t).unwrap();
        assert_eq!(saved(&cfg).unwrap(), Some(t));
        // An ordinary sign-in's entry carries neither key, so a store written
        // by an mwctl that had never heard of offline sessions reads as the
        // short session it is.
        save(&cfg, &tok()).unwrap();
        let text = std::fs::read_to_string(&cfg.store).unwrap();
        assert!(
            !text.contains("offline") && !text.contains("refresh_expires_at"),
            "{text}"
        );
        assert_eq!(saved(&cfg).unwrap(), Some(tok()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn one(dir: &Path) -> Config {
        Config {
            issuer: "https://a".into(),
            client_id: "mwctl".into(),
            store: dir.join("auth.json"),
            audience: None,
        }
    }

    fn tok() -> Tokens {
        Tokens {
            access: "A".into(),
            expires_at: 9,
            ..Tokens::default()
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_planted_world_writable_tmp_file_does_not_loosen_the_store() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tmp("planted");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let planted = dir.join("auth.tmp");
        std::fs::write(&planted, "planted").unwrap();
        std::fs::set_permissions(&planted, std::fs::Permissions::from_mode(0o666)).unwrap();
        save(&one(&dir), &tok()).unwrap();
        let store = dir.join("auth.json");
        assert_eq!(
            std::fs::metadata(&store).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::read_to_string(&planted).unwrap(),
            "planted",
            "not reused"
        );
        // And a temporary file that already exists is never opened.
        assert!(write_new_private(&planted, b"x").is_err());
        assert_eq!(std::fs::read_to_string(&planted).unwrap(), "planted");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_tmp_file_is_not_followed() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tmp("symlink");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let victim = tmp("symlink-victim");
        std::fs::create_dir_all(&victim).unwrap();
        let target = victim.join("target");
        std::fs::write(&target, "untouched").unwrap();
        let link = dir.join("auth.tmp");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let dangling = dir.join("dangling.tmp");
        std::os::unix::fs::symlink(victim.join("new"), &dangling).unwrap();
        save(&one(&dir), &tok()).unwrap();
        assert!(
            write_new_private(&link, b"x").is_err(),
            "an existing symlink is refused"
        );
        assert!(
            write_new_private(&dangling, b"x").is_err(),
            "a dangling one too"
        );
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "untouched");
        assert!(!victim.join("new").exists());
        assert_eq!(saved(&one(&dir)).unwrap(), Some(tok()));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&victim);
    }

    #[cfg(unix)]
    #[test]
    fn a_group_writable_or_symlinked_store_directory_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tmp("groupw");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o770)).unwrap();
        let e = save(&one(&dir), &tok()).unwrap_err();
        assert!(e.contains("writable by the group or others"), "{e}");
        assert!(!dir.join("auth.json").exists());
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o707)).unwrap();
        assert!(save(&one(&dir), &tok()).is_err(), "world-writable too");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let real = tmp("linked-real");
        std::fs::create_dir_all(&real).unwrap();
        let linked = dir.join("linked");
        std::os::unix::fs::symlink(&real, &linked).unwrap();
        let e = save(&one(&linked), &tok()).unwrap_err();
        assert!(e.contains("symlink"), "{e}");
        assert!(!real.join("auth.json").exists());
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&real);
    }

    #[test]
    fn the_store_lock_is_exclusive_and_released() {
        let dir = tmp("lock");
        let cfg = one(&dir);
        let held = StoreLock::take(&cfg.store, Duration::ZERO).unwrap();
        let e = StoreLock::take(&cfg.store, Duration::from_millis(120))
            .err()
            .unwrap();
        assert!(e.contains("locked by another mwctl"), "{e}");
        drop(held);
        assert!(!dir.join("auth.json.lock").exists(), "removed after use");
        // Concurrent writers each keep their entry: no lost update.
        let threads: Vec<_> = (0..8)
            .map(|i| {
                let cfg = Config {
                    issuer: format!("https://i{i}"),
                    ..cfg.clone()
                };
                std::thread::spawn(move || save(&cfg, &tok()).unwrap())
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        assert_eq!(load(&cfg.store).unwrap().len(), 8);
        let left: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(
            left,
            [std::ffi::OsString::from("auth.json")],
            "no temporary or lock file left"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
