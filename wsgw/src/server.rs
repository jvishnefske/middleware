//! The `axum` wiring: four routes, the real introspection client, the
//! structured log, and the configuration that comes only from the
//! environment.
//!
//! Deliberately thin. Every decision this file reaches for is made
//! somewhere that has a test without a socket in it — [`crate::auth`] for
//! the token, [`crate::ticket`] for the ticket, [`crate::policy`] for the
//! keys, [`crate::session`] for the order of a connection's life. What is
//! here is HTTP: which path, which status, which header, and which bytes
//! come back.
//!
//! # The four routes
//!
//! | route | what |
//! | --- | --- |
//! | `POST /api/session` | the bearer check, then a one-time ticket |
//! | `GET /ws?ticket=…` | redeem, upgrade, run a [`Session`] |
//! | `GET /healthz` | liveness, and whether the mesh session is open |
//! | `GET /metrics` | [`Metrics`]'s Prometheus text |
//!
//! There is no `OPTIONS` handler and no `Access-Control-Allow-*`: CORS is
//! `docs/wsgw.md` §6's item 7, a deployment's to add at the ingress, and
//! an endpoint that invented its own allowed origin would be an endpoint
//! that decided a deployment's cross-origin policy for it.
//!
//! # One node per process
//!
//! [`Config::node`] is the node this endpoint serves, and it is the one
//! piece of configuration `docs/wsgw.md` §3's table does not list even
//! though §8 ("the endpoint probes **its configured node** once at
//! startup"), design.md's WG12 and [`crate::mesh::Mesh::open`]'s
//! signature all require it. It cannot be dropped, and it cannot come
//! from the request either: [`Tickets::redeem`] takes the node a ticket
//! must be bound to, and the browser's upgrade URL carries **only** the
//! ticket (`new WebSocket(url)` can set no header, which is the whole
//! reason the ticket exists). So the node is read from
//! `MW_WSGW_NODE`; `docs/wsgw.md` §3, `nix/wsgw.nix` and the integration
//! rig's `wsgw_env` each need the matching one-line addition.
//!
//! # The introspection seam is deliberately not `auth::BlockingIntrospect`
//!
//! [`crate::auth::BlockingIntrospect`] is a blocking-shaped `fn`, so that
//! [`crate::auth::check`] can run the whole numbered list as one pure
//! function with one fake — and its module docs say in so many words what
//! an `async` shell should do instead: reproduce the two lines `check`
//! wraps ([`crate::auth::bearer`], `await` the introspection, then
//! [`crate::auth::decide`]), or [`Decision::IdpUnreachable`] if the
//! provider did not answer. [`check`] here is those three lines, over
//! [`Introspect`], which is the same seam with an `async` shape. The
//! alternative is `block_on` inside a runtime thread, which is the exact
//! mistake `wsgw/Cargo.toml` refuses `mwctl::zlink::ZenohLink` for.
//!
//! It returns the [`Introspection`] as well as the [`Decision`], because
//! minting a ticket needs two things out of it that a `Decision` cannot
//! carry: the subject's email (the ticket is bound to it, and it is the
//! one identifier of a person that is logged) and `exp` (the session
//! cannot outlive the token that bought it).
//!
//! # Never logged
//!
//! No log line in this file carries the token, any part of it, its
//! length, or the introspection client's secret — and no refusal body
//! echoes anything the caller sent. The secret lives in a
//! [`Secret`], whose `Debug` and `Display` are `<redacted>` and whose one
//! way out is [`Secret::expose`], called exactly once here (in
//! [`Keycloak::introspect`], where it is the `Authorization` header's
//! password).

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::body::Bytes;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{DefaultBodyLimit, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use middleware::Key;
use middleware::transport::SenderId;
use serde::Deserialize;

use crate::auth::{self, Decision, Introspection, Policy, Secret};
use crate::limits::Limits;
use crate::metrics::Metrics;
use crate::policy::{self, KeyAllow};
use crate::session::{self, Clock, Ended, Incoming, Monotonic, NodeLink, Session, Telemetry, log};
use crate::ticket::{self, Grant, Reject, Tickets};

/// Where the bearer buys a ticket. The same constant the page holds as
/// `SESSION_PATH` (`web/src/mesh/wsgw.ts`).
pub const SESSION_PATH: &str = "/api/session";
/// Where the socket connects, with `?ticket=`. The page's `WS_PATH`.
pub const WS_PATH: &str = "/ws";
/// Liveness, and whether the mesh session is open.
pub const HEALTH_PATH: &str = "/healthz";
/// The Prometheus text exposition.
pub const METRICS_PATH: &str = "/metrics";

/// The content type `GET /metrics` answers with. Version `0.0.4` is the
/// Prometheus text format [`Metrics`]'s `Display` writes; a scraper reads
/// the version from here and not from the body.
pub const METRICS_CONTENT_TYPE: &str = "text/plain; version=0.0.4";

/// `host:port` to serve on.
pub const ENV_LISTEN: &str = "MW_WSGW_LISTEN";
/// `<id>:<secret>` for the resource server that may introspect. From an
/// `EnvironmentFile` only — it must never land in a unit file.
pub const ENV_INTROSPECT_CLIENT: &str = "MW_WSGW_INTROSPECT_CLIENT";
/// The request keys a page may reach. **Unset** takes the default set;
/// set-but-empty allows none (`docs/wsgw.md` §3).
pub const ENV_ALLOW_KEYS: &str = "MW_WSGW_ALLOW_KEYS";
/// The telemetry prefixes a page may subscribe to and publish on. Empty
/// means none, which is the default on purpose.
pub const ENV_ALLOW_TELEMETRY: &str = "MW_WSGW_ALLOW_TELEMETRY";
/// A `tls/` locator for the mesh router.
pub const ENV_ROUTER: &str = "MW_ZENOH_ROUTER";
/// A directory holding `ca`, `cert` and `key`.
pub const ENV_TLS_DIR: &str = "MW_ZENOH_TLS_DIR";
/// The node this endpoint serves, 16 lowercase hex digits (module docs on
/// why this exists and where else it needs listing).
pub const ENV_NODE: &str = "MW_WSGW_NODE";
/// A PEM file of the CA certificate(s) the issuer's HTTPS certificate
/// chains to. Set, introspection trusts those and nothing else; unset, the
/// system's trusted CAs. For an issuer whose CA is not a public one, such
/// as the demo's (`scripts/demo/demo.sh`) and the test rig's. The same
/// variable `mwctl` reads.
pub const ENV_AUTH_CA: &str = "MW_AUTH_CA";

/// Loopback: something in front terminates TLS, so binding a routable
/// address is a deliberate choice rather than the default. The same
/// default `nix/wsgw.nix` has.
pub const DEFAULT_LISTEN: &str = "127.0.0.1:8099";

/// The largest `POST /api/session` body read.
///
/// The body is `{"node":"<16 hex>"}` — 27 bytes. 256 is ten times that,
/// which leaves room for whitespace and a member a later page adds, and
/// is still small enough that an unauthenticated caller cannot make this
/// endpoint hold anything.
pub const MAX_SESSION_BODY: usize = 256;

/// How long the identity provider is given to answer an introspection.
///
/// Five seconds. Past that the caller is told `idp-unreachable` (a 502,
/// not a refusal of them), which is a better answer than a page that
/// hangs on a sign-in — and `docs/wsgw.md` §3's check 2 exists precisely
/// so that an outage reads as an outage.
pub const INTROSPECT_TIMEOUT: Duration = Duration::from_secs(5);

/// RFC 7662 at a Keycloak realm: `<issuer>` + this.
pub const INTROSPECT_PATH: &str = "/protocol/openid-connect/token/introspect";

/// How long one mesh query is given before it is reported to the page as
/// [`middleware::transport::HandlerError::Unavailable`].
///
/// `mwctl::zlink::query_timeout` raises this per key for the verbs that
/// erase or hash, so this is the floor and not the whole rule — the same
/// arrangement the product's own tool uses, rather than a number invented
/// here.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(2);

/// Everything the endpoint needs that it did not decide for itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    /// `MW_WSGW_LISTEN`.
    pub listen: String,
    /// The issuer, the clients, the audience and the operators.
    pub policy: Policy,
    /// The introspecting client's id. Not a secret, and logged at start.
    pub introspect_id: String,
    /// Its secret. Never logged, never formatted (see [`Secret`]).
    pub introspect_secret: Secret,
    /// What a page may ask for and subscribe to.
    pub allow: KeyAllow,
    /// The node this endpoint serves, as 16 lowercase hex digits.
    pub node: String,
    /// The same node as the mesh addresses it.
    pub node_id: SenderId,
    /// `MW_ZENOH_ROUTER`.
    pub router: String,
    /// `MW_ZENOH_TLS_DIR`.
    pub tls_dir: PathBuf,
    /// `MW_AUTH_CA`: the CA file introspection trusts, when not the
    /// system's.
    pub auth_ca: Option<PathBuf>,
}

impl Config {
    /// Reads the whole of `docs/wsgw.md` §3 (plus [`ENV_NODE`], module
    /// docs) from `var`.
    ///
    /// Taking a lookup function rather than reading the process
    /// environment is what lets the table have a test: `std::env::var`
    /// is global mutable state, and a test that set it would be a test
    /// that could not run beside another one.
    ///
    /// # Errors
    ///
    /// A sentence naming the variable and what it is for. Nothing here
    /// falls back to a value nobody chose: a service that starts and
    /// then refuses every operator is worse than one that will not
    /// start, which is the same judgement `nix/wsgw.nix`'s assertions
    /// make at build time.
    pub fn from_env(var: impl Fn(&str) -> Option<String>) -> Result<Config, String> {
        let get = |name: &str| {
            var(name)
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
        };
        // The four token values, with their own refusals. An empty
        // `MW_WSGW_CLIENTS` or `MW_WSGW_ALLOW` is refused *there*, which
        // is `nix/wsgw.nix`'s first assertion enforced a second time at
        // run time: the environment is not only written by Nix.
        let policy = Policy::from_env(&var)?;
        let client = get(ENV_INTROSPECT_CLIENT).ok_or_else(|| {
            format!(
                "{ENV_INTROSPECT_CLIENT} is not set: the introspecting client as <id>:<secret>, \
                 from an EnvironmentFile and never from the unit file"
            )
        })?;
        // `split_once`, so a secret containing a colon survives intact.
        let (introspect_id, secret) = client.split_once(':').ok_or_else(|| {
            format!("{ENV_INTROSPECT_CLIENT} is <id>:<secret>; there is no colon in it")
        })?;
        if introspect_id.is_empty() || secret.is_empty() {
            return Err(format!(
                "{ENV_INTROSPECT_CLIENT} is <id>:<secret>; one of the two halves is empty"
            ));
        }
        let node = get(ENV_NODE).ok_or_else(|| {
            format!("{ENV_NODE} is not set: the node this endpoint serves, 16 lowercase hex digits")
        })?;
        let node_id = parse_node(&node)?;
        // Unset takes the default set; set-but-empty allows none. That is
        // `docs/wsgw.md` §3 exactly, and it is worth knowing that
        // `nix/wsgw.nix` always *sets* this variable (to "" for an empty
        // `allowKeys`), so a deployment that leaves `allowKeys` empty
        // gets a gateway that allows no request keys rather than the
        // default set its description promises. That is one line in
        // `nix/wsgw.nix` -- `lib.optionalAttrs` round this entry -- and
        // not something to paper over here by reading "" as "default":
        // "allow nothing" has to be sayable.
        let telemetry_spec = var(ENV_ALLOW_TELEMETRY).unwrap_or_default();
        let allow = match var(ENV_ALLOW_KEYS) {
            Some(spec) => KeyAllow::parse(&spec, &telemetry_spec)?,
            None => KeyAllow::parse(&default_keys(), &telemetry_spec)?,
        };
        let router = get(ENV_ROUTER).ok_or_else(|| {
            format!("{ENV_ROUTER} is not set: the mesh router, e.g. tls/mesh.example:7447")
        })?;
        let tls_dir = get(ENV_TLS_DIR).ok_or_else(|| {
            format!("{ENV_TLS_DIR} is not set: a directory holding ca, cert and key")
        })?;
        Ok(Config {
            listen: get(ENV_LISTEN).unwrap_or_else(|| DEFAULT_LISTEN.to_owned()),
            policy,
            introspect_id: introspect_id.to_owned(),
            introspect_secret: Secret::new(secret.to_owned()),
            allow,
            node,
            node_id,
            router,
            tls_dir: PathBuf::from(tls_dir),
            auth_ca: get(ENV_AUTH_CA).map(PathBuf::from),
        })
    }
}

/// The default allowlist as a spec string: the six deploy keys and the
/// four read-only ones, which is what [`KeyAllow::default`] holds.
///
/// Built from [`policy::DEPLOY`] and [`policy::READ`] rather than written
/// out, so the default cannot drift from the module that defines it.
fn default_keys() -> String {
    policy::DEPLOY
        .iter()
        .chain(policy::READ.iter())
        .map(|k| k.as_str())
        .collect::<Vec<_>>()
        .join(",")
}

/// A node id, as the mesh addresses it.
///
/// `mwctl::zlink::parse_node` is the authority on what a node id *is* —
/// it is the same function that turns the string into the `SenderId` a
/// query is addressed to. The lowercase rule is this crate's own and is
/// about spelling rather than identity (see
/// [`crate::proto`]): `parse_node` accepts `A1` and `a1` alike, and two
/// spellings of one node would be two log subjects, two metric label
/// values and a `Grant::node` comparison that failed for a punctuation
/// mark.
///
/// # Errors
///
/// A sentence naming the rule the string broke. It quotes the string,
/// which is safe: a node id is not a credential, and a caller that sent
/// something else gets told what a node id looks like.
pub fn parse_node(s: &str) -> Result<SenderId, String> {
    if !s
        .bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(format!("{s:?} is not a node id: 16 lowercase hex digits"));
    }
    mwctl::zlink::parse_node(s)
        .ok_or_else(|| format!("{s:?} is not a node id: 16 lowercase hex digits"))
}

/// The introspection call, `async`-shaped (module docs on why this is not
/// [`auth::BlockingIntrospect`]).
pub trait Introspect: Send + Sync + 'static {
    /// Why the provider could not be asked or did not answer usefully.
    /// Only its `Display` is used, for the log; it **must not** contain
    /// the token.
    type Error: core::fmt::Display + Send;

    /// Introspects `token` at the provider.
    ///
    /// # Errors
    ///
    /// [`Self::Error`] when the provider could not be asked or did not
    /// answer usefully.
    fn introspect(
        &self,
        token: &str,
    ) -> impl std::future::Future<Output = Result<Introspection, Self::Error>> + Send;
}

/// The whole of `docs/wsgw.md` §3's numbered list, in order: the header,
/// the provider, then the six claim checks.
///
/// The [`Introspection`] comes back with the [`Decision`] so the caller
/// can mint from it (module docs); it is `None` whenever nothing was
/// introspected, and the `String` is the provider's failure for the log
/// and for nowhere else.
pub async fn check<I: Introspect + ?Sized>(
    policy: &Policy,
    idp: &I,
    header: Option<&str>,
) -> (Decision, Option<Introspection>, Option<String>) {
    // 1. A header with a token worth sending.
    let token = match auth::bearer(header) {
        Ok(token) => token,
        Err(decision) => return (decision, None, None),
    };
    // 2. An answer at all. Not a refusal of the caller: a 502, and a
    //    page for whoever runs the provider.
    match idp.introspect(token).await {
        Err(why) => (Decision::IdpUnreachable, None, Some(why.to_string())),
        // 3..8.
        Ok(answer) => {
            let decision = auth::decide(policy, &answer);
            (decision, Some(answer), None)
        }
    }
}

/// The CA certificates in the PEM file at `path`, for [`ENV_AUTH_CA`].
///
/// # Errors
///
/// A sentence naming the variable and the file when it cannot be read, is
/// not PEM, or holds no certificate: a CA file that silently trusted
/// nothing would refuse every operator with an error about TLS.
pub fn issuer_roots(path: &Path) -> Result<Vec<reqwest::Certificate>, String> {
    let pem = std::fs::read(path).map_err(|e| format!("{ENV_AUTH_CA} {}: {e}", path.display()))?;
    let roots = reqwest::Certificate::from_pem_bundle(&pem)
        .map_err(|e| format!("{ENV_AUTH_CA} {}: {}", path.display(), e.without_url()))?;
    if roots.is_empty() {
        return Err(format!(
            "{ENV_AUTH_CA} {}: no PEM certificate in it",
            path.display()
        ));
    }
    Ok(roots)
}

/// RFC 7662 against a Keycloak realm, over `reqwest`'s async client.
pub struct Keycloak {
    client: reqwest::Client,
    url: String,
    id: String,
    secret: Secret,
}

impl Keycloak {
    /// An introspection client for `issuer`, trusting only the CA
    /// certificates in `ca` when it is given ([`ENV_AUTH_CA`]) and the
    /// system's otherwise.
    ///
    /// # Errors
    ///
    /// When `ca` cannot be read or holds no certificate ([`issuer_roots`]),
    /// or the HTTP client cannot be built (no usable TLS backend, no
    /// resolver). The client's message is `reqwest`'s own with its URL
    /// removed — the same precaution `mwctl` takes, because a URL can carry
    /// a query string.
    pub fn new(
        issuer: &str,
        id: String,
        secret: Secret,
        ca: Option<&Path>,
    ) -> Result<Keycloak, String> {
        let mut builder = reqwest::Client::builder().timeout(INTROSPECT_TIMEOUT);
        if let Some(path) = ca {
            builder = builder.tls_certs_only(issuer_roots(path)?);
        }
        let client = builder
            .build()
            .map_err(|e| format!("{}", e.without_url()))?;
        Ok(Keycloak {
            client,
            url: format!("{}{INTROSPECT_PATH}", issuer.trim_end_matches('/')),
            id,
            secret,
        })
    }

    /// The endpoint introspection posts to, for the startup log.
    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }
}

impl Introspect for Keycloak {
    type Error = String;

    async fn introspect(&self, token: &str) -> Result<Introspection, String> {
        // HTTP Basic with the resource server's credentials, and the
        // token in a form body: RFC 7662 §2.1, which is not JSON and is
        // not negotiable.
        let answer = self
            .client
            .post(&self.url)
            .basic_auth(&self.id, Some(self.secret.expose()))
            .form(&[("token", token)])
            .send()
            .await
            // `without_url`: a reqwest error prints the URL it was for,
            // and the error from here goes in a log line.
            .map_err(|e| format!("{}", e.without_url()))?;
        let status = answer.status();
        if !status.is_success() {
            // The status and nothing else. A body from a provider that
            // refused the *introspecting client* can quote the request.
            return Err(format!("the provider answered HTTP {}", status.as_u16()));
        }
        answer
            .json::<Introspection>()
            .await
            .map_err(|e| format!("{}", e.without_url()))
    }
}

/// Starts one connection's mesh subscriptions and feeds `sink` until the
/// session ends.
///
/// A callback rather than a method on [`NodeLink`], for two reasons: the
/// state machine has no business knowing what a `ZenohSubscriber` is, and
/// `/healthz`, `/metrics` and every `POST /api/session` refusal must be
/// servable with no mesh at all — which is how they get a test here.
/// `None` is a deployment with an empty `MW_WSGW_ALLOW_TELEMETRY`, which
/// is the default (`docs/wsgw.md` §5).
pub type Subscriptions = Arc<dyn Fn(Telemetry) + Send + Sync>;

/// Everything every route shares.
pub struct Shared<I, N> {
    /// The issuer, clients, audience and operators.
    pub policy: Policy,
    /// What a page may ask for.
    pub allow: KeyAllow,
    /// The counters `/metrics` serves.
    pub metrics: Arc<Metrics>,
    /// The bounds every connection is held to.
    pub limits: Limits,
    /// The one clock in the process: a ticket's `session_deadline` is a
    /// reading of it, so every connection must share the origin.
    pub clock: Monotonic,
    /// The node this endpoint serves.
    pub node: String,
    /// The mesh, as the one thing a session needs of it.
    pub mesh: Arc<N>,
    /// The identity provider.
    pub idp: Arc<I>,
    /// This connection's telemetry pump, if telemetry is configured.
    pub subscriptions: Option<Subscriptions>,
    /// Whether the mesh session is open, for `/healthz`. An atomic
    /// because the thing that knows is the task that opened it.
    pub mesh_open: Arc<AtomicBool>,
    tickets: Mutex<Tickets>,
    next_conn: AtomicU64,
}

impl<I, N> Shared<I, N> {
    /// Shared state with an empty ticket store.
    #[must_use]
    pub fn new(
        config: &Config,
        metrics: Arc<Metrics>,
        clock: Monotonic,
        mesh: Arc<N>,
        idp: Arc<I>,
        subscriptions: Option<Subscriptions>,
    ) -> Shared<I, N> {
        Shared {
            policy: config.policy.clone(),
            allow: config.allow.clone(),
            metrics,
            limits: Limits::new(),
            clock,
            node: config.node.clone(),
            mesh,
            idp,
            subscriptions,
            mesh_open: Arc::new(AtomicBool::new(false)),
            tickets: Mutex::new(Tickets::new()),
            next_conn: AtomicU64::new(1),
        }
    }

    /// The next per-connection id. Monotonic within the process, which is
    /// all a log line needs of it.
    fn next_conn(&self) -> u64 {
        self.next_conn.fetch_add(1, Ordering::Relaxed)
    }
}

/// `{"node":"<16 hex>"}`, the whole of a `POST /api/session` body.
#[derive(Debug, Deserialize)]
struct SessionRequest {
    node: String,
}

/// `?ticket=<64 hex>`, the whole of an upgrade's query.
///
/// The member is optional so that the extractor itself cannot fail: a
/// missing `ticket` is this crate's refusal, with this crate's label,
/// rather than `axum`'s own 400 about a deserialisation error.
#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct WsQuery {
    // `serde(default)`, because serde treats an `Option` field as
    // required unless told otherwise: without it, `GET /ws` with no query
    // at all would be `axum`'s deserialisation rejection instead of this
    // crate's `malformed`.
    ticket: Option<String>,
}

/// A JSON body with a `Content-Type`, which is every answer this file
/// gives except `/metrics`.
fn json(status: StatusCode, body: &serde_json::Value) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "application/json")],
        body.to_string(),
    )
        .into_response()
}

/// A refusal the page can act on: `error` is the label
/// (`web/src/mesh/wsgw.ts` reads exactly that member), `message` is one
/// sentence for a human. Neither quotes a token.
fn refusal(status: u16, label: &str, message: &str) -> Response {
    json(
        StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        &serde_json::json!({ "error": label, "message": message }),
    )
}

/// `POST /api/session`: the bearer check, then a one-time ticket.
async fn session_route<I: Introspect, N: NodeLink>(
    State(app): State<Arc<Shared<I, N>>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let header = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok());
    let (decision, answer, why) = check(&app.policy, app.idp.as_ref(), header).await;
    app.metrics.auth(decision);
    if decision != Decision::Ok {
        app.metrics.connection(false);
        let mut fields = vec![
            ("decision", decision.as_str().into()),
            ("status", decision.http_status().into()),
        ];
        // The provider's failure, which is this gateway's problem and not
        // the caller's; it never holds the token (`Keycloak::introspect`).
        if let Some(why) = &why {
            fields.push(("error", why.as_str().into()));
        }
        // The subject, where there is one to name: an operator reading
        // `not-an-operator` in a log needs to know whose address it was.
        if let Some(email) = answer.as_ref().and_then(|a| a.email.as_deref()) {
            fields.push(("subject", email.into()));
        }
        log("auth-refused", &fields);
        return refusal(
            decision.http_status(),
            decision.as_str(),
            "the gateway did not accept this request; the error member says which check refused it",
        );
    }
    // Only now is the body looked at. A caller who is not an operator
    // does not get to make this endpoint parse anything.
    let Ok(request) = serde_json::from_slice::<SessionRequest>(&body) else {
        return refusal(
            400,
            "bad-request",
            "the body is {\"node\":\"<16 lowercase hex digits>\"}",
        );
    };
    // Validated before minting, so a ticket is never bound to a string
    // that could not address a node anyway.
    if let Err(e) = parse_node(&request.node) {
        return refusal(400, "bad-node", &e);
    }
    if request.node != app.node {
        return refusal(
            404,
            "wrong-node",
            "this endpoint serves one node, and it is not the one asked for",
        );
    }
    // The subject: `decide` has already refused an address that is not a
    // verified operator, so this is present. Spelled rather than
    // unwrapped because a panic in an authorisation boundary is worse
    // than a refusal.
    let answer = answer.unwrap_or_default();
    let Some(subject) = answer.email.clone() else {
        return refusal(403, Decision::NotAnOperator.as_str(), "no verified address");
    };
    let now = Duration::from_millis(app.clock.now_ms());
    let deadline = now.saturating_add(session_budget(answer.exp));
    let minted = {
        let mut tickets = match app.tickets.lock() {
            Ok(t) => t,
            // A poisoned lock means another request panicked while
            // holding it. Refusing is the only safe answer; the store's
            // contents can no longer be reasoned about.
            Err(_) => {
                return refusal(
                    503,
                    "tickets-unavailable",
                    "the ticket store is unavailable; retry",
                );
            }
        };
        tickets.mint(&subject, &request.node, now, deadline)
    };
    match minted {
        Ok(value) => {
            app.metrics.connection(true);
            log(
                "ticket-minted",
                &[
                    ("decision", Decision::Ok.as_str().into()),
                    ("subject", subject.as_str().into()),
                    ("node", request.node.as_str().into()),
                    ("expires_in", ticket::TTL.as_secs().into()),
                    (
                        "session_seconds",
                        deadline.saturating_sub(now).as_secs().into(),
                    ),
                ],
            );
            json(
                StatusCode::OK,
                &serde_json::json!({
                    "ticket": value,
                    "expires_in": ticket::TTL.as_secs(),
                    "node": request.node,
                }),
            )
        }
        Err(e) => {
            log(
                "ticket-refused",
                &[
                    ("subject", subject.as_str().into()),
                    ("node", request.node.as_str().into()),
                    ("error", format!("{e:?}").into()),
                ],
            );
            // 503 and not 403: nothing is wrong with the caller's right
            // to a ticket, there is no room for one (or no randomness).
            // A page that read this as a refusal of the operator would
            // send them to reset a password over a full store.
            refusal(
                503,
                "no-ticket",
                "no ticket could be minted now; one page needs one at a time, so retry",
            )
        }
    }
}

/// How long a session may last: the token's own expiry or
/// [`Limits::SESSION`], whichever is sooner.
///
/// A longer one is clamped and never trusted — twice, in fact, because
/// [`Tickets::mint`] clamps again to [`ticket::MAX_SESSION`]. A token
/// with no `exp` gets the full 15 minutes: the provider has said the
/// token is active and said nothing about when it stops being, and
/// inventing a shorter life for it would be inventing a claim.
///
/// `exp` is Unix seconds and the session's clock is monotonic, so the
/// conversion goes through the wall clock once, here, and the result is a
/// *budget* rather than an instant. A wall clock that steps afterwards
/// therefore cannot extend or shorten a session that is already running.
fn session_budget(exp: Option<u64>) -> Duration {
    let Some(exp) = exp else {
        return Limits::SESSION;
    };
    let unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    Duration::from_secs(exp.saturating_sub(unix)).min(Limits::SESSION)
}

/// `GET /ws?ticket=…`: redeem, upgrade, run a [`Session`].
async fn ws_route<I: Introspect, N: NodeLink>(
    State(app): State<Arc<Shared<I, N>>>,
    Query(query): Query<WsQuery>,
    upgrade: WebSocketUpgrade,
) -> Response {
    let Some(value) = query.ticket else {
        app.metrics.connection(false);
        return refusal(
            400,
            Reject::Malformed.as_str(),
            "the upgrade needs ?ticket=<64 lowercase hex digits>",
        );
    };
    let now = Duration::from_millis(app.clock.now_ms());
    let redeemed = {
        let mut tickets = match app.tickets.lock() {
            Ok(t) => t,
            Err(_) => {
                return refusal(
                    503,
                    "tickets-unavailable",
                    "the ticket store is unavailable; retry",
                );
            }
        };
        tickets.redeem(&value, &app.node, now)
    };
    let grant = match redeemed {
        Ok(grant) => grant,
        Err(reject) => {
            app.metrics.connection(false);
            log("ticket-rejected", &[("decision", reject.as_str().into())]);
            // 401 and not 403: a ticket is a credential with a 30-second
            // life, and every way of failing to present a live one is
            // fixed by buying another. 403 would tell the page to stop
            // trying, which is wrong for all four.
            return refusal(
                401,
                reject.as_str(),
                "that ticket cannot be redeemed; buy another from /api/session",
            );
        }
    };
    let id = app.next_conn();
    log(
        "upgrade",
        &[
            ("conn", id.into()),
            ("subject", grant.subject.as_str().into()),
            ("node", grant.node.as_str().into()),
        ],
    );
    // The protocol is binary frames and one text envelope; nothing here
    // benefits from `permessage-deflate`, and a COBS run does not
    // compress. `axum`'s default (no extensions) is what is wanted.
    upgrade.on_upgrade(move |socket| async move {
        serve_session(app, socket, grant, id).await;
    })
}

/// One upgraded socket: the telemetry pump, the state machine, and the
/// close frame.
async fn serve_session<I: Introspect, N: NodeLink>(
    app: Arc<Shared<I, N>>,
    socket: WebSocket,
    grant: Grant,
    id: u64,
) {
    let (sink, telemetry) = session::telemetry_channel(&app.limits, Arc::clone(&app.metrics));
    match &app.subscriptions {
        Some(start) => start(sink),
        // No telemetry configured: the sink is dropped, so the session's
        // telemetry branch retires on its first poll rather than waiting
        // on a channel nobody will ever write to.
        None => drop(sink),
    }
    let session = Session::new(
        WsSocket { ws: socket },
        app.clock,
        Arc::clone(&app.mesh),
        &grant,
        &app.allow,
        Arc::clone(&app.metrics),
        app.limits,
        telemetry,
        id,
    );
    let (mut socket, ended) = session.run().await;
    // The close frame carries the reason, because the page's own error
    // message is built from it (`web/src/mesh/wsgw.ts`'s `onClose`), and
    // "1006, no reason" is the one close a page cannot explain to
    // anybody.
    let _ = socket
        .ws
        .send(Message::Close(Some(CloseFrame {
            code: ended.close_code(),
            reason: ended.as_str().to_owned().into(),
        })))
        .await;
}

/// `axum`'s WebSocket as the state machine's [`session::Socket`].
///
/// `Ping` and `Pong` are swallowed here: `axum` answers a ping itself,
/// and a session has nothing to decide about one — passing them up would
/// put a frame kind in [`Incoming`] that every caller would have to
/// ignore. They do **not** touch the idle clock, which is deliberate: a
/// browser's automatic pong is not a page that is still using the socket,
/// and counting it would make the idle timeout unreachable.
struct WsSocket {
    ws: WebSocket,
}

impl session::Socket for WsSocket {
    type Error = axum::Error;

    async fn recv(&mut self) -> Result<Incoming, axum::Error> {
        loop {
            // Cancel-safe: `WebSocket::recv` is `StreamExt::next`, so a
            // dropped future has taken nothing off the stream.
            match self.ws.recv().await {
                None | Some(Ok(Message::Close(_))) => return Ok(Incoming::Closed),
                Some(Ok(Message::Text(text))) => {
                    return Ok(Incoming::Text(text.as_str().to_owned()));
                }
                Some(Ok(Message::Binary(bytes))) => return Ok(Incoming::Binary(bytes.to_vec())),
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                Some(Err(e)) => return Err(e),
            }
        }
    }

    async fn send_text(&mut self, text: String) -> Result<(), axum::Error> {
        self.ws.send(Message::Text(text.into())).await
    }

    async fn send_binary(&mut self, bytes: Vec<u8>) -> Result<(), axum::Error> {
        self.ws.send(Message::Binary(bytes.into())).await
    }
}

/// `GET /healthz`: liveness, and whether the mesh session is open.
///
/// Always `200`. This is a *liveness* probe: a 503 while the router is
/// briefly unreachable would have an orchestrator restart a process that
/// is working perfectly well and would reconnect on its own. What the
/// mesh is doing is in the body, for a readiness probe or a human to
/// read.
async fn health_route<I: Introspect, N: NodeLink>(
    State(app): State<Arc<Shared<I, N>>>,
) -> Response {
    json(
        StatusCode::OK,
        &serde_json::json!({
            "ok": true,
            "mesh": app.mesh_open.load(Ordering::Relaxed),
            "node": app.node,
            "sessions_open": app.metrics.sessions_open(),
        }),
    )
}

/// `GET /metrics`: the Prometheus text exposition.
async fn metrics_route<I: Introspect, N: NodeLink>(
    State(app): State<Arc<Shared<I, N>>>,
) -> Response {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, METRICS_CONTENT_TYPE)],
        app.metrics.to_string(),
    )
        .into_response()
}

/// The four routes over `app`.
///
/// `POST /api/session` carries its own body limit
/// ([`MAX_SESSION_BODY`]); the other three take no body at all.
pub fn router<I: Introspect, N: NodeLink>(app: Arc<Shared<I, N>>) -> Router {
    Router::new()
        .route(
            SESSION_PATH,
            post(session_route::<I, N>).layer(DefaultBodyLimit::max(MAX_SESSION_BODY)),
        )
        .route(WS_PATH, get(ws_route::<I, N>))
        .route(HEALTH_PATH, get(health_route::<I, N>))
        .route(METRICS_PATH, get(metrics_route::<I, N>))
        .with_state(app)
}

/// Serves `app` on `listener` until `shutdown` resolves.
///
/// Every accepted socket gets `TCP_NODELAY`. It was measured and it is
/// not a micro-optimisation: the WebSocket hop is 0.049 ms in a hot loop
/// with it (`docs/wsgw.md` §7), and without it Nagle holds a 500-byte
/// loader chunk's response waiting for an ACK that the next request is
/// waiting for — which is exactly the request/response-over-one-socket
/// shape Nagle interacts worst with.
///
/// # Errors
///
/// Whatever `axum::serve` reported.
pub async fn serve<I: Introspect, N: NodeLink>(
    listener: tokio::net::TcpListener,
    app: Arc<Shared<I, N>>,
    shutdown: impl std::future::Future<Output = ()> + Send + 'static,
) -> Result<(), String> {
    use axum::serve::ListenerExt;
    let listener = listener.tap_io(|stream| {
        if let Err(e) = stream.set_nodelay(true) {
            // Not fatal: a connection with Nagle on still works, it is
            // just slower. Saying so beats failing the accept.
            log("nodelay-failed", &[("error", e.to_string().into())]);
        }
    });
    axum::serve(listener, router(app))
        .with_graceful_shutdown(shutdown)
        .await
        .map_err(|e| e.to_string())
}

/// The address `listener` is bound to, for the startup log.
///
/// # Errors
///
/// Whatever the socket reported.
pub fn bound(listener: &tokio::net::TcpListener) -> Result<SocketAddr, String> {
    listener.local_addr().map_err(|e| e.to_string())
}

/// A session that ended, as the caller sees it. Exposed so that a
/// `main` can log it without reaching into [`crate::session`].
#[must_use]
pub fn ended_label(ended: &Ended) -> &str {
    ended.as_str()
}

/// One telemetry prefix as a [`Key`].
///
/// # Errors
///
/// A sentence naming the entry. [`KeyAllow`] has already validated every
/// prefix it holds, so this cannot fail for a list that came from
/// [`Config::from_env`]; it is spelled rather than unwrapped because the
/// list is also constructible by hand.
pub fn telemetry_key(prefix: &str) -> Result<Key<'_>, String> {
    Key::new(prefix).map_err(|e| format!("{prefix:?} is not a key prefix ({e:?})"))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;
    use crate::auth::Aud;
    use middleware::transport::HandlerError;
    use std::sync::atomic::AtomicUsize;

    const ISSUER: &str = "http://127.0.0.1:18080/realms/fleet";
    const NODE: &str = "310441d265f82484";
    const WHO: &str = "op@example.test";
    const TOKEN: &str = "eyJhbGciOiJSUzI1NiJ9.a-long-enough-token";

    fn env_pairs() -> Vec<(&'static str, &'static str)> {
        vec![
            (auth::ENV_ISSUER, ISSUER),
            (auth::ENV_CLIENTS, "mw-web"),
            (auth::ENV_AUDIENCE, "mw-wsgw"),
            (auth::ENV_ALLOW, WHO),
            (ENV_INTROSPECT_CLIENT, "mw-wsgw:s3cr3t"),
            (ENV_NODE, NODE),
            (ENV_ROUTER, "tls/127.0.0.1:7447"),
            (ENV_TLS_DIR, "/var/lib/mw-wsgw/tls"),
        ]
    }

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> + use<> {
        let owned: Vec<(String, String)> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |name| {
            owned
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.clone())
        }
    }

    fn config() -> Config {
        Config::from_env(env(&env_pairs())).expect("configured")
    }

    /// A provider that answers whatever it was built with.
    struct FakeIdp {
        answer: Option<Introspection>,
        calls: AtomicUsize,
    }

    impl FakeIdp {
        fn new(answer: Option<Introspection>) -> Arc<FakeIdp> {
            Arc::new(FakeIdp {
                answer,
                calls: AtomicUsize::new(0),
            })
        }
    }

    impl Introspect for FakeIdp {
        type Error = String;

        async fn introspect(&self, token: &str) -> Result<Introspection, String> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            assert_eq!(token, TOKEN, "the token is passed through unchanged");
            self.answer
                .clone()
                .ok_or_else(|| "connection refused".to_owned())
        }
    }

    /// An answer that passes every check.
    fn good() -> Introspection {
        Introspection {
            active: true,
            iss: Some(ISSUER.to_owned()),
            client_id: Some("mw-web".to_owned()),
            azp: None,
            aud: Some(Aud::One("mw-wsgw".to_owned())),
            email: Some(WHO.to_owned()),
            email_verified: true,
            // 15 minutes from now, so the budget is the token's and not
            // the cap's.
            exp: Some(unix_now() + 900),
            scope: Some("openid email".to_owned()),
        }
    }

    fn unix_now() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
    }

    /// A node that answers `sys/info` with a real `DeviceInfo` and
    /// nothing else. Enough for the one test that completes an upgrade:
    /// the handshake asks for the node's ABI, and everything else here
    /// stops at or before the upgrade.
    struct FakeNode;

    impl NodeLink for FakeNode {
        type PublishError = String;

        async fn request(&self, key: Key<'_>, _body: &[u8]) -> Result<Vec<u8>, HandlerError> {
            if key != middleware::loader::keys::INFO {
                return Err(HandlerError::Unavailable);
            }
            let info = middleware::loader::DeviceInfo {
                abi_version: middleware::wasm_abi::ABI_VERSION,
                capacity: 258_048,
                status: middleware::loader::PayloadStatus::Stopped,
                chip: "posix",
                firmware: "test",
                node: None,
                caps: middleware::loader::Caps::NONE,
            };
            let mut out = vec![0u8; 128];
            let n = info.encode(&mut out).expect("encodes");
            out.truncate(n);
            Ok(out)
        }

        async fn publish(&self, _key: Key<'_>, _payload: &[u8]) -> Result<(), String> {
            Err("no publisher in this rig".to_owned())
        }
    }

    struct Rig {
        base: String,
        client: reqwest::Client,
        app: Arc<Shared<FakeIdp, FakeNode>>,
        idp: Arc<FakeIdp>,
    }

    /// Serves the real router on loopback, with a fake provider and no
    /// mesh. A loopback listener rather than `tower`'s `oneshot`: `tower`
    /// is not a dependency of this crate, and this way the accept path
    /// (and its `TCP_NODELAY`) is the one under test.
    async fn up(answer: Option<Introspection>) -> Rig {
        let config = config();
        let idp = FakeIdp::new(answer);
        let metrics = Arc::new(Metrics::new(config.allow.keys().map(str::to_owned)));
        let app = Arc::new(Shared::new(
            &config,
            metrics,
            Monotonic::new(),
            Arc::new(FakeNode),
            Arc::clone(&idp),
            None,
        ));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bound");
        let addr = bound(&listener).expect("an address");
        let serving = Arc::clone(&app);
        tokio::spawn(async move {
            let _ = serve(listener, serving, std::future::pending::<()>()).await;
        });
        Rig {
            base: format!("http://{addr}"),
            client: reqwest::Client::builder()
                .timeout(Duration::from_secs(5))
                .build()
                .expect("a client"),
            app,
            idp,
        }
    }

    impl Rig {
        async fn get(&self, path: &str) -> (u16, String) {
            let r = self
                .client
                .get(format!("{}{path}", self.base))
                .send()
                .await
                .expect("answered");
            let status = r.status().as_u16();
            (status, r.text().await.expect("a body"))
        }

        async fn get_header(&self, path: &str, name: &str) -> String {
            let r = self
                .client
                .get(format!("{}{path}", self.base))
                .send()
                .await
                .expect("answered");
            r.headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .to_owned()
        }

        /// `POST /api/session` with an optional bearer and a raw body.
        async fn post_session(&self, bearer: Option<&str>, body: &str) -> (u16, serde_json::Value) {
            let mut request = self
                .client
                .post(format!("{}{SESSION_PATH}", self.base))
                .header(header::CONTENT_TYPE, "application/json")
                .body(body.to_owned());
            if let Some(bearer) = bearer {
                request = request.header(header::AUTHORIZATION, format!("Bearer {bearer}"));
            }
            let r = request.send().await.expect("answered");
            let status = r.status().as_u16();
            let text = r.text().await.expect("a body");
            let doc = serde_json::from_str(&text).unwrap_or(serde_json::Value::Null);
            (status, doc)
        }

        /// Redeems `ticket`, upgrades, sends `hello` and returns the
        /// `ready` envelope.
        ///
        /// A real client handshake (`tokio-tungstenite`), because
        /// `WebSocketUpgrade` is an *extractor*: a plain `GET` without
        /// the RFC 6455 headers is refused by `axum` before this crate's
        /// handler runs at all, so the accepted path cannot be reached
        /// any other way.
        ///
        /// # Errors
        ///
        /// What the upgrade or the handshake said.
        async fn open(&self, ticket: &str) -> Result<String, String> {
            use futures_util::{SinkExt, StreamExt};
            let url = format!(
                "ws://{}{WS_PATH}?ticket={ticket}",
                self.base.trim_start_matches("http://")
            );
            let (mut socket, response) = tokio_tungstenite::connect_async(&url)
                .await
                .map_err(|e| format!("{url}: {e}"))?;
            assert_eq!(response.status().as_u16(), 101, "the upgrade happened");
            socket
                .send(tokio_tungstenite::tungstenite::Message::Text(format!(
                    r#"{{"v":1,"hello":{{"node":"{NODE}"}}}}"#
                )))
                .await
                .map_err(|e| e.to_string())?;
            let message = socket
                .next()
                .await
                .ok_or_else(|| "the gateway said nothing".to_owned())?
                .map_err(|e| e.to_string())?;
            let text = match message {
                tokio_tungstenite::tungstenite::Message::Text(text) => text.to_string(),
                other => return Err(format!("not an envelope: {other:?}")),
            };
            let _ = socket.close(None).await;
            Ok(text)
        }

        /// Attempts an upgrade with `query` and returns the status and
        /// body the gateway refused it with.
        ///
        /// # Panics
        ///
        /// When the upgrade was *accepted*, or failed for a reason that
        /// is not an HTTP answer.
        async fn refused(&self, query: &str) -> (u16, serde_json::Value) {
            let url = format!(
                "ws://{}{WS_PATH}{query}",
                self.base.trim_start_matches("http://")
            );
            match tokio_tungstenite::connect_async(&url).await {
                Ok(_) => panic!("{url} was accepted"),
                Err(tokio_tungstenite::tungstenite::Error::Http(response)) => {
                    let status = response.status().as_u16();
                    let body = response.body().clone().unwrap_or_default();
                    let doc = serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null);
                    (status, doc)
                }
                Err(e) => panic!("{url}: {e}"),
            }
        }

        async fn get_ws(&self, query: &str) -> (u16, serde_json::Value) {
            let r = self
                .client
                .get(format!("{}{WS_PATH}{query}", self.base))
                .send()
                .await
                .expect("answered");
            let status = r.status().as_u16();
            let text = r.text().await.expect("a body");
            let doc = serde_json::from_str(&text).unwrap_or(serde_json::Value::Null);
            (status, doc)
        }
    }

    // ---------------------------------------------------------------
    // Configuration.
    // ---------------------------------------------------------------

    #[test]
    fn the_configuration_is_the_table_in_the_document_and_nothing_else() {
        let c = config();
        assert_eq!(c.listen, DEFAULT_LISTEN, "loopback by default");
        assert_eq!(c.policy.issuer, ISSUER);
        assert_eq!(c.policy.clients, ["mw-web"]);
        assert_eq!(c.policy.audience, "mw-wsgw");
        assert_eq!(c.policy.allow, [WHO]);
        assert_eq!(c.introspect_id, "mw-wsgw");
        assert_eq!(c.introspect_secret.expose(), "s3cr3t");
        assert_eq!(c.node, NODE);
        assert_eq!(c.node_id, mwctl::zlink::parse_node(NODE).expect("a node"));
        assert_eq!(c.router, "tls/127.0.0.1:7447");
        assert_eq!(c.tls_dir, PathBuf::from("/var/lib/mw-wsgw/tls"));
        // Unset `MW_WSGW_ALLOW_KEYS` is the default set, and unset
        // telemetry is none of it (docs/wsgw.md §3 and §5).
        assert_eq!(c.allow, KeyAllow::default());
        assert_eq!(c.allow.telemetry().count(), 0);
        assert_eq!(c.allow.keys().count(), 10);
        // A listen address that *is* set is used.
        let mut pairs = env_pairs();
        pairs.push((ENV_LISTEN, "0.0.0.0:9999"));
        assert_eq!(
            Config::from_env(env(&pairs)).expect("configured").listen,
            "0.0.0.0:9999"
        );
        // And the configuration holds no secret that can be printed.
        let shown = format!("{c:?}");
        assert!(shown.contains("<redacted>"), "{shown}");
        assert!(!shown.contains("s3cr3t"), "{shown}");
    }

    #[test]
    fn every_required_variable_names_itself_when_it_is_missing() {
        let all = env_pairs();
        for (name, _) in &all {
            let rest: Vec<(&str, &str)> = all.iter().copied().filter(|(n, _)| n != name).collect();
            let e = Config::from_env(env(&rest)).expect_err("refused");
            assert!(e.contains(name), "{name}: {e}");
        }
        // The two halves of the introspection client, each named -- and
        // no refusal quotes the value, whichever half it was wrong in.
        // The marker is what a real secret would be sitting in.
        for bad in [
            "KEEP-THIS-OUT",
            ":KEEP-THIS-OUT",
            "id:",
            ":",
            "KEEP-THIS-OUT:",
        ] {
            let mut pairs = all.clone();
            for pair in &mut pairs {
                if pair.0 == ENV_INTROSPECT_CLIENT {
                    pair.1 = bad;
                }
            }
            let e = Config::from_env(env(&pairs)).expect_err("refused");
            assert!(e.contains(ENV_INTROSPECT_CLIENT), "{bad}: {e}");
            assert!(!e.contains("KEEP-THIS-OUT"), "{bad}: {e}");
        }
        // A node that is not one.
        for bad in [
            "310441D265F82484",
            "310441d265f8248",
            "310441d265f8248g",
            "nonsense",
        ] {
            let mut pairs = all.clone();
            for pair in &mut pairs {
                if pair.0 == ENV_NODE {
                    pair.1 = bad;
                }
            }
            let e = Config::from_env(env(&pairs)).expect_err("refused");
            assert!(e.contains("16 lowercase hex"), "{bad}: {e}");
        }
    }

    #[test]
    fn an_allowlist_that_is_set_but_empty_allows_nothing_rather_than_the_default() {
        // docs/wsgw.md §3: unset takes the default set; set-but-empty
        // allows none, because `KeyAllow` never substitutes a default for
        // an empty list. This is the assertion that pins the difference.
        let mut pairs = env_pairs();
        pairs.push((ENV_ALLOW_KEYS, ""));
        let c = Config::from_env(env(&pairs)).expect("configured");
        assert_eq!(c.allow.keys().count(), 0);
        assert_eq!(
            c.allow.request(middleware::loader::keys::INFO),
            Err(policy::Refusal::NotListed)
        );

        // A list that is set is exactly that list, and telemetry comes
        // with it.
        let mut pairs = env_pairs();
        pairs.push((ENV_ALLOW_KEYS, "sys/info, sys/manifest"));
        pairs.push((ENV_ALLOW_TELEMETRY, "app/telemetry/**"));
        let c = Config::from_env(env(&pairs)).expect("configured");
        assert_eq!(
            c.allow.keys().collect::<Vec<_>>(),
            ["sys/info", "sys/manifest"]
        );
        assert_eq!(c.allow.telemetry().collect::<Vec<_>>(), ["app/telemetry"]);
        // A key the classification refuses cannot be listed at all.
        let mut pairs = env_pairs();
        pairs.push((ENV_ALLOW_KEYS, "sys/trust/claim"));
        let e = Config::from_env(env(&pairs)).expect_err("refused");
        assert!(e.contains("never forwards"), "{e}");
    }

    #[test]
    fn the_default_key_spec_is_the_two_lists_policy_defines() {
        // Built from the module rather than written out, so the default
        // cannot drift from `KeyAllow::default`.
        let spec = default_keys();
        assert_eq!(
            KeyAllow::parse(&spec, "").expect("parses"),
            KeyAllow::default()
        );
        assert_eq!(spec.split(',').count(), 10);
        for key in policy::DEPLOY.iter().chain(policy::READ.iter()) {
            assert!(spec.contains(key.as_str()), "{}", key.as_str());
        }
    }

    #[test]
    fn a_session_budget_is_the_token_s_expiry_or_the_cap_whichever_is_sooner() {
        let now = unix_now();
        // A token with ten minutes left gets ten minutes.
        let ten = session_budget(Some(now + 600));
        assert!(
            ten <= Duration::from_secs(600) && ten >= Duration::from_secs(595),
            "{ten:?}"
        );
        // A token with a year left is clamped to the cap, never trusted.
        assert_eq!(session_budget(Some(now + 31_536_000)), Limits::SESSION);
        // An already-expired token buys nothing. (`active` is the
        // provider's verdict and has already said yes, so this is a clock
        // skew rather than a dead token -- and zero is the safe reading
        // of it.)
        assert_eq!(session_budget(Some(0)), Duration::ZERO);
        // No `exp` is the cap: the provider said nothing, so nothing is
        // invented.
        assert_eq!(session_budget(None), Limits::SESSION);
        assert_eq!(Limits::SESSION, Duration::from_secs(900));
    }

    #[test]
    fn a_node_id_is_sixteen_lowercase_hex_digits_here_too() {
        assert_eq!(
            parse_node(NODE),
            Ok(mwctl::zlink::parse_node(NODE).expect("a node"))
        );
        for bad in ["310441D265F82484", "310441d265f8248", "", "0x1", "nonsense"] {
            assert!(parse_node(bad).is_err(), "{bad}");
        }
        // Pinned against the function that actually addresses a query, so
        // a change in what it accepts shows up here.
        assert!(mwctl::zlink::parse_node("310441D265F82484").is_some());
        assert!(
            parse_node("310441D265F82484").is_err(),
            "the case rule is ours"
        );
    }

    // ---------------------------------------------------------------
    // The check, over the async seam.
    // ---------------------------------------------------------------

    #[tokio::test]
    async fn the_async_check_is_the_same_eight_refusals_in_the_same_order() {
        let policy = config().policy;
        let header = format!("Bearer {TOKEN}");
        // 1. No header: the provider is not even asked.
        let idp = FakeIdp::new(Some(good()));
        let (decision, answer, why) = check(&policy, idp.as_ref(), None).await;
        assert_eq!((decision, answer, why), (Decision::NoToken, None, None));
        assert_eq!(idp.calls.load(Ordering::Relaxed), 0);
        // 2. The provider did not answer: a 502, with its reason for the
        //    log and no decision about the caller.
        let idp = FakeIdp::new(None);
        let (decision, answer, why) = check(&policy, idp.as_ref(), Some(&header)).await;
        assert_eq!(decision, Decision::IdpUnreachable);
        assert_eq!(decision.http_status(), 502);
        assert_eq!(answer, None);
        assert_eq!(why.as_deref(), Some("connection refused"));
        // 3..8, each by spoiling one member -- the same table
        // `auth::decide` is held to, run through the async seam.
        type Spoil = fn(&mut Introspection);
        let spoilt: [(Spoil, Decision); 6] = [
            (|i| i.active = false, Decision::Inactive),
            (
                |i| i.iss = Some("https://evil.example/realms/fleet".to_owned()),
                Decision::WrongIssuer,
            ),
            (
                |i| i.client_id = Some("other".to_owned()),
                Decision::WrongClient,
            ),
            (
                |i| i.aud = Some(Aud::One("mw-updates".to_owned())),
                Decision::WrongAudience,
            ),
            (|i| i.email_verified = false, Decision::EmailUnverified),
            (
                |i| i.email = Some("stranger@example.test".to_owned()),
                Decision::NotAnOperator,
            ),
        ];
        for (spoil, want) in spoilt {
            let mut answer = good();
            spoil(&mut answer);
            let idp = FakeIdp::new(Some(answer));
            let (decision, got, _) = check(&policy, idp.as_ref(), Some(&header)).await;
            assert_eq!(decision, want);
            // The answer comes back so a refusal can name the subject.
            assert!(got.is_some(), "{want}");
        }
        // And a good one passes, with the two members a mint needs.
        let idp = FakeIdp::new(Some(good()));
        let (decision, answer, why) = check(&policy, idp.as_ref(), Some(&header)).await;
        assert_eq!(decision, Decision::Ok);
        assert_eq!(why, None);
        let answer = answer.expect("the answer");
        assert_eq!(answer.email.as_deref(), Some(WHO));
        assert!(answer.exp.is_some());
    }

    // ---------------------------------------------------------------
    // The routes.
    // ---------------------------------------------------------------

    #[tokio::test]
    async fn healthz_reports_liveness_and_whether_the_mesh_is_open() {
        let rig = up(Some(good())).await;
        let (status, body) = rig.get(HEALTH_PATH).await;
        assert_eq!(status, 200);
        let doc: serde_json::Value = serde_json::from_str(&body).expect("JSON");
        assert_eq!(doc["ok"], true);
        assert_eq!(doc["mesh"], false, "no mesh was opened in this test");
        assert_eq!(doc["node"], NODE);
        assert_eq!(doc["sessions_open"], 0);
        // It is a liveness probe, so it stays 200 either way -- what
        // changes is the body.
        rig.app.mesh_open.store(true, Ordering::Relaxed);
        let (status, body) = rig.get(HEALTH_PATH).await;
        assert_eq!(status, 200);
        let doc: serde_json::Value = serde_json::from_str(&body).expect("JSON");
        assert_eq!(doc["mesh"], true);
    }

    #[tokio::test]
    async fn metrics_is_the_prometheus_text_with_the_version_in_its_content_type() {
        let rig = up(Some(good())).await;
        let (status, body) = rig.get(METRICS_PATH).await;
        assert_eq!(status, 200);
        assert_eq!(
            rig.get_header(METRICS_PATH, "content-type").await,
            METRICS_CONTENT_TYPE
        );
        assert_eq!(METRICS_CONTENT_TYPE, "text/plain; version=0.0.4");
        // The exposition is `Metrics`'s own, byte for byte.
        assert_eq!(body, rig.app.metrics.to_string());
        assert!(body.contains("# TYPE wsgw_sessions_open gauge\n"), "{body}");
        assert!(
            body.contains("wsgw_requests_total{key=\"sys/loader/chunk\",result=\"ok\"} 0\n"),
            "{body}"
        );
        // The configured keys are label values; a key nobody configured
        // is not.
        assert!(!body.contains("sys/trust"), "{body}");
    }

    #[tokio::test]
    async fn a_refused_bearer_gets_its_own_status_and_names_the_check_without_echoing_the_token() {
        // No header at all.
        let rig = up(Some(good())).await;
        let (status, doc) = rig
            .post_session(None, r#"{"node":"310441d265f82484"}"#)
            .await;
        assert_eq!(status, 401);
        assert_eq!(doc["error"], "no-token");
        assert_eq!(rig.idp.calls.load(Ordering::Relaxed), 0);
        assert_eq!(
            sample(&rig, "wsgw_auth_decisions_total{decision=\"no-token\"} ").await,
            1
        );
        assert_eq!(
            sample(&rig, "wsgw_connections_total{result=\"rejected\"} ").await,
            1
        );

        // A verified address that is not an operator: 403, and the log's
        // subject is the address, never the token.
        let mut answer = good();
        answer.email = Some("stranger@example.test".to_owned());
        let rig = up(Some(answer)).await;
        let (status, doc) = rig
            .post_session(Some(TOKEN), r#"{"node":"310441d265f82484"}"#)
            .await;
        assert_eq!(status, 403);
        assert_eq!(doc["error"], "not-an-operator");
        let body = doc.to_string();
        assert!(!body.contains(TOKEN), "{body}");
        assert!(!body.contains("a-long-enough-token"), "{body}");

        // The provider did not answer: 502, which is not a refusal of the
        // caller and must not be shown as one.
        let rig = up(None).await;
        let (status, doc) = rig
            .post_session(Some(TOKEN), r#"{"node":"310441d265f82484"}"#)
            .await;
        assert_eq!(status, 502);
        assert_eq!(doc["error"], "idp-unreachable");
        assert_eq!(
            sample(
                &rig,
                "wsgw_auth_decisions_total{decision=\"idp-unreachable\"} "
            )
            .await,
            1
        );
    }

    /// The value of one `/metrics` sample line, over HTTP.
    async fn sample(rig: &Rig, prefix: &str) -> u64 {
        let (_, body) = rig.get(METRICS_PATH).await;
        let line = body
            .lines()
            .find(|l| l.starts_with(prefix))
            .unwrap_or_else(|| panic!("no sample {prefix:?} in\n{body}"));
        line.rsplit(' ')
            .next()
            .and_then(|v| v.parse().ok())
            .unwrap_or_else(|| panic!("{line:?} does not end in a number"))
    }

    #[tokio::test]
    async fn an_accepted_bearer_buys_one_ticket_for_the_node_it_asked_for() {
        let rig = up(Some(good())).await;
        let (status, doc) = rig
            .post_session(Some(TOKEN), r#"{"node":"310441d265f82484"}"#)
            .await;
        assert_eq!(status, 200, "{doc}");
        assert_eq!(doc["expires_in"], 30);
        assert_eq!(doc["node"], NODE);
        let value = doc["ticket"].as_str().expect("a ticket").to_owned();
        assert_eq!(value.len(), 64);
        assert!(ticket::well_formed(&value), "{value}");
        assert_eq!(
            sample(&rig, "wsgw_connections_total{result=\"accepted\"} ").await,
            1
        );

        // It redeems, upgrades and completes the handshake -- a real
        // WebSocket client over the real accept path, which is the one
        // thing no unit test of the state machine can show.
        let ready = rig.open(&value).await.expect("the handshake");
        assert_eq!(
            ready,
            format!(
                r#"{{"v":1,"ready":{{"node":"{NODE}","abi":{},"keys":[{}],"telemetry":[{}]}}}}"#,
                middleware::wasm_abi::ABI_VERSION,
                rig.app
                    .allow
                    .keys()
                    .map(|k| format!("\"{k}\""))
                    .collect::<Vec<_>>()
                    .join(","),
                rig.app
                    .allow
                    .telemetry()
                    .map(|k| format!("\"{k}\""))
                    .collect::<Vec<_>>()
                    .join(",")
            )
        );

        // And it is single use: the same value a second time is unknown.
        let (status, doc) = rig.refused(&format!("?ticket={value}")).await;
        assert_eq!(status, 401, "a replay finds nothing: {doc}");
        assert_eq!(doc["error"], Reject::Unknown.as_str());
    }

    #[tokio::test]
    async fn a_bad_body_or_the_wrong_node_is_refused_after_the_bearer_and_before_the_mint() {
        let rig = up(Some(good())).await;
        for (body, label) in [
            ("", "bad-request"),
            ("not json", "bad-request"),
            (r#"{}"#, "bad-request"),
            (r#"{"node":42}"#, "bad-request"),
            (r#"{"node":"310441D265F82484"}"#, "bad-node"),
            (r#"{"node":"nonsense"}"#, "bad-node"),
            // A real node id this endpoint does not serve.
            (r#"{"node":"310441d265f82485"}"#, "wrong-node"),
        ] {
            let (status, doc) = rig.post_session(Some(TOKEN), body).await;
            assert!((400..500).contains(&status), "{body:?}: {status} {doc}");
            assert_eq!(doc["error"], label, "{body:?}");
            assert!(doc["ticket"].is_null(), "{body:?} minted a ticket");
        }
    }

    #[tokio::test]
    async fn a_body_over_the_bound_is_refused_rather_than_read() {
        let rig = up(Some(good())).await;
        let padded = format!(
            r#"{{"node":"310441d265f82484","pad":"{}"}}"#,
            "x".repeat(MAX_SESSION_BODY)
        );
        assert!(padded.len() > MAX_SESSION_BODY);
        let (status, _) = rig.post_session(Some(TOKEN), &padded).await;
        assert_eq!(status, 413, "payload too large");
        // And a body at the bound is read.
        let head = r#"{"node":"310441d265f82484","pad":""#;
        let tail = r#""}"#;
        let pad = MAX_SESSION_BODY - head.len() - tail.len();
        let at = format!("{head}{}{tail}", "x".repeat(pad));
        assert_eq!(at.len(), MAX_SESSION_BODY);
        let (status, doc) = rig.post_session(Some(TOKEN), &at).await;
        assert_eq!(status, 200, "{doc}");
    }

    #[tokio::test]
    async fn a_ticket_that_cannot_be_redeemed_is_an_http_status_and_not_an_upgrade() {
        let rig = up(Some(good())).await;
        for (query, label) in [
            ("", Reject::Malformed.as_str()),
            ("?ticket=", Reject::Malformed.as_str()),
            ("?ticket=short", Reject::Malformed.as_str()),
            // 64 characters, but not lowercase hex.
            (
                "?ticket=ZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZZ",
                Reject::Malformed.as_str(),
            ),
            // Well formed, never minted.
            (
                "?ticket=0000000000000000000000000000000000000000000000000000000000000000",
                Reject::Unknown.as_str(),
            ),
        ] {
            // A real client handshake, so the refusal under test is this
            // crate's and not `axum`'s `WebSocketUpgrade` rejection.
            let (status, doc) = rig.refused(query).await;
            assert!(status == 400 || status == 401, "{query:?}: {status} {doc}");
            assert_eq!(doc["error"], label, "{query:?}");
            // An HTTP status, not an upgrade: no session was opened.
            assert_eq!(doc["ticket"], serde_json::Value::Null);
        }
        let (_, body) = rig.get(METRICS_PATH).await;
        assert!(body.contains("wsgw_sessions_open 0\n"), "{body}");
        assert_eq!(
            sample(&rig, "wsgw_connections_total{result=\"rejected\"} ").await,
            // The malformed four never reach the store; only the
            // well-formed unknown one is a rejected connection... and
            // `Reject::Malformed` is counted too, because every one of
            // the five went through `redeem`.
            5
        );

        // A `GET /ws` that is not a WebSocket handshake never reaches the
        // ticket at all: `WebSocketUpgrade` is an extractor, so `axum`
        // refuses it before this crate's handler runs. That is the right
        // way round -- a client that cannot upgrade must not be able to
        // spend a ticket.
        let (status, doc) = rig
            .post_session(Some(TOKEN), r#"{"node":"310441d265f82484"}"#)
            .await;
        assert_eq!(status, 200, "{doc}");
        let value = doc["ticket"].as_str().expect("a ticket").to_owned();
        let (status, _) = rig.get_ws(&format!("?ticket={value}")).await;
        assert_eq!(status, 400, "not an upgrade");
        // Unspent, so the real client can still use it.
        assert!(rig.open(&value).await.is_ok());
    }

    #[tokio::test]
    async fn the_metrics_endpoint_cannot_be_made_to_grow_a_time_series() {
        // A key nobody configured is counted under `<other>`, so a
        // caller cannot add a label value by asking for a key -- the
        // usual way a metrics endpoint becomes the easiest denial of
        // service in a service.
        let rig = up(Some(good())).await;
        let (_, before) = rig.get(METRICS_PATH).await;
        for i in 0..50u32 {
            rig.app.metrics.request(
                &format!("app/made/up/{i}"),
                crate::metrics::RequestResult::Ok,
            );
        }
        let (_, after) = rig.get(METRICS_PATH).await;
        assert_eq!(
            before.lines().count(),
            after.lines().count(),
            "the exposition grew a line"
        );
        assert!(!after.contains("made/up"), "{after}");
        assert_eq!(
            sample(&rig, "wsgw_requests_total{key=\"<other>\",result=\"ok\"} ").await,
            50
        );
    }

    #[tokio::test]
    async fn an_unknown_path_is_a_404_and_not_a_hint() {
        let rig = up(Some(good())).await;
        for path in ["/", "/api", "/api/session/", "/ws/", "/admin"] {
            let (status, body) = rig.get(path).await;
            assert_eq!(status, 404, "{path}");
            assert!(body.is_empty(), "{path}: {body}");
        }
    }

    #[test]
    fn the_introspection_url_is_the_issuer_plus_the_rfc_7662_path() {
        let k = Keycloak::new(
            ISSUER,
            "mw-wsgw".to_owned(),
            Secret::new("s".to_owned()),
            None,
        )
        .expect("a client");
        assert_eq!(
            k.url(),
            "http://127.0.0.1:18080/realms/fleet/protocol/openid-connect/token/introspect"
        );
        // A trailing slash on the issuer does not become a double slash.
        let k = Keycloak::new(
            "http://127.0.0.1:18080/realms/fleet/",
            "mw-wsgw".to_owned(),
            Secret::new("s".to_owned()),
            None,
        )
        .expect("a client");
        assert_eq!(
            k.url(),
            "http://127.0.0.1:18080/realms/fleet/protocol/openid-connect/token/introspect"
        );
        assert_eq!(INTROSPECT_PATH, "/protocol/openid-connect/token/introspect");
    }

    #[test]
    fn the_issuers_ca_is_optional_and_comes_from_mw_auth_ca() {
        assert_eq!(config().auth_ca, None, "unset: the system's CAs");
        let mut pairs = env_pairs();
        pairs.push((ENV_AUTH_CA, "/etc/mw-wsgw/issuer-ca.pem"));
        let c = Config::from_env(env(&pairs)).expect("configured");
        assert_eq!(
            c.auth_ca.as_deref(),
            Some(Path::new("/etc/mw-wsgw/issuer-ca.pem"))
        );
        // Blank is unset, as everywhere else in the table.
        let mut pairs = env_pairs();
        pairs.push((ENV_AUTH_CA, "  "));
        let c = Config::from_env(env(&pairs)).expect("configured");
        assert_eq!(c.auth_ca, None);
    }

    #[test]
    fn the_issuers_ca_file_must_hold_a_certificate() {
        let dir = std::env::temp_dir().join(format!(
            "mw-wsgw-issuer-ca-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        std::fs::create_dir_all(&dir).expect("a scratch dir");

        // Missing: refused, naming the variable and the file.
        let missing = dir.join("missing.pem");
        let e = issuer_roots(&missing).expect_err("no file");
        assert!(
            e.starts_with("MW_AUTH_CA ") && e.contains("missing.pem"),
            "{e}"
        );

        // Present but with no certificate in it: refused, not trusted-nothing.
        let empty = dir.join("empty.pem");
        std::fs::write(&empty, "not a certificate\n").expect("written");
        let e = issuer_roots(&empty).expect_err("no certificate");
        assert!(e.contains("no PEM certificate"), "{e}");
        let e = Keycloak::new(
            ISSUER,
            "mw-wsgw".to_owned(),
            Secret::new("s".to_owned()),
            Some(&empty),
        )
        .err()
        .expect("a client that would trust nothing is not built");
        assert!(e.contains("MW_AUTH_CA"), "{e}");

        // A CA certificate: one root, and a client is built on it.
        let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).expect("a key");
        let mut params = rcgen::CertificateParams::new(Vec::new()).expect("params");
        params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        let ca = params.self_signed(&key).expect("a CA certificate");
        let good = dir.join("ca.pem");
        std::fs::write(&good, ca.pem()).expect("written");
        assert_eq!(issuer_roots(&good).expect("one root").len(), 1);
        let k = Keycloak::new(
            "https://127.0.0.1:18080/realms/fleet",
            "mw-wsgw".to_owned(),
            Secret::new("s".to_owned()),
            Some(&good),
        )
        .expect("a client trusting that CA alone");
        assert_eq!(
            k.url(),
            "https://127.0.0.1:18080/realms/fleet/protocol/openid-connect/token/introspect"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_paths_are_the_ones_the_page_holds() {
        // `web/src/mesh/wsgw.ts` exports the same two as constants; a
        // rename on either side is a page that cannot connect, and these
        // are the assertions that would catch it.
        assert_eq!(SESSION_PATH, "/api/session");
        assert_eq!(WS_PATH, "/ws");
        assert_eq!(HEALTH_PATH, "/healthz");
        assert_eq!(METRICS_PATH, "/metrics");
    }

    #[test]
    fn a_telemetry_prefix_is_a_key_or_is_named_as_not_one() {
        assert_eq!(
            telemetry_key("app/robot").map(|k| k.as_str().to_owned()),
            Ok("app/robot".to_owned())
        );
        let e = telemetry_key("app//robot").expect_err("refused");
        assert!(e.contains("not a key prefix"), "{e}");
    }

    #[test]
    fn an_ending_s_label_is_the_session_s_own() {
        assert_eq!(ended_label(&Ended::Idle), "idle");
        assert_eq!(ended_label(&Ended::Closed), "closed");
    }
}
