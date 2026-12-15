//! One connection, from the upgrade to the close, as a state machine over
//! three seams: a socket, a clock and a node.
//!
//! Everything this crate decides is already decided elsewhere — the keys
//! in [`crate::policy`], the bounds in [`crate::limits`], the envelope in
//! [`crate::proto`], the framing in [`crate::frames`]. What is left is the
//! *order* those decisions happen in, and that order is what this module
//! is. It is deliberately the only `async` code in the crate that has any
//! logic in it, and it is written against traits rather than against
//! `axum`'s `WebSocket`, `tokio::time` and [`crate::mesh::Mesh`] so that
//! the order can be asserted with no socket, no timer and no router:
//!
//! | seam | production | test |
//! | --- | --- | --- |
//! | [`Socket`] | `axum::extract::ws::WebSocket` ([`crate::server`]) | a scripted fake |
//! | [`Clock`] | [`Monotonic`] over `tokio::time` | a clock the test moves by hand |
//! | [`NodeLink`] | [`crate::mesh::Mesh`] | a map from key to answer |
//!
//! The traits take `-> impl Future` rather than `#[async_trait]`: the
//! boxing would be a per-frame allocation on the hot path and `async_trait`
//! would be a dependency, and neither buys anything here because every
//! implementor is known at compile time.
//!
//! # The order
//!
//! 1. **Handshake.** At most [`Limits::HANDSHAKE`] for one text message,
//!    parsed by [`parse_client`]. The `hello`'s node must equal the
//!    redeemed ticket's [`Grant::node`]: a ticket is bound to a node
//!    (`docs/wsgw.md` §2.1) and the handshake must not be able to point it
//!    somewhere else. Then one `sys/info` query for the node's ABI, and
//!    [`ServerMsg::Ready`].
//! 2. **The loop.** Inbound messages, telemetry, request completions and
//!    the deadlines, concurrently.
//! 3. **The end.** One of [`Ended`], each with its own label, its own
//!    close code and its own log line.
//!
//! # Requests are concurrent, up to the bound
//!
//! A request is dispatched onto a `JoinSet` and the loop goes back to
//! reading. That is not an optimisation: a full payload is 504
//! `sys/loader/chunk` round trips (`docs/wsgw.md` §7), and a loop that
//! awaited each answer before reading the next frame would turn 0.43 ms a
//! chunk into 0.43 ms of dead time a chunk as well. The concurrency is
//! bounded by [`limits::InFlight`], and at the bound the next frame
//! **waits** for a slot rather than being refused — the rule
//! [`limits::InFlight`]'s own docs state.
//!
//! # Nothing here signs anything, and nothing here is logged that could be
//!
//! A request body passes through opaque: the key and the correlation id
//! are read, the bytes are not. No log line in this module carries a body,
//! a payload or anything a page sent — only the key, the correlation id,
//! the decision and the connection's own identifiers ([`log_line`]).

use std::collections::VecDeque;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use middleware::Key;
use middleware::loader::{DeviceInfo, keys as loader_keys};
use middleware::transport::HandlerError;
use tokio::sync::mpsc;
use tokio::task::{JoinError, JoinSet};

use crate::frames::{self, Cut, Cutter, Reject};
use crate::limits::{self, Limits};
use crate::metrics::{Metrics, RequestResult};
use crate::policy::KeyAllow;
use crate::proto::{ClientMsg, Rejection, ServerMsg, encode_server, parse_client};
use crate::ticket::Grant;

/// The session-level labels, in the same kebab-case vocabulary as
/// [`crate::proto::codes`], [`crate::auth::Decision::as_str`] and
/// [`crate::policy::Refusal::as_str`] — so one set of words covers the
/// metrics, the logs, the `error` envelope and the close frame.
///
/// These are the ones [`crate::proto::codes`] does not have, because they
/// are not things an envelope can be wrong about: they are things a
/// *session* can be wrong about, or run out of.
pub mod codes {
    /// No `hello` within [`super::Limits::HANDSHAKE`].
    pub const HANDSHAKE_TIMEOUT: &str = "handshake-timeout";
    /// A binary message before `hello`. The session layer is text and the
    /// frame layer is binary, and the frame layer does not exist yet.
    pub const BINARY_BEFORE_HELLO: &str = "binary-before-hello";
    /// The `hello` named a node the ticket was not minted for. The same
    /// label [`crate::ticket::Reject::WrongNode`] carries, because it is
    /// the same mistake caught one layer later.
    pub const WRONG_NODE: &str = "wrong-node";
    /// The node would not say which ABI it implements, so there is no
    /// honest number to put in `ready`.
    pub const NO_ABI: &str = "no-abi";
    /// A text message after `ready`. Nothing in the frame protocol is
    /// text, so there is nothing this could have been.
    pub const TEXT_AFTER_READY: &str = "text-after-ready";
    /// A message over [`super::Limits::MAX_MESSAGE_BYTES`].
    pub const MESSAGE_TOO_LONG: &str = "message-too-long";
    /// Over [`super::Limits::RATE_PER_SECOND`].
    pub const RATE_LIMITED: &str = "rate-limited";
    /// [`super::Limits::IDLE`] with nothing inbound.
    pub const IDLE: &str = "idle";
    /// [`super::Grant::session_deadline`] passed: the token's authority
    /// has expired and so has the session built on it.
    pub const EXPIRED: &str = "session-expired";
    /// The page closed the socket. Not a refusal of anything.
    pub const CLOSED: &str = "closed";
    /// The socket failed. Nothing could be sent, including a reason.
    pub const TRANSPORT: &str = "transport";
}

/// One message in from the page. `Ping` and `Pong` never reach here:
/// `axum` answers them itself, and a session has nothing to decide about
/// one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Incoming {
    /// A text message. Exactly one of these is expected, ever: the
    /// `hello` envelope.
    Text(String),
    /// A binary message: zero or more frame runs, or part of one.
    Binary(Vec<u8>),
    /// The page closed, or the socket ended.
    Closed,
}

/// The page's end of the connection.
///
/// `recv` **must be cancel-safe**: the loop drops it whenever another
/// branch wins, and a `recv` that consumed a message and then lost it on
/// cancellation would drop a frame in the middle of an upload.
/// `axum::extract::ws::WebSocket::recv` is (it is a `StreamExt::next`),
/// and the fake in this module's tests is.
pub trait Socket: Send {
    /// Why the socket failed. Only its `Display` is used, as a sentence
    /// for the log, and it must not quote anything the page sent.
    type Error: core::fmt::Display + Send;

    /// The next message, or why the socket failed.
    ///
    /// # Errors
    ///
    /// [`Self::Error`] when the transport failed.
    fn recv(&mut self) -> impl Future<Output = Result<Incoming, Self::Error>> + Send;

    /// Sends one text message: an envelope, and nothing else ever.
    ///
    /// # Errors
    ///
    /// [`Self::Error`] when the transport failed.
    fn send_text(&mut self, text: String) -> impl Future<Output = Result<(), Self::Error>> + Send;

    /// Sends one binary message: one frame run.
    ///
    /// # Errors
    ///
    /// [`Self::Error`] when the transport failed.
    fn send_binary(
        &mut self,
        bytes: Vec<u8>,
    ) -> impl Future<Output = Result<(), Self::Error>> + Send;
}

pub use middleware::clock::Clock;

/// `tokio::time` against a fixed origin: the production [`Clock`].
#[derive(Debug, Clone, Copy)]
pub struct Monotonic {
    started: std::time::Instant,
}

impl Monotonic {
    /// A clock whose origin is now. Make one per process, not one per
    /// connection: [`Grant::session_deadline`] is a reading of it.
    #[must_use]
    pub fn new() -> Monotonic {
        Monotonic {
            started: std::time::Instant::now(),
        }
    }
}

impl Default for Monotonic {
    fn default() -> Self {
        Monotonic::new()
    }
}

impl Clock for Monotonic {
    fn now_ms(&self) -> u64 {
        u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    async fn sleep_until_ms(&self, deadline_ms: u64) {
        match self.started.checked_add(Duration::from_millis(deadline_ms)) {
            Some(at) => tokio::time::sleep_until(tokio::time::Instant::from_std(at)).await,
            None => core::future::pending().await,
        }
    }

    fn now_us(&self) -> u64 {
        u64::try_from(self.started.elapsed().as_micros()).unwrap_or(u64::MAX)
    }

    async fn delay_us(&self, us: u32) {
        tokio::time::sleep(Duration::from_micros(u64::from(us))).await;
    }
}

/// The node, as the one thing the session needs of it: ask it something,
/// and publish on its behalf.
///
/// Implemented for [`crate::mesh::Mesh`] below. It exists as a trait so
/// the state machine can be tested without a zenoh session, a router and
/// a board — which is the only way the *order* of its decisions gets a
/// test at all.
///
/// Not `graph_core::Node` (a step in a log-processing graph): this is the
/// gateway's link to one mesh node, so it has its own name
/// (`docs/trait-style.md` rule 5).
pub trait NodeLink: Send + Sync + 'static {
    /// Why a publication failed. Only its `Display` is used, as a
    /// sentence for the log.
    type PublishError: core::fmt::Display + Send;

    /// One query on `key`.
    ///
    /// # Errors
    ///
    /// The node's own [`HandlerError`] when it refused, or
    /// [`HandlerError::Unavailable`] when nothing answered. There is no
    /// retry here and there must not be: see [`crate::mesh`].
    fn request(
        &self,
        key: Key<'_>,
        body: &[u8],
    ) -> impl Future<Output = Result<Vec<u8>, HandlerError>> + Send;

    /// One publication on `key`, on the page's behalf.
    ///
    /// # Errors
    ///
    /// [`Self::PublishError`], for the log. A publication is not
    /// correlated with anything, so there is nobody to report it to.
    fn publish(
        &self,
        key: Key<'_>,
        payload: &[u8],
    ) -> impl Future<Output = Result<(), Self::PublishError>> + Send;
}

impl NodeLink for crate::mesh::Mesh {
    type PublishError = crate::mesh::MeshError;

    fn request(
        &self,
        key: Key<'_>,
        body: &[u8],
    ) -> impl Future<Output = Result<Vec<u8>, HandlerError>> + Send {
        crate::mesh::Mesh::request(self, key, body)
    }

    fn publish(
        &self,
        key: Key<'_>,
        payload: &[u8],
    ) -> impl Future<Output = Result<(), crate::mesh::MeshError>> + Send {
        crate::mesh::Mesh::publish(self, key, payload)
    }
}

/// One sample on its way to the page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Publication {
    /// The topic it was published on.
    pub key: String,
    /// The bytes, opaque here.
    pub payload: Vec<u8>,
}

/// The sending end of one connection's outbound telemetry queue.
///
/// The queue is [`Limits::OUTBOUND_QUEUE`] deep. [`Telemetry::offer`]
/// never waits: when the queue is full the newest publication is
/// **dropped** and counted as `wsgw_telemetry_dropped_total`, which is the
/// rule [`crate::limits::Limits::OUTBOUND_QUEUE`] states. Waiting instead
/// would be worse than it looks — zenoh's FIFO handler blocks rather than
/// drops, and a blocked FIFO stalls every other subscriber and queryable
/// on that link (`middleware::zenoh::subscriber` module docs) — so a slow
/// page would become everyone's problem.
///
/// `Clone`, because a connection declares one subscriber per configured
/// prefix and each of them feeds the same queue; the last clone to be
/// dropped is what retires the session's telemetry branch.
#[derive(Clone)]
pub struct Telemetry {
    tx: mpsc::Sender<Publication>,
    metrics: Arc<Metrics>,
}

impl Telemetry {
    /// Offers `sample` to the page. `false` when it was dropped: either
    /// the queue was full (counted) or the session has ended.
    pub fn offer(&self, sample: Publication) -> bool {
        match self.tx.try_send(sample) {
            Ok(()) => true,
            Err(mpsc::error::TrySendError::Full(_)) => {
                self.metrics.telemetry_dropped();
                false
            }
            // The session ended. Not a drop worth counting: there is no
            // page to have lost anything.
            Err(mpsc::error::TrySendError::Closed(_)) => false,
        }
    }

    /// Whether the session has ended, so a pump can stop reading its
    /// subscription rather than reading samples nobody wants.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.tx.is_closed()
    }
}

/// One connection's telemetry queue: the end a subscription pump fills,
/// and the end the session drains.
#[must_use]
pub fn telemetry_channel(
    limits: &Limits,
    metrics: Arc<Metrics>,
) -> (Telemetry, mpsc::Receiver<Publication>) {
    // `max(1)`: `mpsc::channel` panics on a capacity of zero, and a
    // deployment that configured no outbound queue meant "as little as
    // possible", not "crash".
    let (tx, rx) = mpsc::channel(limits.outbound_queue.max(1));
    (Telemetry { tx, metrics }, rx)
}

/// Why the session ended. One variant per cause, because "the connection
/// closed" in a log is not worth writing down.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ended {
    /// Refused during the handshake: a [`parse_client`] rejection, a
    /// `hello` for another node, or a node that would not say its ABI.
    Refused(Rejection),
    /// The page broke the protocol after `ready`.
    Protocol(Rejection),
    /// Over the request rate ([`Limits::RATE_PER_SECOND`]).
    RateLimited,
    /// [`Limits::IDLE`] with no inbound message.
    Idle,
    /// [`Grant::session_deadline`] passed.
    Expired,
    /// The page closed the socket.
    Closed,
    /// The socket failed; the reason is for the log only.
    Transport(String),
}

impl Ended {
    /// The label a log line carries.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Ended::Refused(r) | Ended::Protocol(r) => r.code,
            Ended::RateLimited => codes::RATE_LIMITED,
            Ended::Idle => codes::IDLE,
            Ended::Expired => codes::EXPIRED,
            Ended::Closed => codes::CLOSED,
            Ended::Transport(_) => codes::TRANSPORT,
        }
    }

    /// The RFC 6455 close code the connection closes with.
    ///
    /// A [`Rejection`] brings its own ([`Rejection::close_code`]); the
    /// rest are `1008` for a limit the page exceeded, `1011` for a socket
    /// that failed under us, and `1000` for the three ways a session ends
    /// without anybody having done anything wrong — the page closed, it
    /// went quiet, or its token ran out.
    #[must_use]
    pub fn close_code(&self) -> u16 {
        match self {
            Ended::Refused(r) | Ended::Protocol(r) => r.close_code(),
            Ended::RateLimited => 1008,
            Ended::Transport(_) => 1011,
            Ended::Idle | Ended::Expired | Ended::Closed => 1000,
        }
    }

    /// The `error` envelope sent before the close, if one can be.
    ///
    /// `None` for [`Ended::Closed`] and [`Ended::Transport`]: there is no
    /// socket left to say it on, and inventing a message to send into a
    /// dead socket would only hide the real reason in the log.
    #[must_use]
    pub fn to_server(&self) -> Option<ServerMsg> {
        let (code, message): (&str, String) = match self {
            Ended::Refused(r) | Ended::Protocol(r) => (r.code, r.message.clone()),
            Ended::RateLimited => (
                codes::RATE_LIMITED,
                format!(
                    "more than {} requests a second on one connection",
                    Limits::RATE_PER_SECOND
                ),
            ),
            Ended::Idle => (
                codes::IDLE,
                format!("no inbound message for {} s", Limits::IDLE.as_secs()),
            ),
            Ended::Expired => (
                codes::EXPIRED,
                "the session's deadline passed; sign in again and reconnect".to_owned(),
            ),
            Ended::Closed | Ended::Transport(_) => return None,
        };
        Some(ServerMsg::Error {
            code: code.to_owned(),
            message,
        })
    }
}

/// One structured log line, as a `String`: a JSON object with an `event`
/// member and the fields given.
///
/// Returned rather than printed so that "no log line can carry a token"
/// is an assertion rather than a convention. [`log`] is the one caller
/// that prints.
///
/// Members are sorted (`serde_json`'s object is a `BTreeMap`), so two
/// lines for the same event have their fields in the same order and a
/// human reading a stream of them is reading a table.
#[must_use]
pub fn log_line(event: &str, fields: &[(&str, serde_json::Value)]) -> String {
    let mut map = serde_json::Map::new();
    map.insert("event".to_owned(), serde_json::Value::from(event));
    for (name, value) in fields {
        map.insert((*name).to_owned(), value.clone());
    }
    serde_json::Value::Object(map).to_string()
}

/// One structured log line on stderr: a JSON object per line, which is
/// what the cluster collects (`updates/src/server.rs` logs to stderr the
/// same way; there is no logging framework in this workspace and this is
/// not the place to introduce one).
///
/// **Never** a token, any part of one, or the introspection client
/// secret: nothing that reaches here holds one ([`crate::auth`]'s module
/// docs say why that is structural rather than a rule to remember).
pub fn log(event: &str, fields: &[(&str, serde_json::Value)]) {
    eprintln!("{}", log_line(event, fields));
}

/// What a dispatched task came back with.
enum Completed {
    /// A request's answer, under the id the page gave it.
    Request {
        id: u8,
        key: String,
        result: Result<Vec<u8>, HandlerError>,
        /// The clock reading the request was dispatched at, so the round
        /// trip can be observed without the task holding the clock.
        started: Duration,
    },
    /// A publication's outcome. Nothing is sent back for one.
    Publish {
        key: String,
        result: Result<(), String>,
    },
}

/// What the loop woke up for. The arms of a `select!` cannot touch
/// anything the other arms' futures borrow, so each one only names its
/// event and the handling happens after the `select!` block.
enum Event {
    Inbound(Result<Incoming, String>),
    Completed(Option<Result<Completed, JoinError>>),
    Sample(Option<Publication>),
    Deadline,
}

/// The state one live connection carries, kept out of [`Session`] so that
/// the socket and the state can be borrowed at the same time.
struct Live {
    cutter: Cutter,
    bucket: limits::Bucket,
    idle: limits::Idle,
    in_flight: limits::InFlight,
    /// Frames ready to write. Drained to the socket at the top of every
    /// turn, so it holds a turn's worth and not a connection's.
    out: VecDeque<Vec<u8>>,
    tasks: JoinSet<Completed>,
    /// Set once the telemetry pump has gone, so its branch stops being
    /// polled rather than completing immediately for ever.
    telemetry_done: bool,
}

/// One connection: the state machine (module docs).
pub struct Session<'a, S, C, N> {
    socket: S,
    clock: C,
    node: Arc<N>,
    grant: &'a Grant,
    allow: &'a KeyAllow,
    metrics: Arc<Metrics>,
    limits: Limits,
    telemetry: mpsc::Receiver<Publication>,
    /// The per-connection id every log line carries.
    id: u64,
}

impl<'a, S: Socket, C: Clock, N: NodeLink> Session<'a, S, C, N> {
    /// One session over `socket`, for the operator and node `grant`
    /// names.
    ///
    /// `telemetry` is the draining end of [`telemetry_channel`]; a
    /// deployment with no telemetry allowlist can hand in the receiver of
    /// a channel nobody writes to.
    #[expect(
        clippy::too_many_arguments,
        reason = "every one of them is a seam or a decision this session must not invent: \
                  the socket, the clock, the node, the grant, the allowlist, the counters, \
                  the bounds, the telemetry queue and the connection id. A struct of all \
                  nine would be the same nine values with one more name to keep in step."
    )]
    pub fn new(
        socket: S,
        clock: C,
        node: Arc<N>,
        grant: &'a Grant,
        allow: &'a KeyAllow,
        metrics: Arc<Metrics>,
        limits: Limits,
        telemetry: mpsc::Receiver<Publication>,
        id: u64,
    ) -> Session<'a, S, C, N> {
        Session {
            socket,
            clock,
            node,
            grant,
            allow,
            metrics,
            limits,
            telemetry,
            id,
        }
    }

    /// Runs the session to its end, sending the closing `error` envelope
    /// where there is one to send, and hands the socket back.
    ///
    /// The socket comes back because the close *frame* is the
    /// transport's business and not the state machine's: [`Socket`] has
    /// no `close` method, so the caller is the one that writes
    /// [`Ended::close_code`] and [`Ended::as_str`] into an RFC 6455
    /// close. A page builds its own error message out of that code and
    /// reason, and "1006, no reason" — which is what simply dropping the
    /// socket produces — is the one close a page cannot explain to
    /// anybody.
    pub async fn run(mut self) -> (S, Ended) {
        self.metrics.session_opened();
        let ended = self.play().await;
        self.metrics.session_closed();
        if let Some(message) = ended.to_server() {
            // A socket that has already failed cannot be told why, and
            // the log line below is the record either way.
            let _ = self.socket.send_text(encode_server(&message)).await;
        }
        let mut fields = vec![
            ("conn", self.id.into()),
            ("subject", self.grant.subject.as_str().into()),
            ("node", self.grant.node.as_str().into()),
            ("reason", ended.as_str().into()),
            ("close", ended.close_code().into()),
        ];
        if let Ended::Transport(e) = &ended {
            fields.push(("error", e.as_str().into()));
        }
        log("session-closed", &fields);
        (self.socket, ended)
    }

    fn now(&self) -> Duration {
        Duration::from_millis(self.clock.now_ms())
    }

    fn now_us(&self) -> Duration {
        Duration::from_micros(self.clock.now_us())
    }

    /// The handshake, then the loop.
    async fn play(&mut self) -> Ended {
        let abi = match self.handshake().await {
            Ok(abi) => abi,
            Err(ended) => return ended,
        };
        let now = self.now();
        let mut live = Live {
            cutter: Cutter::new(),
            bucket: self.limits.bucket(now),
            idle: self.limits.idle_clock(now),
            in_flight: self.limits.in_flight_counter(),
            out: VecDeque::new(),
            tasks: JoinSet::new(),
            telemetry_done: false,
        };
        log(
            "session-ready",
            &[
                ("conn", self.id.into()),
                ("subject", self.grant.subject.as_str().into()),
                ("node", self.grant.node.as_str().into()),
                ("abi", abi.into()),
            ],
        );
        self.pump(&mut live).await
    }

    /// Step 1: one text envelope within [`Limits::HANDSHAKE`], the node
    /// it names checked against the ticket, the node's ABI asked for, and
    /// `ready` sent.
    async fn handshake(&mut self) -> Result<u32, Ended> {
        let deadline = self.now().saturating_add(self.limits.handshake);
        let deadline_ms = u64::try_from(deadline.as_millis()).unwrap_or(u64::MAX);
        let incoming = {
            let socket = &mut self.socket;
            let clock = &self.clock;
            tokio::select! {
                biased;
                received = socket.recv() => received,
                () = clock.sleep_until_ms(deadline_ms) => {
                    return Err(Ended::Refused(refusal(
                        codes::HANDSHAKE_TIMEOUT,
                        format!(
                            "no hello within {} s of the upgrade",
                            self.limits.handshake.as_secs()
                        ),
                    )));
                }
            }
        };
        let text = match incoming {
            Ok(Incoming::Text(text)) => text,
            Ok(Incoming::Binary(_)) => {
                return Err(Ended::Refused(refusal(
                    codes::BINARY_BEFORE_HELLO,
                    "a session opens with a text hello envelope, not with frames",
                )));
            }
            Ok(Incoming::Closed) => return Err(Ended::Closed),
            Err(e) => return Err(Ended::Transport(e.to_string())),
        };
        let ClientMsg::Hello { node } = parse_client(&text).map_err(Ended::Refused)?;
        // The ticket is bound to a node. A `hello` that could name
        // another one would make the binding decorative.
        if node != self.grant.node {
            return Err(Ended::Refused(refusal(
                codes::WRONG_NODE,
                "this ticket was minted for another node",
            )));
        }
        let abi = self.ask_abi().await?;
        let keys: Vec<String> = self.allow.keys().map(str::to_owned).collect();
        let telemetry: Vec<String> = self.allow.telemetry().map(str::to_owned).collect();
        let ready = ServerMsg::Ready {
            node: node.clone(),
            abi,
            keys,
            telemetry,
        };
        self.socket
            .send_text(encode_server(&ready))
            .await
            .map_err(|e| Ended::Transport(e.to_string()))?;
        log(
            "telemetry-offered",
            &[
                ("conn", self.id.into()),
                (
                    "prefixes",
                    self.allow.telemetry().collect::<Vec<_>>().into(),
                ),
            ],
        );
        Ok(abi)
    }

    /// The node's own ABI version, asked for rather than assumed.
    ///
    /// A number invented here would be a number the page's deploy pane
    /// trusts: it decides whether to upload 200 KiB before the node
    /// refuses it. So a node that does not answer, or answers something
    /// that is not a [`DeviceInfo`], ends the session with a reason
    /// instead.
    async fn ask_abi(&mut self) -> Result<u32, Ended> {
        let key = loader_keys::INFO;
        let started = self.now_us();
        let answer = self.node.request(key, &[]).await;
        self.metrics.observe(self.now_us().saturating_sub(started));
        let body = match answer {
            Ok(body) => {
                self.metrics.request(key.as_str(), RequestResult::Ok);
                body
            }
            Err(e) => {
                self.metrics.request(key.as_str(), outcome(Err(e)));
                return Err(Ended::Refused(refusal(
                    codes::NO_ABI,
                    format!(
                        "the node did not answer {} ({e:?}); \
                         the router's ACL or the node's own key list may be refusing it",
                        key.as_str()
                    ),
                )));
            }
        };
        let Some(info) = DeviceInfo::decode(&body) else {
            return Err(Ended::Refused(refusal(
                codes::NO_ABI,
                format!("the node's {} answer is not a DeviceInfo", key.as_str()),
            )));
        };
        Ok(u32::from(info.abi_version))
    }

    /// Step 2: the loop. Inbound, completions, telemetry and the
    /// deadlines, until one of them ends the session.
    async fn pump(&mut self, live: &mut Live) -> Ended {
        loop {
            // Everything this turn produced, written before the next
            // wait: the outbound queue holds a turn's work, not a
            // connection's.
            while let Some(frame) = live.out.pop_front() {
                if let Err(e) = self.socket.send_binary(frame).await {
                    return Ended::Transport(e.to_string());
                }
            }
            // The deadlines are checked here as well as waited on below,
            // so that a page sending a message every second cannot hold
            // a session open past its token's expiry simply by keeping
            // the inbound branch ready.
            let now = self.now();
            if now >= self.grant.session_deadline {
                return Ended::Expired;
            }
            // `Idle::expired` already compares against its own limit
            // (`now - last >= limit`), so `now` is the whole argument.
            // Adding the limit again made it true whenever `now >= last`,
            // which is every turn.
            if live.idle.expired(now) {
                return Ended::Idle;
            }
            let wake = self
                .grant
                .session_deadline
                .min(live.idle.last().saturating_add(live.idle.limit()));
            let wake_ms = u64::try_from(wake.as_millis()).unwrap_or(u64::MAX);
            let event = {
                let socket = &mut self.socket;
                let clock = &self.clock;
                let telemetry = &mut self.telemetry;
                let tasks = &mut live.tasks;
                let room = live.out.len() < self.limits.outbound_queue;
                // `biased`, so the order is the one written down here
                // rather than one chosen afresh on every poll.
                //
                // **Answers first.** A request that has already been
                // answered is work finished; reading another frame
                // before writing it would let a page with a deep
                // pipeline keep its own earlier answers waiting, and
                // would make the order the answers come out in depend on
                // how the socket happened to be scheduled. Then inbound,
                // then telemetry (which is droppable and therefore last
                // of the three), then the clock.
                //
                // Nothing starves: every branch is bounded by
                // `InFlight`, and both deadlines are checked above on
                // every turn rather than only in the clock's branch.
                tokio::select! {
                    biased;
                    done = tasks.join_next(), if !tasks.is_empty() => Event::Completed(done),
                    received = socket.recv() => Event::Inbound(received.map_err(|e| e.to_string())),
                    sample = telemetry.recv(), if room && !live.telemetry_done => {
                        Event::Sample(sample)
                    }
                    () = clock.sleep_until_ms(wake_ms) => Event::Deadline,
                }
            };
            match event {
                Event::Inbound(Err(e)) => return Ended::Transport(e),
                Event::Inbound(Ok(Incoming::Closed)) => return Ended::Closed,
                Event::Inbound(Ok(Incoming::Text(_))) => {
                    return Ended::Protocol(refusal(
                        codes::TEXT_AFTER_READY,
                        "nothing in this protocol is text after ready",
                    ));
                }
                Event::Inbound(Ok(Incoming::Binary(bytes))) => {
                    if let Some(ended) = self.inbound(live, &bytes).await {
                        return ended;
                    }
                }
                Event::Completed(Some(done)) => self.complete(live, done),
                // `join_next` on an empty set; the guard makes it
                // unreachable, and the turn is simply spent.
                Event::Completed(None) => {}
                Event::Sample(Some(sample)) => self.inject(live, sample),
                Event::Sample(None) => live.telemetry_done = true,
                Event::Deadline => {}
            }
        }
    }

    /// One binary message: the size bound, the idle clock, then the cuts.
    async fn inbound(&mut self, live: &mut Live, bytes: &[u8]) -> Option<Ended> {
        // At most the bound, so exactly the bound is read: `docs/wsgw.md`
        // §4 says "max 64 KiB; larger closes the connection", and a
        // message of exactly 64 KiB is not larger than 64 KiB.
        if bytes.len() > self.limits.max_message_bytes {
            return Some(Ended::Protocol(refusal(
                codes::MESSAGE_TOO_LONG,
                format!(
                    "a message may be at most {} bytes",
                    self.limits.max_message_bytes
                ),
            )));
        }
        live.idle.touch(self.now());
        // Collected rather than handled in the closure: handling a cut
        // awaits, and `Cutter::feed` takes a plain `FnMut`. A message is
        // at most `MAX_MESSAGE_BYTES`, so this is bounded by the bound
        // just checked.
        let mut cuts: Vec<Cut> = Vec::new();
        live.cutter.feed(bytes, |cut| cuts.push(cut));
        for cut in cuts {
            if let Some(ended) = self.dispatch(live, cut).await {
                return Some(ended);
            }
        }
        None
    }

    /// One cut: a request, a publication, or a run that was dropped.
    async fn dispatch(&mut self, live: &mut Live, cut: Cut) -> Option<Ended> {
        match cut {
            // A bad run must not desynchronise the stream or drop the
            // connection: a lossy link is not an authorisation failure.
            Cut::Rejected(reason) => {
                self.metrics.frame_rejected(reason);
                log(
                    "frame-rejected",
                    &[
                        ("conn", self.id.into()),
                        ("node", self.grant.node.as_str().into()),
                        ("reason", Reject::as_str(reason).into()),
                    ],
                );
                None
            }
            Cut::Publish { key, payload } => {
                self.publish(live, key, payload);
                None
            }
            Cut::Request { id, key, body } => self.request(live, id, key, body).await,
        }
    }

    /// One request: the rate, then a slot, then the allowlist, then the
    /// mesh.
    async fn request(
        &mut self,
        live: &mut Live,
        id: u8,
        key: String,
        body: Vec<u8>,
    ) -> Option<Ended> {
        if !live.bucket.allow(self.now()) {
            self.metrics.rate_limited();
            self.metrics.request(&key, RequestResult::Denied);
            return Some(Ended::RateLimited);
        }
        // At the bound the frame **waits** rather than erroring
        // (`limits::InFlight`): an upload that was refused for being an
        // upload would be a bound nobody could use.
        while !live.in_flight.try_acquire() {
            let Some(done) = live.tasks.join_next().await else {
                // Unreachable: a slot is taken only with a task
                // dispatched and given back only when one finishes. If it
                // ever were reachable, answering in band is better than
                // either exceeding the bound or spinning for ever.
                log(
                    "in-flight-stuck",
                    &[("conn", self.id.into()), ("key", key.as_str().into())],
                );
                self.answer(live, id, Err(HandlerError::Unavailable));
                return None;
            };
            self.complete(live, done);
        }
        // The cutter decoded this key out of a frame, so it is a valid
        // `Key`; the refusal is spelled rather than unwrapped because a
        // panic in an authorisation boundary is worse than an answer.
        let Ok(parsed) = Key::new(&key) else {
            live.in_flight.release();
            self.metrics.request(&key, RequestResult::Denied);
            self.answer(live, id, Err(HandlerError::NotFound));
            return None;
        };
        if let Err(refused) = self.allow.request(parsed) {
            live.in_flight.release();
            self.metrics.request(&key, RequestResult::Denied);
            log(
                "request",
                &[
                    ("conn", self.id.into()),
                    ("subject", self.grant.subject.as_str().into()),
                    ("node", self.grant.node.as_str().into()),
                    ("key", key.as_str().into()),
                    ("id", id.into()),
                    ("decision", refused.as_str().into()),
                ],
            );
            // In band, under the page's own correlation id: the page
            // learns which key it may not ask for and the connection
            // survives. Closing here would turn one mistyped pane into a
            // lost upload.
            self.answer(live, id, Err(HandlerError::Denied));
            return None;
        }
        let node = Arc::clone(&self.node);
        let started = self.now_us();
        live.tasks.spawn(async move {
            // `key` is owned by this task, so the borrow `Key::new` takes
            // lives exactly as long as the request does.
            let result = match Key::new(&key) {
                Ok(parsed) => node.request(parsed, &body).await,
                Err(_) => Err(HandlerError::NotFound),
            };
            Completed::Request {
                id,
                key,
                result,
                started,
            }
        });
        None
    }

    /// One publication from the page: the allowlist, then the mesh.
    ///
    /// There is no correlation id on a publication, so there is nothing
    /// to answer a refusal with — it is logged and dropped. A slot is
    /// still taken, because a page that published faster than the mesh
    /// accepted would otherwise pile up tasks without a bound; at the
    /// bound a publication is dropped rather than waited for, which is
    /// what makes it different from a request.
    fn publish(&self, live: &mut Live, key: String, payload: Vec<u8>) {
        let Ok(parsed) = Key::new(&key) else { return };
        let decision = match self.allow.publish(parsed) {
            Ok(()) => "allowed",
            Err(refused) => refused.as_str(),
        };
        log(
            "publish",
            &[
                ("conn", self.id.into()),
                ("subject", self.grant.subject.as_str().into()),
                ("node", self.grant.node.as_str().into()),
                ("key", key.as_str().into()),
                ("decision", decision.into()),
            ],
        );
        if self.allow.publish(parsed).is_err() {
            return;
        }
        if !live.in_flight.try_acquire() {
            log(
                "publish-dropped",
                &[("conn", self.id.into()), ("key", key.as_str().into())],
            );
            return;
        }
        let node = Arc::clone(&self.node);
        live.tasks.spawn(async move {
            let result = match Key::new(&key) {
                Ok(parsed) => node
                    .publish(parsed, &payload)
                    .await
                    .map_err(|e| e.to_string()),
                Err(e) => Err(format!("{e:?}")),
            };
            Completed::Publish { key, result }
        });
    }

    /// One dispatched task that came back: its slot, its counters, and
    /// its answer.
    fn complete(&self, live: &mut Live, done: Result<Completed, JoinError>) {
        live.in_flight.release();
        let Ok(done) = done else {
            // Only a panic inside a dispatched task reaches here (nothing
            // aborts one). The correlation id went with it, so there is
            // nothing to answer; the page's own timeout is what notices.
            log("request-task-lost", &[("conn", self.id.into())]);
            return;
        };
        match done {
            Completed::Request {
                id,
                key,
                result,
                started,
            } => {
                let took = self.now_us().saturating_sub(started);
                self.metrics.observe(took);
                self.metrics.request(
                    &key,
                    outcome(result.as_ref().map_or_else(|e| Err(*e), |_| Ok(()))),
                );
                log(
                    "request",
                    &[
                        ("conn", self.id.into()),
                        ("subject", self.grant.subject.as_str().into()),
                        ("node", self.grant.node.as_str().into()),
                        ("key", key.as_str().into()),
                        ("id", id.into()),
                        (
                            "decision",
                            match &result {
                                Ok(_) => "ok".into(),
                                Err(e) => format!("{e:?}").into(),
                            },
                        ),
                        (
                            "micros",
                            u64::try_from(took.as_micros()).unwrap_or(u64::MAX).into(),
                        ),
                    ],
                );
                // Success or the node's own refusal, whichever it was:
                // the page is told what the node said and not a
                // flattened version of it.
                match &result {
                    Ok(body) => self.answer(live, id, Ok(body)),
                    Err(e) => self.answer(live, id, Err(*e)),
                }
            }
            Completed::Publish { key, result } => {
                if let Err(e) = result {
                    log(
                        "publish-failed",
                        &[
                            ("conn", self.id.into()),
                            ("key", key.as_str().into()),
                            ("error", e.as_str().into()),
                        ],
                    );
                }
            }
        }
    }

    /// Queues the answer to `id`.
    ///
    /// A reply too long for one frame is answered with
    /// [`HandlerError::BufferTooSmall`] rather than dropped, so the
    /// page's request does not simply hang ([`frames::response`]).
    fn answer(&self, live: &mut Live, id: u8, result: Result<&[u8], HandlerError>) {
        let framed = frames::response(id, result)
            .or_else(|_| frames::response(id, Err(HandlerError::BufferTooSmall)));
        match framed {
            Ok(bytes) => live.out.push_back(bytes),
            // Unreachable: an error frame is five bytes. Dropped rather
            // than panicked over.
            Err(_) => log("response-unframeable", &[("conn", self.id.into())]),
        }
    }

    /// One telemetry sample towards the page.
    ///
    /// The allowlist is checked again here, not only where the
    /// subscription was declared: the router may deliver a key wider than
    /// the page named (its ACL is the outer gate and knows nothing about
    /// this allowlist), and a page must see only what it was told it
    /// could.
    fn inject(&self, live: &mut Live, sample: Publication) {
        let Ok(key) = Key::new(&sample.key) else {
            self.metrics.telemetry_dropped();
            return;
        };
        if self.allow.subscribe(key).is_err() {
            return;
        }
        match frames::publication(key, &sample.payload) {
            Ok(bytes) => live.out.push_back(bytes),
            // Too long for one frame, or a key longer than a frame's one
            // byte of key length. Nobody is waiting on a publication, so
            // it is dropped and counted.
            Err(_) => self.metrics.telemetry_dropped(),
        }
    }
}

/// A session-level refusal with one of [`codes`].
fn refusal(code: &'static str, message: impl Into<String>) -> Rejection {
    Rejection {
        code,
        message: message.into(),
    }
}

/// How a request the **node** answered is counted.
///
/// Two readings that are easy to get wrong, and are not:
///
/// * [`HandlerError::Unavailable`] is a *timeout*, not an error.
///   [`crate::mesh::Mesh::request`] returns it when nothing answered,
///   which is what a timeout is from here — and `docs/wsgw.md` §8's whole
///   point is that a key the router denies and a key the node does not
///   serve both look exactly like that.
/// * [`HandlerError::Denied`] from a node is an *error*, not
///   [`RequestResult::Denied`]. That label means **this gateway**
///   refused the key before anything was sent (it is set where
///   [`crate::policy::KeyAllow::request`] is called), and folding a
///   node's own refusal into it would hide a misconfigured allowlist
///   among nodes legitimately saying no — which is the one distinction
///   somebody reading `wsgw_requests_total` after a failed deploy needs.
fn outcome(result: Result<(), HandlerError>) -> RequestResult {
    match result {
        Ok(()) => RequestResult::Ok,
        Err(HandlerError::Unavailable | HandlerError::DeadlineExceeded) => RequestResult::Timeout,
        Err(_) => RequestResult::Error,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;
    use crate::proto::codes as proto_codes;
    use middleware::loader::{Caps, PayloadStatus};
    use middleware::serial::frame::{self, Frame, FrameError, MAX_WIRE_FRAME};
    use std::collections::HashMap;
    use std::sync::Mutex;
    use tokio::sync::watch;

    const NODE: &str = "310441d265f82484";
    const OTHER: &str = "310441d265f82485";
    const WHO: &str = "op@example.test";

    fn s(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    // ---------------------------------------------------------------
    // The clock the test moves by hand. No `tokio::time`, no sleeps, no
    // margins: a bound tested against a real timer is a bound tested
    // against the test machine's load.
    // ---------------------------------------------------------------

    #[derive(Clone)]
    struct TestClock {
        tx: Arc<watch::Sender<Duration>>,
    }

    impl TestClock {
        fn new(at: Duration) -> TestClock {
            let (tx, _) = watch::channel(at);
            TestClock { tx: Arc::new(tx) }
        }

        fn set(&self, at: Duration) {
            self.tx.send_replace(at);
        }
    }

    impl Clock for TestClock {
        fn now_ms(&self) -> u64 {
            u64::try_from(self.tx.borrow().as_millis()).unwrap_or(u64::MAX)
        }

        async fn sleep_until_ms(&self, deadline_ms: u64) {
            let mut rx = self.tx.subscribe();
            loop {
                // `borrow_and_update` marks this reading seen, so a `set`
                // between the check and the wait cannot be lost.
                if u64::try_from(rx.borrow_and_update().as_millis()).unwrap_or(u64::MAX)
                    >= deadline_ms
                {
                    return;
                }
                if rx.changed().await.is_err() {
                    std::future::pending::<()>().await;
                }
            }
        }

        fn now_us(&self) -> u64 {
            u64::try_from(self.tx.borrow().as_micros()).unwrap_or(u64::MAX)
        }
    }

    // ---------------------------------------------------------------
    // The socket: a script in, a transcript out.
    // ---------------------------------------------------------------

    /// One scripted thing the page does.
    enum Step {
        Text(String),
        Binary(Vec<u8>),
        Closed,
        /// Move the clock to this reading and carry on to the next step.
        Advance(Duration),
        /// The socket fails.
        Fails(&'static str),
    }

    /// What the gateway wrote.
    #[derive(Debug, Clone, PartialEq, Eq)]
    enum Sent {
        Text(String),
        Binary(Vec<u8>),
    }

    struct FakeSocket {
        steps: VecDeque<Step>,
        clock: TestClock,
        sent: Arc<Mutex<Vec<Sent>>>,
    }

    impl FakeSocket {
        fn new(clock: &TestClock, steps: Vec<Step>) -> (FakeSocket, Arc<Mutex<Vec<Sent>>>) {
            let sent = Arc::new(Mutex::new(Vec::new()));
            (
                FakeSocket {
                    steps: steps.into(),
                    clock: clock.clone(),
                    sent: Arc::clone(&sent),
                },
                sent,
            )
        }
    }

    impl Socket for FakeSocket {
        type Error = String;

        async fn recv(&mut self) -> Result<Incoming, String> {
            loop {
                // A real socket read goes to the kernel and is never
                // ready before a task that has already finished on this
                // runtime. Yielding models that, and it is what makes
                // these tests deterministic rather than dependent on the
                // order the runtime happened to poll two ready branches:
                // work in hand always completes before the next message
                // is read. Cancel-safe — there is nothing to lose in a
                // yield.
                tokio::task::yield_now().await;
                match self.steps.pop_front() {
                    Some(Step::Text(t)) => return Ok(Incoming::Text(t)),
                    Some(Step::Binary(b)) => return Ok(Incoming::Binary(b)),
                    Some(Step::Closed) => return Ok(Incoming::Closed),
                    Some(Step::Fails(e)) => return Err(e.to_owned()),
                    Some(Step::Advance(at)) => self.clock.set(at),
                    // The page says nothing more, ever. Cancel-safe:
                    // there is nothing here to lose.
                    None => std::future::pending::<()>().await,
                }
            }
        }

        async fn send_text(&mut self, text: String) -> Result<(), String> {
            self.sent.lock().expect("lock").push(Sent::Text(text));
            Ok(())
        }

        async fn send_binary(&mut self, bytes: Vec<u8>) -> Result<(), String> {
            self.sent.lock().expect("lock").push(Sent::Binary(bytes));
            Ok(())
        }
    }

    // ---------------------------------------------------------------
    // The node: a map from key to answer.
    // ---------------------------------------------------------------

    /// What the fake node was asked or told, as `(key, bytes)`.
    type Seen = Arc<Mutex<Vec<(String, Vec<u8>)>>>;

    struct FakeNode {
        answers: HashMap<String, Result<Vec<u8>, HandlerError>>,
        asked: Seen,
        published: Seen,
    }

    impl FakeNode {
        fn new() -> FakeNode {
            let mut answers = HashMap::new();
            answers.insert("sys/info".to_owned(), Ok(info_body(ABI)));
            FakeNode {
                answers,
                asked: Arc::new(Mutex::new(Vec::new())),
                published: Arc::new(Mutex::new(Vec::new())),
            }
        }

        fn answering(mut self, key: &str, answer: Result<Vec<u8>, HandlerError>) -> FakeNode {
            self.answers.insert(key.to_owned(), answer);
            self
        }
    }

    impl NodeLink for FakeNode {
        type PublishError = String;

        async fn request(&self, key: Key<'_>, body: &[u8]) -> Result<Vec<u8>, HandlerError> {
            self.asked
                .lock()
                .expect("lock")
                .push((key.as_str().to_owned(), body.to_vec()));
            self.answers
                .get(key.as_str())
                .cloned()
                .unwrap_or(Err(HandlerError::Unavailable))
        }

        async fn publish(&self, key: Key<'_>, payload: &[u8]) -> Result<(), String> {
            self.published
                .lock()
                .expect("lock")
                .push((key.as_str().to_owned(), payload.to_vec()));
            Ok(())
        }
    }

    /// The ABI the fake node reports: the product's own, pinned so a
    /// change in `wasm_abi` shows up here rather than in a page.
    const ABI: u16 = middleware::wasm_abi::ABI_VERSION;

    fn info_body(abi: u16) -> Vec<u8> {
        let info = DeviceInfo {
            abi_version: abi,
            capacity: 258_048,
            status: PayloadStatus::Stopped,
            chip: "posix",
            firmware: "test",
            node: None,
            caps: Caps::NONE,
        };
        let mut out = vec![0u8; 128];
        let n = info.encode(&mut out).expect("encodes");
        out.truncate(n);
        out
    }

    // ---------------------------------------------------------------
    // Wire helpers, the page's end.
    // ---------------------------------------------------------------

    fn request_wire(id: u8, key: &str, body: &[u8]) -> Vec<u8> {
        let mut scratch = [0u8; middleware::serial::frame::MAX_RAW_FRAME];
        let mut out = [0u8; MAX_WIRE_FRAME];
        let n = frame::encode(
            &Frame::Request {
                id,
                key: Key::new(key).expect("a key"),
                payload: body,
            },
            &mut scratch,
            &mut out,
        )
        .expect("encodes");
        out[..n].to_vec()
    }

    fn publish_wire(key: &str, payload: &[u8]) -> Vec<u8> {
        crate::frames::publication(Key::new(key).expect("a key"), payload).expect("encodes")
    }

    /// What the page makes of one frame the gateway wrote.
    #[derive(Debug, PartialEq, Eq)]
    enum Back {
        Response {
            id: u8,
            result: Result<Vec<u8>, HandlerError>,
        },
        Publish {
            key: String,
            payload: Vec<u8>,
        },
    }

    fn decode_back(bytes: &[u8]) -> Result<Back, FrameError> {
        let n = bytes.len().saturating_sub(1);
        let mut buf = bytes[..n].to_vec();
        Ok(match frame::decode_wire(&mut buf)? {
            Frame::Response { id, result } => Back::Response {
                id,
                result: result.map(<[u8]>::to_vec),
            },
            Frame::Publish { key, payload } => Back::Publish {
                key: key.as_str().to_owned(),
                payload: payload.to_vec(),
            },
            Frame::Request { .. } => panic!("the gateway does not send requests to a page"),
        })
    }

    /// The envelopes and the frames the gateway wrote, split apart.
    fn envelopes(sent: &[Sent]) -> Vec<String> {
        sent.iter()
            .filter_map(|s| match s {
                Sent::Text(t) => Some(t.clone()),
                Sent::Binary(_) => None,
            })
            .collect()
    }

    fn frames_back(sent: &[Sent]) -> Vec<Back> {
        sent.iter()
            .filter_map(|s| match s {
                Sent::Binary(b) => Some(decode_back(b).expect("the gateway wrote a frame")),
                Sent::Text(_) => None,
            })
            .collect()
    }

    /// The value of the one `/metrics` sample line starting with
    /// `prefix` (the same helper `metrics`'s own tests use).
    fn sample(m: &Metrics, prefix: &str) -> u64 {
        let text = m.to_string();
        let line = text
            .lines()
            .find(|l| l.starts_with(prefix))
            .unwrap_or_else(|| panic!("no sample {prefix:?} in\n{text}"));
        line.rsplit(' ')
            .next()
            .and_then(|v| v.parse().ok())
            .unwrap_or_else(|| panic!("{line:?} does not end in a number"))
    }

    // ---------------------------------------------------------------
    // The rig.
    // ---------------------------------------------------------------

    fn grant(node: &str, deadline: Duration) -> Grant {
        Grant {
            subject: WHO.to_owned(),
            node: node.to_owned(),
            session_deadline: deadline,
        }
    }

    fn hello(node: &str) -> Step {
        Step::Text(format!(r#"{{"v":1,"hello":{{"node":"{node}"}}}}"#))
    }

    struct Outcome {
        ended: Ended,
        sent: Vec<Sent>,
        metrics: Arc<Metrics>,
        node: Arc<FakeNode>,
    }

    /// Runs one session to its end. `now` is the clock's origin, and the
    /// script is the only thing that moves it.
    async fn run(
        allow: &KeyAllow,
        grant: &Grant,
        node: FakeNode,
        steps: Vec<Step>,
        now: Duration,
        telemetry: Vec<Publication>,
    ) -> Outcome {
        let clock = TestClock::new(now);
        let (socket, sent) = FakeSocket::new(&clock, steps);
        let metrics = Arc::new(Metrics::new(allow.keys().map(str::to_owned)));
        let limits = Limits::new();
        let (tx, rx) = telemetry_channel(&limits, Arc::clone(&metrics));
        for sample in telemetry {
            tx.offer(sample);
        }
        // Dropped, so the session's telemetry branch completes once the
        // queued samples are drained rather than waiting for ever.
        drop(tx);
        let node = Arc::new(node);
        let session = Session::new(
            socket,
            clock,
            Arc::clone(&node),
            grant,
            allow,
            Arc::clone(&metrics),
            limits,
            rx,
            7,
        );
        let (_socket, ended) = session.run().await;
        let sent = sent.lock().expect("lock").clone();
        Outcome {
            ended,
            sent,
            metrics,
            node,
        }
    }

    // ---------------------------------------------------------------
    // The tests.
    // ---------------------------------------------------------------

    #[tokio::test]
    async fn the_happy_handshake_answers_ready_with_the_node_s_own_abi_and_the_allowlist() {
        let allow = KeyAllow::default();
        let g = grant(NODE, s(900));
        let out = run(
            &allow,
            &g,
            FakeNode::new(),
            vec![hello(NODE), Step::Closed],
            Duration::ZERO,
            Vec::new(),
        )
        .await;
        assert_eq!(out.ended, Ended::Closed);
        assert_eq!(out.ended.close_code(), 1000);
        assert_eq!(out.ended.as_str(), "closed");
        // The ABI is the node's, asked for and not invented.
        assert_eq!(ABI, 10);
        assert_eq!(
            envelopes(&out.sent),
            vec![format!(
                r#"{{"v":1,"ready":{{"node":"{NODE}","abi":10,"keys":[{}],"telemetry":[{}]}}}}"#,
                allow
                    .keys()
                    .map(|k| format!("\"{k}\""))
                    .collect::<Vec<_>>()
                    .join(","),
                allow
                    .telemetry()
                    .map(|k| format!("\"{k}\""))
                    .collect::<Vec<_>>()
                    .join(",")
            )],
            "one ready envelope and nothing else"
        );
        assert_eq!(frames_back(&out.sent), Vec::new());
        // It asked the node, once, on `sys/info`, with an empty body.
        assert_eq!(
            *out.node.asked.lock().expect("lock"),
            vec![("sys/info".to_owned(), Vec::new())]
        );
        assert_eq!(sample(&out.metrics, "wsgw_sessions_open "), 0);
        assert_eq!(
            sample(
                &out.metrics,
                "wsgw_requests_total{key=\"sys/info\",result=\"ok\"} "
            ),
            1
        );
    }

    #[tokio::test]
    async fn a_hello_naming_another_node_than_the_ticket_is_refused() {
        let allow = KeyAllow::default();
        // The ticket was minted for NODE; the page says OTHER.
        let g = grant(NODE, s(900));
        let out = run(
            &allow,
            &g,
            FakeNode::new(),
            vec![hello(OTHER)],
            Duration::ZERO,
            Vec::new(),
        )
        .await;
        assert_eq!(
            out.ended,
            Ended::Refused(Rejection {
                code: codes::WRONG_NODE,
                message: "this ticket was minted for another node".to_owned(),
            })
        );
        assert_eq!(out.ended.as_str(), "wrong-node");
        assert_eq!(out.ended.close_code(), 1002);
        assert_eq!(
            envelopes(&out.sent),
            vec![
                r#"{"v":1,"error":{"code":"wrong-node","message":"this ticket was minted for another node"}}"#
                    .to_owned()
            ]
        );
        // And the node was never asked anything: the refusal is before
        // the mesh, not after it.
        assert!(out.node.asked.lock().expect("lock").is_empty());
        // The same label the ticket store uses for the same mistake.
        assert_eq!(codes::WRONG_NODE, crate::ticket::Reject::WrongNode.as_str());
    }

    #[tokio::test]
    async fn an_unsupported_version_is_refused_as_one_before_any_frame_is_read() {
        let allow = KeyAllow::default();
        let g = grant(NODE, s(900));
        let out = run(
            &allow,
            &g,
            FakeNode::new(),
            vec![
                Step::Text(format!(r#"{{"v":2,"hello":{{"node":"{NODE}"}}}}"#)),
                // Never reached: the session is over.
                Step::Binary(request_wire(1, "sys/info", b"")),
            ],
            Duration::ZERO,
            Vec::new(),
        )
        .await;
        let Ended::Refused(r) = &out.ended else {
            panic!("expected a refusal, got {:?}", out.ended)
        };
        assert_eq!(r.code, proto_codes::UNSUPPORTED_VERSION);
        assert_eq!(out.ended.close_code(), 1002);
        assert_eq!(
            envelopes(&out.sent),
            vec![
                r#"{"v":1,"error":{"code":"unsupported-version","message":"this gateway speaks envelope v1 only"}}"#
                    .to_owned()
            ]
        );
        assert_eq!(frames_back(&out.sent), Vec::new());
        assert!(out.node.asked.lock().expect("lock").is_empty());
    }

    #[tokio::test]
    async fn a_node_that_will_not_say_its_abi_is_said_so_rather_than_given_a_number() {
        let allow = KeyAllow::default();
        let g = grant(NODE, s(900));
        let out = run(
            &allow,
            &g,
            FakeNode::new().answering("sys/info", Err(HandlerError::Unavailable)),
            vec![hello(NODE)],
            Duration::ZERO,
            Vec::new(),
        )
        .await;
        let Ended::Refused(r) = &out.ended else {
            panic!("expected a refusal, got {:?}", out.ended)
        };
        assert_eq!(r.code, codes::NO_ABI);
        // The message names the key and both things that could be
        // refusing it: the two gates are silent (docs/wsgw.md §8).
        assert!(r.message.contains("sys/info"), "{}", r.message);
        assert!(r.message.contains("ACL"), "{}", r.message);
        let text = envelopes(&out.sent);
        assert_eq!(text.len(), 1);
        assert!(text[0].contains(r#""code":"no-abi""#), "{}", text[0]);
        // Counted as a timeout rather than an error: nothing answered.
        assert_eq!(
            sample(
                &out.metrics,
                "wsgw_requests_total{key=\"sys/info\",result=\"timeout\"} "
            ),
            1
        );
        // And an answer that is not a DeviceInfo is the same refusal.
        let out = run(
            &allow,
            &g,
            FakeNode::new().answering("sys/info", Ok(b"nonsense".to_vec())),
            vec![hello(NODE)],
            Duration::ZERO,
            Vec::new(),
        )
        .await;
        let Ended::Refused(r) = &out.ended else {
            panic!("expected a refusal, got {:?}", out.ended)
        };
        assert_eq!(r.code, codes::NO_ABI);
        assert!(r.message.contains("DeviceInfo"), "{}", r.message);
    }

    #[tokio::test]
    async fn a_key_the_allowlist_refuses_is_answered_in_band_and_the_connection_survives() {
        let allow = KeyAllow::default();
        let g = grant(NODE, s(900));
        let out = run(
            &allow,
            &g,
            // `sys/peers` is a real key a node serves and this gateway
            // deliberately does not offer.
            FakeNode::new().answering("sys/peers", Ok(b"should never be asked".to_vec())),
            vec![
                hello(NODE),
                Step::Binary(request_wire(3, "sys/peers", b"")),
                Step::Binary(request_wire(4, "sys/info", b"")),
                Step::Closed,
            ],
            Duration::ZERO,
            Vec::new(),
        )
        .await;
        assert_eq!(out.ended, Ended::Closed, "the connection survived");
        assert_eq!(
            frames_back(&out.sent),
            vec![
                Back::Response {
                    id: 3,
                    result: Err(HandlerError::Denied),
                },
                Back::Response {
                    id: 4,
                    result: Ok(info_body(ABI)),
                },
            ],
            "the refusal is in band, under the page's own id, and the next request still works"
        );
        // Refused before the mesh: the node saw only `sys/info`, twice
        // (the handshake's and the page's).
        let asked: Vec<String> = out
            .node
            .asked
            .lock()
            .expect("lock")
            .iter()
            .map(|(k, _)| k.clone())
            .collect();
        assert_eq!(asked, vec!["sys/info".to_owned(), "sys/info".to_owned()]);
        assert_eq!(
            sample(
                &out.metrics,
                "wsgw_requests_total{key=\"<other>\",result=\"denied\"} "
            ),
            1,
            "a key this gateway was not configured for gets no time series of its own"
        );
    }

    #[tokio::test]
    async fn a_message_over_the_bound_closes_the_connection() {
        let allow = KeyAllow::default();
        let g = grant(NODE, s(900));
        let over = vec![0x41u8; Limits::MAX_MESSAGE_BYTES + 1];
        let out = run(
            &allow,
            &g,
            FakeNode::new(),
            vec![
                hello(NODE),
                Step::Binary(over),
                // Never read.
                Step::Binary(request_wire(1, "sys/info", b"")),
            ],
            Duration::ZERO,
            Vec::new(),
        )
        .await;
        let Ended::Protocol(r) = &out.ended else {
            panic!("expected a protocol error, got {:?}", out.ended)
        };
        assert_eq!(r.code, codes::MESSAGE_TOO_LONG);
        assert!(r.message.contains("65536"), "{}", r.message);
        assert_eq!(out.ended.close_code(), 1002);
        // Nothing of the message is quoted back.
        assert!(!r.message.contains('A'), "{}", r.message);
        assert_eq!(frames_back(&out.sent), Vec::new());
        // And exactly the bound is not over it: the same message one byte
        // shorter is read (and is simply not a frame).
        let at = vec![0x41u8; Limits::MAX_MESSAGE_BYTES];
        let out = run(
            &allow,
            &g,
            FakeNode::new(),
            vec![hello(NODE), Step::Binary(at), Step::Closed],
            Duration::ZERO,
            Vec::new(),
        )
        .await;
        assert_eq!(out.ended, Ended::Closed);
    }

    #[tokio::test]
    async fn a_rejected_run_is_counted_and_the_next_good_frame_is_still_decoded() {
        let allow = KeyAllow::default();
        let g = grant(NODE, s(900));
        // An over-long run, its delimiter, then a real request -- in one
        // message, so the recovery is inside one `feed`.
        let mut stream = vec![0x41u8; MAX_WIRE_FRAME + 1];
        stream.push(0);
        stream.extend_from_slice(&request_wire(9, "sys/info", b""));
        let out = run(
            &allow,
            &g,
            FakeNode::new(),
            vec![hello(NODE), Step::Binary(stream), Step::Closed],
            Duration::ZERO,
            Vec::new(),
        )
        .await;
        assert_eq!(out.ended, Ended::Closed, "a bad run is not a closed socket");
        assert_eq!(
            frames_back(&out.sent),
            vec![Back::Response {
                id: 9,
                result: Ok(info_body(ABI)),
            }],
            "a bad run must not desynchronise the stream"
        );
        assert_eq!(
            sample(
                &out.metrics,
                "wsgw_frames_rejected_total{reason=\"too-long\"} "
            ),
            1
        );
        assert_eq!(
            sample(
                &out.metrics,
                "wsgw_frames_rejected_total{reason=\"undecodable\"} "
            ),
            0
        );
        // A response from the page is nobody's answer, and is the same
        // kind of non-event.
        let out = run(
            &allow,
            &g,
            FakeNode::new(),
            vec![
                hello(NODE),
                Step::Binary(frames::response(1, Ok(b"i am a node")).expect("encodes")),
                Step::Binary(request_wire(2, "sys/info", b"")),
                Step::Closed,
            ],
            Duration::ZERO,
            Vec::new(),
        )
        .await;
        assert_eq!(out.ended, Ended::Closed);
        assert_eq!(
            sample(
                &out.metrics,
                "wsgw_frames_rejected_total{reason=\"not-a-request\"} "
            ),
            1
        );
        assert_eq!(frames_back(&out.sent).len(), 1, "only the real request");
    }

    #[tokio::test]
    async fn the_idle_deadline_ends_the_session_at_the_boundary() {
        let allow = KeyAllow::default();
        // A session deadline far away, so only the idle clock can fire.
        let g = grant(NODE, s(3600));
        let out = run(
            &allow,
            &g,
            FakeNode::new(),
            vec![
                hello(NODE),
                // One nanosecond short of the limit, then exactly it.
                Step::Advance(Limits::IDLE - Duration::from_nanos(1)),
                Step::Advance(Limits::IDLE),
            ],
            Duration::ZERO,
            Vec::new(),
        )
        .await;
        assert_eq!(out.ended, Ended::Idle);
        assert_eq!(out.ended.as_str(), "idle");
        assert_eq!(out.ended.close_code(), 1000);
        assert_eq!(
            envelopes(&out.sent).last().map(String::as_str),
            Some(r#"{"v":1,"error":{"code":"idle","message":"no inbound message for 60 s"}}"#)
        );
        // An inbound message resets it: the same clock readings with a
        // frame in between do not end the session.
        let out = run(
            &allow,
            &g,
            FakeNode::new(),
            vec![
                hello(NODE),
                Step::Advance(Limits::IDLE - Duration::from_nanos(1)),
                Step::Binary(request_wire(1, "sys/info", b"")),
                Step::Closed,
            ],
            Duration::ZERO,
            Vec::new(),
        )
        .await;
        assert_eq!(out.ended, Ended::Closed);
    }

    #[tokio::test]
    async fn the_session_deadline_ends_the_session_however_busy_the_page_is() {
        let allow = KeyAllow::default();
        // The token's expiry, carried through the ticket. Shorter than
        // `Limits::IDLE`, so that what ends this session can only be the
        // session deadline: the page is busy throughout and its idle
        // clock is reset by every frame.
        let g = grant(NODE, s(30));
        assert!(
            s(30) < Limits::IDLE,
            "the idle clock must not be what fires"
        );
        let out = run(
            &allow,
            &g,
            FakeNode::new(),
            vec![
                hello(NODE),
                Step::Binary(request_wire(1, "sys/info", b"")),
                Step::Advance(s(29)),
                Step::Binary(request_wire(2, "sys/info", b"")),
                // One second more and the token's authority is gone,
                // however much the page still wants to say.
                Step::Advance(s(30)),
            ],
            Duration::ZERO,
            Vec::new(),
        )
        .await;
        assert_eq!(out.ended, Ended::Expired);
        assert_eq!(out.ended.as_str(), "session-expired");
        assert_eq!(out.ended.close_code(), 1000);
        let last = envelopes(&out.sent).last().cloned().expect("an envelope");
        assert!(last.contains(r#""code":"session-expired""#), "{last}");
        // Both requests inside the window were answered; the deadline is
        // the end, not a lost answer.
        let ids: Vec<u8> = frames_back(&out.sent)
            .into_iter()
            .map(|b| match b {
                Back::Response { id, .. } => id,
                Back::Publish { .. } => panic!("no publications here"),
            })
            .collect();
        assert_eq!(ids, vec![1, 2]);

        // And a deadline already past forwards nothing at all, however
        // much the page sends: the check is before the frame is read.
        let out = run(
            &allow,
            &grant(NODE, Duration::ZERO),
            FakeNode::new(),
            vec![
                hello(NODE),
                Step::Binary(request_wire(1, "sys/info", b"")),
                Step::Closed,
            ],
            Duration::ZERO,
            Vec::new(),
        )
        .await;
        assert_eq!(out.ended, Ended::Expired);
        assert_eq!(frames_back(&out.sent), Vec::new());
    }

    #[tokio::test]
    async fn a_text_message_after_ready_is_a_protocol_error() {
        let allow = KeyAllow::default();
        let g = grant(NODE, s(900));
        let out = run(
            &allow,
            &g,
            FakeNode::new(),
            vec![
                hello(NODE),
                // Even a well-formed envelope: there is no second
                // envelope in this protocol.
                hello(NODE),
            ],
            Duration::ZERO,
            Vec::new(),
        )
        .await;
        let Ended::Protocol(r) = &out.ended else {
            panic!("expected a protocol error, got {:?}", out.ended)
        };
        assert_eq!(r.code, codes::TEXT_AFTER_READY);
        assert_eq!(out.ended.close_code(), 1002);
        assert_eq!(
            envelopes(&out.sent).last().map(String::as_str),
            Some(
                r#"{"v":1,"error":{"code":"text-after-ready","message":"nothing in this protocol is text after ready"}}"#
            )
        );
    }

    #[tokio::test]
    async fn over_the_rate_the_connection_closes_and_is_counted() {
        let allow = KeyAllow::default();
        let g = grant(NODE, s(3600));
        // One message holding a burst and one more, all in the same
        // instant: the bucket grants `BURST` and refuses the next.
        let mut flood = Vec::new();
        for i in 0..=Limits::BURST {
            flood.extend_from_slice(&request_wire((i % 256) as u8, "sys/info", b""));
        }
        let out = run(
            &allow,
            &g,
            FakeNode::new(),
            vec![hello(NODE), Step::Binary(flood)],
            Duration::ZERO,
            Vec::new(),
        )
        .await;
        assert_eq!(out.ended, Ended::RateLimited);
        assert_eq!(out.ended.as_str(), "rate-limited");
        assert_eq!(out.ended.close_code(), 1008);
        assert_eq!(sample(&out.metrics, "wsgw_rate_limited_total "), 1);
        let last = envelopes(&out.sent).last().cloned().expect("an envelope");
        assert!(last.contains(r#""code":"rate-limited""#), "{last}");
        // Exactly the burst gets through, and it is more than one: the
        // requests ran concurrently rather than one per turn.
        assert!(
            out.node.asked.lock().expect("lock").len() > 1,
            "requests are concurrent, not serialised"
        );
    }

    #[tokio::test]
    async fn telemetry_is_framed_towards_the_page_only_where_the_allowlist_named_it() {
        let allow =
            KeyAllow::new([loader_keys::INFO], [Key::from_static("app/robot")]).expect("a list");
        let g = grant(NODE, s(3600));
        let out = run(
            &allow,
            &g,
            FakeNode::new(),
            vec![hello(NODE), Step::Closed],
            Duration::ZERO,
            vec![
                Publication {
                    key: "app/robot/pose".to_owned(),
                    payload: vec![1, 2, 3],
                },
                // Delivered by a router whose ACL is wider than this
                // allowlist: the page must not see it.
                Publication {
                    key: "app/other/x".to_owned(),
                    payload: vec![9],
                },
            ],
        )
        .await;
        assert_eq!(out.ended, Ended::Closed);
        assert_eq!(
            frames_back(&out.sent),
            vec![Back::Publish {
                key: "app/robot/pose".to_owned(),
                payload: vec![1, 2, 3],
            }]
        );
    }

    #[tokio::test]
    async fn a_publication_from_the_page_is_gated_and_then_forwarded() {
        let allow =
            KeyAllow::new([loader_keys::INFO], [Key::from_static("app/robot")]).expect("a list");
        let g = grant(NODE, s(3600));
        let out = run(
            &allow,
            &g,
            FakeNode::new(),
            vec![
                hello(NODE),
                Step::Binary(publish_wire("app/robot/goal", b"\x01")),
                Step::Binary(publish_wire("app/other/goal", b"\x02")),
                Step::Binary(request_wire(1, "sys/info", b"")),
                Step::Closed,
            ],
            Duration::ZERO,
            Vec::new(),
        )
        .await;
        assert_eq!(out.ended, Ended::Closed);
        assert_eq!(
            *out.node.published.lock().expect("lock"),
            vec![("app/robot/goal".to_owned(), vec![1])],
            "a page publishes exactly where it may read, and nowhere else"
        );
    }

    #[tokio::test]
    async fn the_outbound_queue_drops_the_newest_publication_and_counts_it() {
        let metrics = Arc::new(Metrics::default());
        let limits = Limits::new();
        let (tx, rx) = telemetry_channel(&limits, Arc::clone(&metrics));
        for i in 0..Limits::OUTBOUND_QUEUE {
            assert!(
                tx.offer(Publication {
                    key: "app/telemetry/x".to_owned(),
                    payload: vec![u8::try_from(i % 256).unwrap_or(0)],
                }),
                "sample {i} of the queue"
            );
        }
        assert_eq!(sample(&metrics, "wsgw_telemetry_dropped_total "), 0);
        // The 65th is dropped, not buffered.
        assert!(!tx.offer(Publication {
            key: "app/telemetry/x".to_owned(),
            payload: vec![0],
        }));
        assert_eq!(sample(&metrics, "wsgw_telemetry_dropped_total "), 1);
        assert!(!tx.is_closed());
        drop(rx);
        // A session that has ended is not a drop worth counting.
        assert!(!tx.offer(Publication {
            key: "app/telemetry/x".to_owned(),
            payload: vec![0],
        }));
        assert_eq!(sample(&metrics, "wsgw_telemetry_dropped_total "), 1);
        assert!(tx.is_closed());
    }

    #[tokio::test]
    async fn no_hello_within_the_handshake_window_is_refused() {
        let allow = KeyAllow::default();
        let g = grant(NODE, s(3600));
        let out = run(
            &allow,
            &g,
            FakeNode::new(),
            vec![Step::Advance(Limits::HANDSHAKE)],
            Duration::ZERO,
            Vec::new(),
        )
        .await;
        let Ended::Refused(r) = &out.ended else {
            panic!("expected a refusal, got {:?}", out.ended)
        };
        assert_eq!(r.code, codes::HANDSHAKE_TIMEOUT);
        assert!(r.message.contains('5'), "{}", r.message);
        // Frames before the handshake are not frames.
        let out = run(
            &allow,
            &g,
            FakeNode::new(),
            vec![Step::Binary(request_wire(1, "sys/info", b""))],
            Duration::ZERO,
            Vec::new(),
        )
        .await;
        let Ended::Refused(r) = &out.ended else {
            panic!("expected a refusal, got {:?}", out.ended)
        };
        assert_eq!(r.code, codes::BINARY_BEFORE_HELLO);
    }

    #[tokio::test]
    async fn a_socket_that_fails_ends_the_session_without_pretending_to_say_why() {
        let allow = KeyAllow::default();
        let g = grant(NODE, s(3600));
        let out = run(
            &allow,
            &g,
            FakeNode::new(),
            vec![hello(NODE), Step::Fails("connection reset")],
            Duration::ZERO,
            Vec::new(),
        )
        .await;
        assert_eq!(out.ended, Ended::Transport("connection reset".to_owned()));
        assert_eq!(out.ended.close_code(), 1011);
        assert_eq!(out.ended.to_server(), None);
        // Only the `ready` envelope was ever written.
        assert_eq!(envelopes(&out.sent).len(), 1);
    }

    #[tokio::test]
    async fn the_node_s_own_refusal_reaches_the_page_as_itself() {
        let allow = KeyAllow::default();
        let g = grant(NODE, s(3600));
        let out = run(
            &allow,
            &g,
            FakeNode::new().answering("sys/loader/commit", Err(HandlerError::Denied)),
            vec![
                hello(NODE),
                Step::Binary(request_wire(5, "sys/loader/commit", b"a signature")),
                Step::Binary(request_wire(6, "sys/payload/binding", b"")),
                Step::Closed,
            ],
            Duration::ZERO,
            Vec::new(),
        )
        .await;
        assert_eq!(out.ended, Ended::Closed);
        assert_eq!(
            frames_back(&out.sent),
            vec![
                // The node refused it; that is not this gateway's
                // refusal and is not reported as one.
                Back::Response {
                    id: 5,
                    result: Err(HandlerError::Denied),
                },
                // Nothing answered: a key the ACL permits and the node
                // declares no responder for (docs/wsgw.md §8).
                Back::Response {
                    id: 6,
                    result: Err(HandlerError::Unavailable),
                },
            ]
        );
        // The signature bytes went through opaque and unaltered.
        assert_eq!(
            *out.node.asked.lock().expect("lock").get(1).expect("asked"),
            ("sys/loader/commit".to_owned(), b"a signature".to_vec())
        );
        assert_eq!(
            sample(
                &out.metrics,
                "wsgw_requests_total{key=\"sys/loader/commit\",result=\"error\"} "
            ),
            1
        );
        assert_eq!(
            sample(
                &out.metrics,
                "wsgw_requests_total{key=\"sys/payload/binding\",result=\"timeout\"} "
            ),
            1
        );
    }

    #[tokio::test]
    async fn requests_are_concurrent_up_to_the_in_flight_bound() {
        let allow = KeyAllow::default();
        let g = grant(NODE, s(3600));
        // Twice the bound in one message. All of them are answered, and
        // the counter never exceeds the bound (a `FakeNode` answers at
        // once, so the proof that it is bounded is in `limits`; what is
        // proved here is that none is lost and the ids are preserved).
        let mut batch = Vec::new();
        for id in 0..2 * u8::try_from(Limits::IN_FLIGHT).unwrap_or(8) {
            batch.extend_from_slice(&request_wire(id, "sys/loader/chunk", b"chunk"));
        }
        let out = run(
            &allow,
            &g,
            FakeNode::new().answering("sys/loader/chunk", Ok(b"ok".to_vec())),
            vec![hello(NODE), Step::Binary(batch), Step::Closed],
            Duration::ZERO,
            Vec::new(),
        )
        .await;
        assert_eq!(out.ended, Ended::Closed);
        let mut ids: Vec<u8> = frames_back(&out.sent)
            .into_iter()
            .map(|b| match b {
                Back::Response { id, .. } => id,
                Back::Publish { .. } => panic!("no publications here"),
            })
            .collect();
        ids.sort_unstable();
        assert_eq!(ids, (0..16).collect::<Vec<u8>>(), "every id answered once");
        assert_eq!(
            sample(
                &out.metrics,
                "wsgw_requests_total{key=\"sys/loader/chunk\",result=\"ok\"} "
            ),
            16
        );
    }

    #[test]
    fn every_ending_has_its_own_label_close_code_and_envelope() {
        let table: Vec<(Ended, &str, u16, bool)> = vec![
            (
                Ended::Refused(refusal(codes::WRONG_NODE, "x")),
                "wrong-node",
                1002,
                true,
            ),
            (
                Ended::Protocol(refusal(codes::TEXT_AFTER_READY, "x")),
                "text-after-ready",
                1002,
                true,
            ),
            (Ended::RateLimited, "rate-limited", 1008, true),
            (Ended::Idle, "idle", 1000, true),
            (Ended::Expired, "session-expired", 1000, true),
            (Ended::Closed, "closed", 1000, false),
            (Ended::Transport("e".to_owned()), "transport", 1011, false),
        ];
        for (ended, label, close, has_envelope) in &table {
            assert_eq!(ended.as_str(), *label);
            assert_eq!(ended.close_code(), *close, "{label}");
            assert_eq!(ended.to_server().is_some(), *has_envelope, "{label}");
            if let Some(message) = ended.to_server() {
                let text = encode_server(&message);
                assert!(text.contains(label), "{text}");
                assert!(text.starts_with(r#"{"v":1,"error":{"code":"#), "{text}");
            }
        }
        // A message-too-long refusal closes with 1009, not 1002: that is
        // `proto::Rejection`'s rule and this one borrows it.
        let too_long = Ended::Protocol(Rejection {
            code: proto_codes::TOO_LONG,
            message: "x".to_owned(),
        });
        assert_eq!(too_long.close_code(), 1009);
        // Every label is distinct.
        let mut labels: Vec<&str> = table.iter().map(|(_, l, _, _)| *l).collect();
        let n = labels.len();
        labels.sort_unstable();
        labels.dedup();
        assert_eq!(labels.len(), n);
    }

    #[test]
    fn a_log_line_is_one_json_object_and_carries_nothing_a_page_sent() {
        let line = log_line(
            "request",
            &[
                ("conn", 7.into()),
                ("subject", WHO.into()),
                ("node", NODE.into()),
                ("key", "sys/loader/commit".into()),
                ("decision", "not-listed".into()),
            ],
        );
        let parsed: serde_json::Value = serde_json::from_str(&line).expect("one JSON object");
        assert_eq!(parsed["event"], "request");
        assert_eq!(parsed["conn"], 7);
        assert_eq!(parsed["subject"], WHO);
        assert_eq!(parsed["node"], NODE);
        assert_eq!(parsed["key"], "sys/loader/commit");
        assert_eq!(parsed["decision"], "not-listed");
        assert!(!line.contains('\n'), "one object per line: {line}");
        // The five members and nothing else: a log line grows by someone
        // deciding to grow it.
        assert_eq!(parsed.as_object().map(serde_json::Map::len), Some(6));
    }

    #[test]
    fn the_outcome_label_tells_a_refusal_apart_from_an_absence() {
        assert_eq!(outcome(Ok(())), RequestResult::Ok);
        // The two "nothing answered" shapes, which is what a reader needs
        // told apart from "the node said no".
        assert_eq!(
            outcome(Err(HandlerError::Unavailable)),
            RequestResult::Timeout
        );
        assert_eq!(
            outcome(Err(HandlerError::DeadlineExceeded)),
            RequestResult::Timeout
        );
        // A node's own `Denied` is an error here, not
        // `RequestResult::Denied`: that label is reserved for this
        // gateway's allowlist, and is set where the allowlist is asked.
        for e in [
            HandlerError::Denied,
            HandlerError::NotFound,
            HandlerError::InvalidRequest,
            HandlerError::BufferTooSmall,
            HandlerError::Internal,
        ] {
            assert_eq!(outcome(Err(e)), RequestResult::Error, "{e:?}");
        }
        // And nothing a node can answer is counted as this gateway's
        // refusal, which is what makes the two label values readable.
        for e in HandlerError::ALL {
            assert_ne!(outcome(Err(e)), RequestResult::Denied, "{e:?}");
        }
    }

    #[test]
    fn the_production_clock_has_one_origin_and_hands_out_copies_of_it() {
        let a = Monotonic::new();
        let b = a;
        // Copies share the origin, which is what makes a ticket's
        // `session_deadline` mean the same thing in every connection.
        // Compared as the origin itself, not as two readings of it: two
        // readings differ by however long the assertion took, and a test
        // that asserted a margin would be a test of this machine's load.
        assert_eq!(a.started, b.started);
        assert!(
            Duration::from_millis(a.now_ms()) < Duration::from_secs(1),
            "freshly made"
        );
        assert!(Monotonic::default().started >= a.started);
    }
}
