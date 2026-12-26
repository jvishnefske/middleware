//! Live telemetry from a node, beside the simulated trace, and what it is
//! worth against it.
//!
//! The Scope pane plots the simulator's [`Recorder`] traces. This module
//! fills a **second** `Recorder` from a node's publications arriving
//! through the `mw-wsgw` endpoint, so the pane's existing machinery —
//! grouping by declared unit, the linked x-axes, the SIM-09 display
//! decimation — applies to the live series with nothing new added to it.
//! A second recorder is also what keeps the two apart: nothing live ever
//! lands in a `RunResult`, so no golden digest and no scenario verdict can
//! be moved by a measurement.
//!
//! # Polled, like everything else that is not the frame loop
//!
//! Samples arrive from a JavaScript callback outside the frame loop, so
//! they are queued and drained by [`LiveState::poll`], which
//! [`crate::AludaApp::show`] calls once per frame **next to**
//! `deploy.poll` and not from the pane. A monitor therefore keeps
//! collecting while the operator is on the Editor tab, exactly as a deploy
//! keeps uploading.
//!
//! # Three honesty constraints, written into the types
//!
//! 1. **The buffer is bounded and says so.** A page left open streams
//!    forever; `Recorder` is not a ring and cannot forget. At
//!    [`MAX_LIVE_SAMPLES`] per trace the monitor stops recording and
//!    reports that it did ([`LiveState::full`]), rather than growing until
//!    the tab dies or silently dropping the oldest samples a verdict was
//!    computed over.
//! 2. **A partial trace is not judged.** The §4.1 metrics are defined over
//!    a whole run. A live trace that covers three seconds of a fifteen
//!    second scenario has a smaller path length and a larger final error
//!    by construction, so [`compare`] reports its rows and judges none of
//!    them ([`Comparison::Partial`]).
//! 3. **No baseline is not a pass.** With no simulated run to compare
//!    against there is no verdict at all, and
//!    [`Comparison::is_pass`] is false — see [`Comparison::NoBaseline`].
//!
//! # What the figures do *not* license
//!
//! Nothing here claims a rung. The transport is measured
//! ([`crate::remote::ROUND_TRIP`]) and the measurement says a 10 ms `Ts`
//! has headroom, but no closed-loop run against the goldens has been made
//! through the endpoint, so this is read-only telemetry beside a
//! simulation and not a ladder rung — [`crate::remote::CLAIMED_SCOPE`].

use aluda_sim::robot::{CONTROL_PERIOD_STEPS, PLANT_DT_S, WITHIN_THRESHOLD_M, path_length};
use aluda_sim::stats::Summary;
use aluda_sim::{Recorder, RunReport};
use eframe::egui;

use crate::deploy::DeployTarget;

/// The key space the node's gateway bridges onto the mesh.
///
/// Pinned against `aluda_payload_image::CHANNEL_KEYS` by
/// `the_live_keys_are_the_committed_channel_keys_under_app`: the C6 rig
/// (`aluda_hil::binding`) binds the committed channel keys under this
/// prefix because `gateway::bridge`'s uplink publishes only keys below
/// `app/`, and a live monitor has to subscribe to the same ones it bound.
pub const MESH_PREFIX: &str = "app/";

/// Samples kept per live trace before the monitor stops recording.
///
/// The same count as a 15 s reference scenario's full-rate trace, which is
/// about 150 s of 10 ms telemetry. Bounded because a browser tab left open
/// would otherwise grow without limit, and announced rather than silently
/// enforced: a trace that stopped is a different thing from a node that
/// stopped.
pub const MAX_LIVE_SAMPLES: usize = 15_001;

/// The key a channel's publications arrive on over the mesh.
#[must_use]
pub fn mesh_key(channel: &str) -> Option<String> {
    aluda_payload_image::CHANNEL_KEYS
        .iter()
        .find(|(name, _)| *name == channel)
        .map(|(_, key)| format!("{MESH_PREFIX}{key}"))
}

/// The trace names one publication carries, in wire order.
///
/// The payload's channels are raw little-endian `f64`s
/// (`aluda_lower::payload_gen`), and the names are the simulator's own —
/// `x`, `y`, `theta`, `w_r`, `w_l` — so a live trace lands in the same
/// unit group as the simulated one it is drawn beside.
#[must_use]
pub fn channel_signals(key: &str) -> Option<&'static [&'static str]> {
    let rest = key.strip_prefix(MESH_PREFIX)?;
    match rest {
        "robot/pose" => Some(&["x", "y", "theta"]),
        "robot/wheels" => Some(&["w_r", "w_l"]),
        // `robot/goal` is the operator's publication, not the payload's
        // telemetry, and has no simulator trace to sit beside.
        _ => None,
    }
}

/// Decodes a publication into `(name, value)` pairs.
///
/// # Errors
///
/// A sentence naming the key and what was wrong: a payload that is not a
/// whole number of `f64`s, or not the number of `f64`s the channel
/// carries. A malformed publication is counted and reported, never
/// guessed at.
pub fn decode(key: &str, payload: &[u8]) -> Result<Vec<(&'static str, f64)>, String> {
    let Some(names) = channel_signals(key) else {
        return Err(format!("`{key}` is not a channel this page plots"));
    };
    let want = names.len() * 8;
    if payload.len() != want {
        return Err(format!(
            "`{key}` carried {} bytes, not the {want} a {}-value channel is",
            payload.len(),
            names.len()
        ));
    }
    let mut out = Vec::with_capacity(names.len());
    for (i, name) in names.iter().enumerate() {
        let Some(chunk) = payload.get(i * 8..i * 8 + 8) else {
            return Err(format!("`{key}` is shorter than its own length says"));
        };
        let Ok(bytes) = <[u8; 8]>::try_from(chunk) else {
            return Err(format!("`{key}` is shorter than its own length says"));
        };
        out.push((*name, f64::from_le_bytes(bytes)));
    }
    Ok(out)
}

/// What the endpoint's `ready` envelope said: which node was reached and
/// what may be asked of it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Session {
    /// The node id the endpoint connected this page to.
    pub node: String,
    /// The node's ABI version.
    pub abi: u32,
    /// The operator the **endpoint** says it authenticated this page as:
    /// the verified address its token introspection reported and its
    /// `MW_WSGW_ALLOW` matched (middleware `docs/wsgw.md` §2).
    ///
    /// Empty when the endpoint asserted none — either introspection
    /// reported no address, or the deployment predates the member. Both
    /// readings are one reading: *this endpoint disclosed no operator*,
    /// which [`Self::operator_line`] says in words rather than guessing
    /// at (and which an evidence record would have to write down the same
    /// way — AL-WEB-14, still planned, `design-rust.md`).
    ///
    /// Transport-asserted and nothing more. A compromised endpoint can
    /// put anything here; the node learns neither it nor the endpoint's
    /// name, which is why the attributable identity in an evidence record
    /// is the payload signing key the node pinned
    /// (`docs/fleet-rung.md` §3.5).
    pub operator: String,
    /// The request keys this session may ask for (the endpoint's own
    /// allowlist, which can only be narrower than the router's ACL).
    pub keys: Vec<String>,
    /// The telemetry expressions it may subscribe to.
    pub telemetry: Vec<String>,
}

impl Session {
    /// The operator line for the pane: who the endpoint says this page is,
    /// with *who said so* attached.
    ///
    /// The qualifier is not decoration. The endpoint checked the bearer
    /// and the node never learns the result (`docs/fleet-rung.md` §3.5),
    /// so this name is worth exactly what the endpoint is trusted for —
    /// unlike the node id beside it, which the node itself answered with.
    /// An unqualified address on screen would read as an authenticated
    /// identity the deploy is attributable to, and it is not: that stays
    /// the payload signing key the node pinned.
    ///
    /// An endpoint that disclosed none says so in words. A blank would
    /// read as "nobody is signed in", which is the one thing it cannot
    /// mean — the session is open, so a bearer was accepted.
    #[must_use]
    pub fn operator_line(&self) -> String {
        match self.operator.as_str() {
            "" => "operator: none disclosed by the endpoint (the node never learns it either)"
                .to_owned(),
            who => format!("operator: {who}, asserted by the endpoint (not by the node)"),
        }
    }
}

/// One step of a live session, delivered by polling.
#[derive(Debug, Clone, PartialEq)]
pub enum LiveEvent {
    /// The session opened and the endpoint said what it is.
    Ready(Session),
    /// One publication, stamped by the page when it arrived.
    Publication {
        /// The mesh key it arrived on.
        key: String,
        /// Its bytes, undecoded (decoding is this side's job).
        payload: Vec<u8>,
        /// `performance.now()` at arrival, milliseconds.
        at_ms: f64,
    },
    /// One measured round trip to the node, milliseconds.
    Probe(f64),
    /// A human-readable step note.
    Note(String),
    /// The session ended: `Some` reason for a failure, `None` when the
    /// operator closed it.
    ///
    /// **Terminal, and never followed by a reconnect.** See
    /// [`LiveState::poll`].
    Closed(Option<String>),
}

/// Where live samples come from.
///
/// A trait rather than an enum (the mirror-image choice to
/// [`DeployTarget`]'s): the two implementations differ in *behaviour* —
/// one owns a JavaScript handle and a callback closure, the other replays
/// a script — and a test has to be able to substitute one for the other
/// inside the app under test.
pub trait LiveSource {
    /// Open a session to `target`. Progress arrives via [`Self::poll`];
    /// a source that cannot monitor at all reports that as a
    /// [`LiveEvent::Closed`] with a reason rather than refusing silently.
    fn start(&mut self, target: &DeployTarget);

    /// The next event, or `None` when nothing has happened since the last
    /// call.
    fn poll(&mut self) -> Option<LiveEvent>;

    /// Measure one round trip to the node. The answer arrives as
    /// [`LiveEvent::Probe`].
    ///
    /// **One attempt, never a retry.** A resent request would be measured
    /// as part of the same round trip and the figure would be a fiction;
    /// middleware's `WsgwMonitor::probe` passes `retries: 0` for exactly
    /// that reason, and this side must not add one back.
    fn probe(&mut self);

    /// Close the session. Idempotent.
    ///
    /// **It must also retire everything the closed session could still
    /// deliver**, because [`LiveState::start`] closes before it opens and
    /// a following session must not read the previous one's events: two
    /// sessions in one queue are two clock origins in one trace. In the
    /// browser that means a fresh event queue and leaking (not dropping)
    /// the callbacks JavaScript still holds — see `web::WebMonitor`.
    fn close(&mut self);
}

/// How a live session stands.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum LiveStatus {
    /// No session has been opened.
    #[default]
    Idle,
    /// Opening: the ticket, the socket and the handshake.
    Opening,
    /// Open and receiving.
    Streaming,
    /// Ended. `Some` reason for a failure, `None` for a clean close.
    Closed(Option<String>),
}

/// The live buffer, the session, and the measured round trips.
pub struct LiveState {
    /// Where samples come from.
    pub source: Box<dyn LiveSource>,
    /// The live buffer: a second [`Recorder`] beside the simulated run's.
    pub recorder: Recorder,
    /// The target the session was opened to.
    pub target: Option<DeployTarget>,
    /// What the endpoint reported about the node.
    pub session: Option<Session>,
    /// How the session stands.
    pub status: LiveStatus,
    /// Samples recorded (summed over traces).
    pub samples: usize,
    /// Publications that could not be decoded, counted rather than
    /// guessed at.
    pub malformed: usize,
    /// Well-formed publications the *page* could not stamp with an
    /// arrival time, so they could not be placed on the trace's x-axis.
    ///
    /// Separate from [`Self::malformed`] because the fault is at the
    /// opposite end: `atMs` is this page's own `performance.now()`
    /// reading, taken in `aluda-deploy.js`, and an absent one means a
    /// drifted JS boundary rather than a node publishing badly. Charging
    /// it to the node would send an operator to the wrong place.
    pub unstamped: usize,
    /// Publications on keys this page does not plot.
    pub ignored: usize,
    /// Signal samples dropped because the buffer is full.
    ///
    /// Samples, not publications: a three-value pose publication that
    /// arrives with the buffer full is three.
    pub overflowed: usize,
    /// Step notes, in arrival order.
    pub notes: Vec<String>,
    /// Round trips measured in the page ([`crate::remote::CLOCK_NOTE`]).
    pub probes: Vec<f64>,
    /// Min/mean/p95/max of [`Self::probes`], by the same nearest-rank rule
    /// `aluda-hil` reports C5 and C6 with.
    pub latency: Summary,
    /// `performance.now()` of the first sample: the live trace's t = 0.
    first_at_ms: Option<f64>,
}

impl LiveState {
    /// An idle state over this target's own source.
    #[must_use]
    pub fn new() -> Self {
        Self::with(default_source())
    }

    /// An idle state over an explicit source (tests).
    #[must_use]
    pub fn with(source: Box<dyn LiveSource>) -> Self {
        Self {
            source,
            recorder: Recorder::new(),
            target: None,
            session: None,
            status: LiveStatus::Idle,
            samples: 0,
            malformed: 0,
            unstamped: 0,
            ignored: 0,
            overflowed: 0,
            notes: Vec::new(),
            probes: Vec::new(),
            latency: Summary::default(),
            first_at_ms: None,
        }
    }

    /// Open a session to `target`, discarding any previous trace.
    ///
    /// The previous trace goes because a new session is a new node, a new
    /// clock origin and possibly a new payload; keeping it would splice
    /// two unrelated runs into one line.
    ///
    /// # The previous *session* goes first, and that is not housekeeping
    ///
    /// A source that is replaced rather than closed is unreachable from
    /// here and therefore uncloseable: `web::WebMonitor::start` drops
    /// the JavaScript handle that owns `close()` and reassigns the
    /// callback closures JavaScript still holds, so the orphaned socket
    /// stays open for the life of the page and every publication it
    /// delivers calls into a dropped closure. Worse, it keeps the
    /// endpoint session — and a monitor owns that session's streams, so
    /// the next deploy over the same endpoint is the one that pays
    /// (middleware's `WsgwMonitor`: one session, one user).
    ///
    /// `closing_the_previous_session_is_what_start_does_first` asserts the
    /// close happened, not merely that the trace was discarded.
    pub fn start(&mut self, target: DeployTarget) {
        self.source.close();
        self.recorder = Recorder::new();
        self.session = None;
        self.samples = 0;
        self.malformed = 0;
        self.unstamped = 0;
        self.ignored = 0;
        self.overflowed = 0;
        self.notes.clear();
        self.probes.clear();
        self.latency = Summary::default();
        self.first_at_ms = None;
        self.status = LiveStatus::Opening;
        self.target = Some(target.clone());
        self.source.start(&target);
    }

    /// Close the session, keeping the trace on screen.
    pub fn close(&mut self) {
        self.source.close();
        self.status = LiveStatus::Closed(None);
    }

    /// Ask for one round-trip measurement ([`LiveSource::probe`]).
    pub fn probe(&mut self) {
        if self.is_active() {
            self.source.probe();
        }
    }

    /// Whether a session is open or opening.
    #[must_use]
    pub fn is_active(&self) -> bool {
        matches!(self.status, LiveStatus::Opening | LiveStatus::Streaming)
    }

    /// Whether the buffer has reached [`MAX_LIVE_SAMPLES`].
    #[must_use]
    pub fn full(&self) -> bool {
        self.overflowed > 0
    }

    /// Seconds of trace recorded (the last sample's `t`).
    #[must_use]
    pub fn covered_s(&self) -> f64 {
        self.recorder
            .names()
            .iter()
            .filter_map(|name| self.recorder.trace(name))
            .filter_map(|trace| trace.last().map(|&(t, _)| t))
            .fold(0.0, f64::max)
    }

    /// Drain whatever the source has produced since the last frame.
    ///
    /// # No reconnect, and no retry
    ///
    /// A [`LiveEvent::Closed`] ends the session and is reported. Nothing
    /// here reopens it, and nothing retries a request behind the
    /// operator's back. That is not a simplification: a transport that
    /// reconnects mid-upload resends whatever write was in flight, and a
    /// resent signed `sys/loader/commit` is a **replay** the node refuses
    /// — so the page would be told a deploy failed that had in fact
    /// succeeded. It is the defect fixed upstream as "a resend reuses its
    /// request's correlation id" (`docs/fleet-rung.md` §6.1 and §11.4),
    /// and middleware's own adapter refuses to reconnect for the same
    /// reason (`web/src/mesh/wsgw.ts`). Reconnecting is the operator's
    /// call, with a fresh ticket.
    pub fn poll(&mut self, ctx: &egui::Context) {
        while let Some(event) = self.source.poll() {
            match event {
                LiveEvent::Ready(session) => {
                    self.notes.push(format!(
                        "node {} answered, ABI {}",
                        session.node, session.abi
                    ));
                    self.session = Some(session);
                    self.status = LiveStatus::Streaming;
                }
                LiveEvent::Publication {
                    key,
                    payload,
                    at_ms,
                } => {
                    self.record(&key, &payload, at_ms);
                }
                LiveEvent::Probe(ms) => {
                    self.probes.push(ms);
                    self.latency = Summary::of(&self.probes);
                }
                LiveEvent::Note(text) => self.notes.push(text),
                LiveEvent::Closed(reason) => {
                    self.status = LiveStatus::Closed(reason);
                }
            }
        }
        if self.is_active() {
            // Samples arrive from JS callbacks, outside the frame loop.
            ctx.request_repaint();
        }
    }

    /// Record one publication, or count why it was not recorded.
    fn record(&mut self, key: &str, payload: &[u8], at_ms: f64) {
        if channel_signals(key).is_none() {
            self.ignored += 1;
            return;
        }
        let pairs = match decode(key, payload) {
            Ok(pairs) => pairs,
            Err(text) => {
                self.malformed += 1;
                // Once, not per publication: a node publishing the wrong
                // length does it every tick, and a note per tick is a
                // denial of service on the pane. Counted on its own
                // counter, so the first *unstamped* publication cannot
                // consume this note's one chance to be written (which is
                // what "counted and reported, never guessed at" means).
                if self.malformed == 1 {
                    self.notes.push(text);
                }
                return;
            }
        };
        if !at_ms.is_finite() {
            // A well-formed publication the *page* could not stamp. It is
            // not malformed and must not be charged to the node's
            // payload: `performance.now()` is the page's clock, and an
            // absent `atMs` means a drifted JS boundary. Its own counter,
            // its own note.
            self.unstamped += 1;
            if self.unstamped == 1 {
                self.notes.push(format!(
                    "`{key}` arrived without a usable arrival time, so it is not plotted: the \
                     monitor's `atMs` is this page's own `performance.now()` reading, and a \
                     missing one means the `mw-deploy.js` boundary is not the one this build \
                     expects. Rebuild it from the sibling middleware checkout. The node's \
                     publication itself was well formed."
                ));
            }
            return;
        }
        let origin = *self.first_at_ms.get_or_insert(at_ms);
        let t = (at_ms - origin) / 1000.0;
        for (name, value) in pairs {
            let len = self.recorder.trace(name).map_or(0, <[(f64, f64)]>::len);
            if len >= MAX_LIVE_SAMPLES {
                self.overflowed += 1;
                if self.overflowed == 1 {
                    self.notes.push(format!(
                        "live buffer full at {MAX_LIVE_SAMPLES} samples per trace: recording \
                         stopped. The buffer is not a ring — it keeps what it saw first \
                         rather than quietly forgetting what a verdict was computed over."
                    ));
                }
                continue;
            }
            self.recorder.push(name, t, value);
            self.samples += 1;
        }
    }

    /// The §4.1-shaped metrics of the live trace so far, or `None` when
    /// there is no pose trace to compute them from.
    #[must_use]
    pub fn metrics(&self, goal: (f64, f64), wmax: f64) -> Option<LiveMetrics> {
        metrics(&self.recorder, goal, wmax)
    }
}

impl Default for LiveState {
    fn default() -> Self {
        Self::new()
    }
}

/// The source this target actually monitors with.
#[must_use]
pub fn default_source() -> Box<dyn LiveSource> {
    #[cfg(target_arch = "wasm32")]
    return Box::new(web::WebMonitor::new());
    #[cfg(not(target_arch = "wasm32"))]
    return Box::new(native::NoMonitor::default());
}

/// Why the desktop build has no live telemetry.
#[cfg(not(target_arch = "wasm32"))]
pub const NATIVE_REFUSAL: &str = "the desktop build has no WebSocket to the endpoint: watch a \
     node from a Chrome, Edge, Firefox or Safari page, or run `aluda deploy` (rungs C5/C6), \
     which closes the loop against the goldens over the serial loader or the mTLS mesh";

/// The desktop source: no socket, and a `start` that says where watching a
/// node actually happens.
///
/// Not a stub standing in for missing work — the desktop binary genuinely
/// has no browser API to use — and it is what lets the live tests run on a
/// runner with no browser at all.
#[cfg(not(target_arch = "wasm32"))]
mod native {
    use super::{DeployTarget, LiveEvent, LiveSource, NATIVE_REFUSAL};

    /// See the module docs.
    #[derive(Default)]
    pub struct NoMonitor {
        /// Whether the refusal is still waiting to be reported.
        pending: bool,
    }

    impl LiveSource for NoMonitor {
        fn start(&mut self, _target: &DeployTarget) {
            self.pending = true;
        }

        fn poll(&mut self) -> Option<LiveEvent> {
            // Once per `start`: a refusal repeated every frame would keep
            // the pane repainting over a session that never opened.
            if !self.pending {
                return None;
            }
            self.pending = false;
            Some(LiveEvent::Closed(Some(NATIVE_REFUSAL.to_owned())))
        }

        fn probe(&mut self) {}

        fn close(&mut self) {
            self.pending = false;
        }
    }
}

/// The §4.1-shaped metrics of a live trace.
///
/// Shaped like `aluda_hil::plant::HilMetrics` so the rows line up with a
/// C5/C6 verdict table, but **not** the same thing: these come from
/// telemetry a page observed, not from a plant loop this process drove.
/// Two consequences are written into [`compare`] rather than left to the
/// reader — see [`Self::time_to_within_2cm_s`] and [`Self::n_lim`].
#[derive(Debug, Clone, PartialEq)]
pub struct LiveMetrics {
    /// Distance to the goal at the last pose received.
    pub final_error_m: f64,
    /// The sample time of the last crossing below 2 cm.
    ///
    /// **Not** §4.1's `t2cm`: that is linearly interpolated between two
    /// uniformly spaced plant states, and live samples arrive at the
    /// node's cadence through a network with jitter. So this is the
    /// timestamp of the first sample at which the distance stayed below
    /// the threshold, which is why [`compare`] reports it and does not
    /// judge it.
    pub time_to_within_2cm_s: Option<f64>,
    /// Polyline length of the received path, by
    /// `aluda_sim::robot::path_length` — the reference arithmetic, over
    /// the samples that arrived.
    pub path_length_m: f64,
    /// Wheels samples at or beyond `wmax`.
    ///
    /// Counted per *publication*, which equals the §4.1 per-interval count
    /// only while the node publishes exactly once per controller tick and
    /// nothing is dropped. The endpoint's outbound queue drops telemetry
    /// when it fills (and counts it), so this can undercount — hence
    /// informative, not judged.
    pub n_lim: u32,
    /// `n_lim × Ts`, with Ts the §2.5 controller period.
    pub wheel_limit_time_s: f64,
    /// Heading at the last pose received.
    pub final_heading_rad: f64,
    /// Smallest distance to the goal over the poses received.
    pub min_distance_m: f64,
    /// Pose samples the metrics were computed from.
    pub poses: usize,
}

/// The §4.1 metrics of `rec`'s live traces, or `None` with no pose trace.
#[must_use]
pub fn metrics(rec: &Recorder, goal: (f64, f64), wmax: f64) -> Option<LiveMetrics> {
    let xs = rec.trace("x")?;
    let ys = rec.trace("y")?;
    if xs.is_empty() || ys.len() != xs.len() {
        return None;
    }
    let (xg, yg) = goal;
    // Fixed accumulation order over the trace, as everywhere else.
    let dist: Vec<f64> = xs
        .iter()
        .zip(ys.iter())
        .map(|(&(_, x), &(_, y))| {
            let (dx, dy) = (xg - x, yg - y);
            libm::sqrt(dx * dx + dy * dy)
        })
        .collect();
    let final_error_m = dist.last().copied().unwrap_or(0.0);
    let min_distance_m = dist.iter().copied().fold(f64::INFINITY, f64::min);
    let time_to_within_2cm_s = last_crossing(xs, &dist, WITHIN_THRESHOLD_M);

    let mut n_lim: u32 = 0;
    if let (Some(wr), Some(wl)) = (rec.trace("w_r"), rec.trace("w_l")) {
        for (&(_, r), &(_, l)) in wr.iter().zip(wl.iter()) {
            if r.abs() >= wmax || l.abs() >= wmax {
                n_lim = n_lim.saturating_add(1);
            }
        }
    }
    let ts_s = PLANT_DT_S * CONTROL_PERIOD_STEPS as f64;
    Some(LiveMetrics {
        final_error_m,
        time_to_within_2cm_s,
        path_length_m: path_length(xs, ys),
        n_lim,
        wheel_limit_time_s: f64::from(n_lim) * ts_s,
        final_heading_rad: rec
            .trace("theta")
            .and_then(|t| t.last().map(|&(_, v)| v))
            .unwrap_or(0.0),
        min_distance_m,
        poses: xs.len(),
    })
}

/// The sample time after which `dist` stayed below `thresh`, or `None` if
/// it ends at or above it. See [`LiveMetrics::time_to_within_2cm_s`] for
/// why this is not §4.1's interpolated crossing.
fn last_crossing(samples: &[(f64, f64)], dist: &[f64], thresh: f64) -> Option<f64> {
    let &last = dist.last()?;
    if last >= thresh {
        return None;
    }
    let j = match dist.iter().rposition(|&d| d >= thresh) {
        // Never above the threshold: the first sample already was within
        // it, so that is when it was reached (§4.1 answers 0 for its own
        // t = 0 start; here the first sample's own time is the honest one).
        None => 0,
        Some(j) => j + 1,
    };
    samples.get(j).map(|&(t, _)| t)
}

/// One metric's comparison.
///
/// Field for field `aluda_hil::verdict::MetricVerdict`, because these rows
/// are read beside C5 and C6 rows and a reader should not have to learn a
/// second table. The types are not shared: `aluda-app` cannot depend on
/// `aluda-hil` (`std::process`, tokio, rustls, and this crate builds for
/// `wasm32-unknown-unknown`), and the baseline here is not a golden file —
/// a browser has no filesystem to read one from.
#[derive(Debug, Clone, PartialEq)]
pub struct MetricVerdict {
    /// Metric name (the golden file's key, so the rows line up).
    pub name: &'static str,
    /// The baseline value (`None`: the simulated run has no t2cm).
    pub golden: Option<f64>,
    /// The live value (`None`: the live trace has no t2cm).
    pub measured: Option<f64>,
    /// `measured - golden` when both exist.
    pub delta: Option<f64>,
    /// The tolerance applied (`None`: informative row, not judged).
    pub tolerance: Option<f64>,
    /// Whether this row passes.
    pub pass: bool,
}

/// The per-metric rows and the overall verdict.
#[derive(Debug, Clone, PartialEq)]
pub struct Verdict {
    /// One row per metric.
    pub rows: Vec<MetricVerdict>,
    /// All judged rows passed.
    pub pass: bool,
}

/// One row, by `aluda_hil::verdict`'s three rules, kept word for word:
///
/// * `tolerance: None` — informative, always passes;
/// * both sides present — `|delta| <= tol`;
/// * one side absent — passes only if **both** are absent.
fn row(
    name: &'static str,
    golden: Option<f64>,
    measured: Option<f64>,
    tolerance: Option<f64>,
) -> MetricVerdict {
    let delta = match (measured, golden) {
        (Some(m), Some(g)) => Some(m - g),
        _ => None,
    };
    let pass = match tolerance {
        None => true,
        Some(tol) => match delta {
            Some(d) => d.abs() <= tol,
            None => measured.is_none() && golden.is_none(),
        },
    };
    MetricVerdict {
        name,
        golden,
        measured,
        delta,
        tolerance,
        pass,
    }
}

/// The tolerances a live trace is judged on.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tolerances {
    /// `|Δ final_error_m|` bound.
    pub final_error_m: f64,
    /// `|Δ path_length_m|` bound.
    pub path_length_m: f64,
    /// `|Δ final_heading_rad|` bound.
    pub final_heading_rad: f64,
}

/// The trajectory rows of use-case v0.3 §7.5's HIL tolerance row, and
/// nothing else.
///
/// # Why only three rows, and why these three
///
/// The §7.5 row has six judged entries; three of them are about *when*
/// (`time_to_within_2cm_s`, `n_lim`, `wheel_limit_time_s`) and three about
/// *where* (`final_error_m`, `path_length_m`, `final_heading_rad`).
/// `aluda_hil::verdict::C6_MESH` already records the reasoning for that
/// split: a network changes when a robot arrives, not where.
///
/// Here the split is sharper still, because this page **does not close the
/// loop**. The node's own payload does, at its own cadence; the page
/// watches. So the timing rows are not this transport's to judge — they
/// would measure the node's schedule and the endpoint's queueing, read
/// through a deliberately coarsened browser clock — while a trajectory
/// that disagrees with the simulation by more than §7.5 allows is a real
/// disagreement whoever observed it. The timing rows are therefore
/// reported with `tolerance: None`, which is `row`'s own "informative"
/// case and not a widened bound.
///
/// **This is not a rung profile.** A rung means a closed loop against the
/// goldens within a stated tolerance, and that run has not been made
/// through this endpoint ([`crate::remote::CLAIMED_SCOPE`]). Passing rows
/// here say the node's trajectory matched the simulation in what the page
/// could see, and nothing more.
pub const LIVE_WATCH: Tolerances = Tolerances {
    final_error_m: 0.005,
    path_length_m: 0.010,
    final_heading_rad: 0.03,
};

/// The simulated run a live trace is held against.
#[derive(Debug, Clone, Copy)]
pub struct Baseline<'a> {
    /// The scenario name, as the Scope's picker shows it.
    pub name: &'a str,
    /// Its metric report. The field names match `aluda_hil::verdict`'s
    /// `Golden` one for one, which is what makes this mapping trivial.
    pub report: &'a RunReport,
    /// Seconds of simulated time it covers (`t_end`), so a partial live
    /// trace can be told from a complete one.
    pub span_s: f64,
}

/// What a live trace is worth against the simulation.
#[derive(Debug, Clone, PartialEq)]
pub enum Comparison {
    /// Nothing has arrived yet.
    NoTelemetry,
    /// There is no simulated run to compare against. **Not a pass**: it
    /// is the absence of a verdict, and the UI says so in those words
    /// rather than showing an empty table that reads as agreement.
    NoBaseline,
    /// The live trace is shorter than the run it would be judged against,
    /// so every row is reported and none is judged.
    Partial {
        /// Seconds of live trace.
        covered_s: f64,
        /// The baseline's own span.
        span_s: f64,
        /// The rows, all informative.
        verdict: Verdict,
        /// The baseline's name.
        name: String,
    },
    /// A complete live trace, judged on [`LIVE_WATCH`].
    Judged {
        /// The baseline's name.
        name: String,
        /// The rows and the overall outcome.
        verdict: Verdict,
    },
}

/// How much shorter than the baseline a live trace may be and still be
/// judged: one controller interval.
///
/// Not a tolerance on a metric — a tolerance on *having finished*. The
/// last publication can land one tick short of `t_end` because the page
/// stamps arrival rather than the node stamping emission.
pub const SPAN_SLACK_S: f64 = PLANT_DT_S * CONTROL_PERIOD_STEPS as f64;

/// Judges `live` against `baseline`, or says why it cannot.
#[must_use]
pub fn compare(
    live: Option<&LiveMetrics>,
    baseline: Option<Baseline<'_>>,
    covered_s: f64,
    tol: &Tolerances,
) -> Comparison {
    let Some(live) = live else {
        return Comparison::NoTelemetry;
    };
    let Some(base) = baseline else {
        return Comparison::NoBaseline;
    };
    let complete = covered_s + SPAN_SLACK_S >= base.span_s;
    let judged = |t: f64| if complete { Some(t) } else { None };
    let g = base.report;
    let rows = vec![
        row(
            "final_error_m",
            Some(g.final_error_m),
            Some(live.final_error_m),
            judged(tol.final_error_m),
        ),
        row(
            "path_length_m",
            Some(g.path_length_m),
            Some(live.path_length_m),
            judged(tol.path_length_m),
        ),
        row(
            "final_heading_rad",
            Some(g.final_heading_rad),
            Some(live.final_heading_rad),
            judged(tol.final_heading_rad),
        ),
        // Informative, always: see `LIVE_WATCH`.
        row(
            "time_to_within_2cm_s",
            g.time_to_within_2cm_s,
            live.time_to_within_2cm_s,
            None,
        ),
        row(
            "n_lim",
            Some(f64::from(g.n_lim)),
            Some(f64::from(live.n_lim)),
            None,
        ),
        row(
            "wheel_limit_time_s",
            Some(g.wheel_limit_time_s),
            Some(live.wheel_limit_time_s),
            None,
        ),
        row(
            "min_distance_m",
            Some(g.min_distance_m),
            Some(live.min_distance_m),
            None,
        ),
    ];
    let pass = rows.iter().all(|r| r.pass);
    let verdict = Verdict { rows, pass };
    if complete {
        Comparison::Judged {
            name: base.name.to_owned(),
            verdict,
        }
    } else {
        Comparison::Partial {
            covered_s,
            span_s: base.span_s,
            verdict,
            name: base.name.to_owned(),
        }
    }
}

impl Comparison {
    /// The rows, where there are any.
    #[must_use]
    pub fn verdict(&self) -> Option<&Verdict> {
        match self {
            Comparison::Judged { verdict, .. } | Comparison::Partial { verdict, .. } => {
                Some(verdict)
            }
            Comparison::NoTelemetry | Comparison::NoBaseline => None,
        }
    }

    /// Whether this is a pass. **Only** a judged, passing comparison is:
    /// no telemetry, no baseline and a partial trace are all "no verdict",
    /// and a UI that painted them green would be lying.
    #[must_use]
    pub fn is_pass(&self) -> bool {
        matches!(self, Comparison::Judged { verdict, .. } if verdict.pass)
    }

    /// The sentence the Scope pane shows.
    #[must_use]
    pub fn headline(&self) -> String {
        match self {
            Comparison::NoTelemetry => {
                "no live samples yet: there is nothing to compare, and nothing is claimed."
                    .to_owned()
            }
            Comparison::NoBaseline => "no simulated run to compare against: run a scenario \
                 first. The live trace is plotted on its own, and this is the absence of a \
                 verdict rather than a pass."
                .to_owned(),
            Comparison::Partial {
                covered_s,
                span_s,
                name,
                ..
            } => format!(
                "live trace covers {covered_s:.2} s of {name}'s {span_s:.2} s: every row is \
                 reported and none is judged, because the §4.1 metrics are defined over a \
                 whole run."
            ),
            Comparison::Judged { name, verdict } => {
                let failed = verdict.rows.iter().filter(|r| !r.pass).count();
                if verdict.pass {
                    format!(
                        "live trace matches {name} within the §7.5 trajectory tolerances. \
                         Not a rung: no closed loop ran through the endpoint."
                    )
                } else {
                    format!(
                        "live trace disagrees with {name}: {failed} judged row(s) outside the \
                         §7.5 trajectory tolerances."
                    )
                }
            }
        }
    }
}

/// The test double: a scripted event queue.
///
/// Public rather than `#[cfg(test)]` for the same reason
/// [`crate::deploy::FakeBackend`] is — the egui_kittest integration tests
/// are a separate crate and drive the production panes through it — and
/// because everything inside `#[cfg(target_arch = "wasm32")]` is never
/// instrumented, so the logic worth covering has to be reachable without a
/// browser. It is never constructed by the app itself.
pub struct FakeLive {
    events: std::collections::VecDeque<LiveEvent>,
    started: std::rc::Rc<std::cell::RefCell<Vec<DeployTarget>>>,
    closed: std::rc::Rc<std::cell::Cell<usize>>,
    probed: std::rc::Rc<std::cell::Cell<usize>>,
}

/// Targets a [`FakeLive`] was asked to monitor.
pub type FakeStarts = std::rc::Rc<std::cell::RefCell<Vec<DeployTarget>>>;

impl FakeLive {
    /// A source that will emit `events` once `start` is called.
    #[must_use]
    pub fn scripted(events: Vec<LiveEvent>) -> Self {
        Self {
            events: events.into(),
            started: FakeStarts::default(),
            closed: std::rc::Rc::default(),
            probed: std::rc::Rc::default(),
        }
    }

    /// A handle on the targets this source is asked to monitor.
    #[must_use]
    pub fn starts(&self) -> FakeStarts {
        std::rc::Rc::clone(&self.started)
    }

    /// A handle on how many times it was closed.
    #[must_use]
    pub fn closes(&self) -> std::rc::Rc<std::cell::Cell<usize>> {
        std::rc::Rc::clone(&self.closed)
    }

    /// A handle on how many round trips it was asked to measure.
    #[must_use]
    pub fn probes(&self) -> std::rc::Rc<std::cell::Cell<usize>> {
        std::rc::Rc::clone(&self.probed)
    }
}

impl LiveSource for FakeLive {
    fn start(&mut self, target: &DeployTarget) {
        self.started.borrow_mut().push(target.clone());
    }

    fn poll(&mut self) -> Option<LiveEvent> {
        // Events stay queued until a session is actually opened, so no
        // test can see samples the app could not have asked for.
        if self.started.borrow().is_empty() {
            return None;
        }
        self.events.pop_front()
    }

    fn probe(&mut self) {
        self.probed.set(self.probed.get() + 1);
    }

    fn close(&mut self) {
        self.closed.set(self.closed.get() + 1);
    }
}

/// The browser source: one JavaScript handle, and no protocol.
#[cfg(target_arch = "wasm32")]
mod web {
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::rc::Rc;

    use wasm_bindgen::prelude::*;

    use super::{DeployTarget, LiveEvent, LiveSource, Session};

    /// The monitor half of the JS boundary. The contract, the rules it
    /// must satisfy and why none of the protocol may appear in it are in
    /// [`crate::deploy`]'s extern block; this is the same boundary and the
    /// same file (`aluda-deploy.js`).
    #[wasm_bindgen(raw_module = "./aluda-deploy.js")]
    extern "C" {
        #[wasm_bindgen(js_name = "aludaMonitor")]
        fn aluda_monitor(options: &JsValue) -> JsValue;

        #[wasm_bindgen(js_name = "aludaMonitorProbe")]
        fn aluda_monitor_probe(handle: &JsValue);

        #[wasm_bindgen(js_name = "aludaMonitorClose")]
        fn aluda_monitor_close(handle: &JsValue);
    }

    /// Browser source: see the contract in [`crate::deploy`].
    pub struct WebMonitor {
        events: Rc<RefCell<VecDeque<LiveEvent>>>,
        handle: Option<JsValue>,
        /// Kept alive for the session: dropping a `Closure` while JS still
        /// holds it is a call into freed memory.
        callbacks: Vec<Closure<dyn FnMut(JsValue)>>,
    }

    impl WebMonitor {
        /// An idle monitor.
        pub fn new() -> Self {
            Self {
                events: Rc::new(RefCell::new(VecDeque::new())),
                handle: None,
                callbacks: Vec::new(),
            }
        }
    }

    /// A field of a JS object, or `JsValue::UNDEFINED`.
    fn field(obj: &JsValue, name: &str) -> JsValue {
        js_sys::Reflect::get(obj, &JsValue::from_str(name)).unwrap_or(JsValue::UNDEFINED)
    }

    fn set(obj: &js_sys::Object, name: &str, value: &JsValue) {
        let _ = js_sys::Reflect::set(obj, &JsValue::from_str(name), value);
    }

    fn strings(value: &JsValue) -> Vec<String> {
        js_sys::Array::from(value)
            .iter()
            .filter_map(|v| v.as_string())
            .collect()
    }

    impl LiveSource for WebMonitor {
        fn start(&mut self, target: &DeployTarget) {
            let Some((base_url, node)) = target.base_url().zip(target.node()) else {
                self.events.borrow_mut().push_back(LiveEvent::Closed(Some(
                    "live telemetry needs the remote target: a Web Serial port carries the \
                     loader protocol, not the mesh's publications"
                        .to_owned(),
                )));
                return;
            };
            let sink = Rc::clone(&self.events);
            let on_sample = Closure::<dyn FnMut(JsValue)>::new(move |value: JsValue| {
                let key = field(&value, "key").as_string().unwrap_or_default();
                let payload = js_sys::Uint8Array::new(&field(&value, "payload")).to_vec();
                let at_ms = field(&value, "atMs").as_f64().unwrap_or(f64::NAN);
                sink.borrow_mut().push_back(LiveEvent::Publication {
                    key,
                    payload,
                    at_ms,
                });
            });
            let sink = Rc::clone(&self.events);
            let on_ready = Closure::<dyn FnMut(JsValue)>::new(move |value: JsValue| {
                sink.borrow_mut().push_back(LiveEvent::Ready(Session {
                    node: field(&value, "node").as_string().unwrap_or_default(),
                    abi: field(&value, "abi").as_f64().unwrap_or(0.0) as u32,
                    // Absent reads as empty, which is "the endpoint
                    // disclosed no operator" -- never a failure, and
                    // never a guess (`Session::operator`).
                    operator: field(&value, "operator").as_string().unwrap_or_default(),
                    keys: strings(&field(&value, "keys")),
                    telemetry: strings(&field(&value, "telemetry")),
                }));
            });
            let sink = Rc::clone(&self.events);
            let on_probe = Closure::<dyn FnMut(JsValue)>::new(move |value: JsValue| {
                if let Some(ms) = value.as_f64() {
                    sink.borrow_mut().push_back(LiveEvent::Probe(ms));
                }
            });
            let sink = Rc::clone(&self.events);
            let on_closed = Closure::<dyn FnMut(JsValue)>::new(move |value: JsValue| {
                let reason = value.as_string().or_else(|| {
                    field(&value, "message")
                        .as_string()
                        .filter(|s| !s.is_empty())
                });
                sink.borrow_mut().push_back(LiveEvent::Closed(reason));
            });

            let options = js_sys::Object::new();
            set(&options, "baseUrl", &JsValue::from_str(base_url));
            set(&options, "node", &JsValue::from_str(node));
            set(&options, "onSample", on_sample.as_ref());
            set(&options, "onReady", on_ready.as_ref());
            set(&options, "onProbe", on_probe.as_ref());
            set(&options, "onClosed", on_closed.as_ref());
            self.handle = Some(aluda_monitor(&options));
            self.callbacks = vec![on_sample, on_ready, on_probe, on_closed];
        }

        fn poll(&mut self) -> Option<LiveEvent> {
            self.events.borrow_mut().pop_front()
        }

        fn probe(&mut self) {
            if let Some(handle) = &self.handle {
                aluda_monitor_probe(handle);
            }
        }

        fn close(&mut self) {
            if let Some(handle) = self.handle.take() {
                // Synchronous on the JS side as far as the queue is
                // concerned: `aludaMonitorClose` delivers `onClosed`
                // before it returns, so that event is already in the
                // queue replaced below.
                aluda_monitor_close(&handle);
            }
            // The callbacks must outlive the handle, because `close()`
            // is asynchronous on the JS side and a late `onClosed` must
            // have a live closure to call. There is therefore no moment
            // at which they can safely be dropped: JavaScript holds
            // them, and dropping a `Closure` it still holds makes the
            // next call a call into freed memory (wasm-bindgen's shim
            // sets the environment pointer to null and the call traps —
            // inside a `try`/`catch` on the JS side, so it would be
            // silent). They are leaked instead: four closures per
            // session for the life of the page, which is what
            // `Closure::forget` is for.
            for callback in self.callbacks.drain(..) {
                callback.forget();
            }
            // The queue goes with them. It may now hold this close's own
            // `Closed`, and a session that followed would read it as its
            // own; events from two sessions in one queue are two clock
            // origins in one trace. A fresh queue also orphans whatever
            // the retired closures still write, which is why they may be
            // leaked without being heard from again.
            self.events = Rc::new(RefCell::new(VecDeque::new()));
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    fn pose(x: f64, y: f64, theta: f64) -> Vec<u8> {
        let mut out = Vec::with_capacity(24);
        for v in [x, y, theta] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out
    }

    fn wheels(r: f64, l: f64) -> Vec<u8> {
        let mut out = Vec::with_capacity(16);
        for v in [r, l] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out
    }

    fn publication(key: &str, payload: Vec<u8>, at_ms: f64) -> LiveEvent {
        LiveEvent::Publication {
            key: key.to_owned(),
            payload,
            at_ms,
        }
    }

    fn report(
        final_error_m: f64,
        path_length_m: f64,
        final_heading_rad: f64,
        t_2cm: Option<f64>,
    ) -> RunReport {
        RunReport {
            scenario: "tc1_nominal".to_owned(),
            final_error_m,
            time_to_within_2cm_s: t_2cm,
            path_length_m,
            n_lim: 7,
            wheel_limit_time_s: 0.07,
            final_heading_rad,
            min_distance_m: final_error_m,
            digest: 0,
        }
    }

    /// The live keys are the committed channel keys under `app/`, not
    /// strings typed twice: the C6 rig binds exactly these.
    #[test]
    fn the_live_keys_are_the_committed_channel_keys_under_app() {
        assert_eq!(mesh_key("pose").as_deref(), Some("app/robot/pose"));
        assert_eq!(mesh_key("wheels").as_deref(), Some("app/robot/wheels"));
        assert_eq!(mesh_key("goal").as_deref(), Some("app/robot/goal"));
        assert_eq!(mesh_key("nonesuch"), None);
        for (channel, key) in aluda_payload_image::CHANNEL_KEYS {
            assert_eq!(
                mesh_key(channel).as_deref(),
                Some(format!("{MESH_PREFIX}{key}").as_str()),
                "{channel} must follow aluda_payload_image::CHANNEL_KEYS"
            );
        }
        assert_eq!(
            channel_signals("app/robot/pose"),
            Some(&["x", "y", "theta"][..])
        );
        assert_eq!(
            channel_signals("app/robot/wheels"),
            Some(&["w_r", "w_l"][..])
        );
        // The goal is the operator's publication, and the local (non-mesh)
        // keys never arrive here at all.
        assert_eq!(channel_signals("app/robot/goal"), None);
        assert_eq!(channel_signals("robot/pose"), None);
    }

    #[test]
    fn a_publication_decodes_to_the_simulators_own_trace_names() {
        assert_eq!(
            decode("app/robot/pose", &pose(1.5, -2.0, 0.25)),
            Ok(vec![("x", 1.5), ("y", -2.0), ("theta", 0.25)])
        );
        assert_eq!(
            decode("app/robot/wheels", &wheels(12.0, -12.0)),
            Ok(vec![("w_r", 12.0), ("w_l", -12.0)])
        );
        // Bit patterns, not approximations: the wire carries f64s.
        let odd = 0.1_f64 + 0.2_f64;
        let got = decode("app/robot/wheels", &wheels(odd, 0.0)).unwrap();
        assert_eq!(got[0].1.to_bits(), odd.to_bits());
    }

    #[test]
    fn a_malformed_publication_is_refused_with_its_length() {
        let e = decode("app/robot/pose", &wheels(1.0, 2.0)).expect_err("16 bytes is not a pose");
        assert!(e.contains("16 bytes"), "{e}");
        assert!(e.contains("24"), "the wanted length is named: {e}");
        let e = decode("app/robot/pose", &[]).expect_err("an empty payload is not a pose");
        assert!(e.contains("0 bytes"), "{e}");
        let e = decode("app/robot/pose", &[0u8; 25]).expect_err("25 bytes is not three f64s");
        assert!(e.contains("25 bytes"), "{e}");
        let e = decode("sys/log", b"hello").expect_err("not a channel this page plots");
        assert!(e.contains("sys/log"), "{e}");
    }

    #[test]
    fn samples_land_in_the_live_recorder_with_t_from_the_first_arrival() {
        let ctx = egui::Context::default();
        let mut live = LiveState::with(Box::new(FakeLive::scripted(vec![
            LiveEvent::Ready(Session {
                node: "00000000000000a1".to_owned(),
                abi: 10,
                operator: "operator@example.com".to_owned(),
                keys: vec!["sys/info".to_owned()],
                telemetry: vec!["app/robot/".to_owned()],
            }),
            publication("app/robot/pose", pose(0.0, 0.0, 1.5), 1_000.0),
            publication("app/robot/wheels", wheels(1.0, 1.0), 1_002.0),
            publication("app/robot/pose", pose(0.1, 0.0, 1.5), 1_010.0),
            LiveEvent::Probe(1.25),
            LiveEvent::Probe(0.75),
        ])));

        // Nothing is delivered before a session is opened.
        live.poll(&ctx);
        assert_eq!(live.samples, 0);
        assert_eq!(live.status, LiveStatus::Idle);

        live.start(DeployTarget::remote(
            "https://wsgw.example.com",
            "00000000000000a1",
        ));
        assert_eq!(live.status, LiveStatus::Opening);
        live.poll(&ctx);

        assert_eq!(live.status, LiveStatus::Streaming);
        assert_eq!(live.session.as_ref().map(|s| s.abi), Some(10));
        assert_eq!(
            live.session.as_ref().map(|s| s.node.as_str()),
            Some("00000000000000a1")
        );
        // Three values per pose, two per wheels: 3 + 2 + 3.
        assert_eq!(live.samples, 8);
        // t is seconds since the FIRST sample, so the live series shares
        // the simulated one's origin.
        assert_eq!(
            live.recorder.trace("x"),
            Some(&[(0.0, 0.0), (0.010, 0.1)][..])
        );
        assert_eq!(live.recorder.trace("w_r"), Some(&[(0.002, 1.0)][..]));
        assert_eq!(live.covered_s(), 0.010);
        // The probes are summarised by `aluda_sim::stats`, the same
        // nearest-rank rule C5 and C6 report.
        assert_eq!(live.latency.n, 2);
        assert_eq!(live.latency.min_ms, 0.75);
        assert_eq!(live.latency.max_ms, 1.25);
        assert_eq!(live.latency, Summary::of(&[1.25, 0.75]));
        assert!(live.notes.iter().any(|n| n.contains("ABI 10")));
    }

    #[test]
    fn malformed_and_unknown_publications_are_counted_not_guessed_at() {
        let ctx = egui::Context::default();
        let mut live = LiveState::with(Box::new(FakeLive::scripted(vec![
            publication("app/robot/pose", vec![0u8; 20], 0.0),
            publication("app/robot/pose", vec![0u8; 20], 10.0),
            publication("app/telemetry/other", vec![0u8; 8], 20.0),
            publication("app/robot/pose", pose(1.0, 2.0, 3.0), 30.0),
            // A non-finite arrival stamp would poison every t after it.
            publication("app/robot/pose", pose(1.0, 2.0, 3.0), f64::NAN),
        ])));
        live.start(DeployTarget::remote(
            "https://e.example.com",
            "00000000000000a1",
        ));
        live.poll(&ctx);
        assert_eq!(live.malformed, 2, "the two bad lengths, and only those");
        // The NaN stamp is the *page's* clock, not the node's
        // publication: it is counted apart so an operator is not sent to
        // look at a node that published perfectly well.
        assert_eq!(live.unstamped, 1);
        assert_eq!(live.ignored, 1);
        assert_eq!(live.samples, 3, "only the one good pose was recorded");
        // Reported once, not once per publication.
        assert_eq!(
            live.notes.iter().filter(|n| n.contains("20 bytes")).count(),
            1
        );
        // And the unstamped publication gets its own note, which the two
        // malformed ones must not have consumed: one counter each, so
        // whichever arrives first cannot silence the other's one chance
        // to be explained.
        assert_eq!(
            live.notes
                .iter()
                .filter(|n| n.contains("without a usable arrival time"))
                .count(),
            1,
        );
        let note = live
            .notes
            .iter()
            .find(|n| n.contains("without a usable arrival time"))
            .expect("the unstamped note");
        assert!(
            note.contains("mw-deploy.js"),
            "it must say what to rebuild: {note}"
        );
        assert!(
            note.contains("well formed"),
            "and that the node is not the problem: {note}"
        );
        assert_eq!(live.recorder.trace("x"), Some(&[(0.0, 1.0)][..]));
    }

    /// A publication the page could not stamp must not be charged to the
    /// node, and must not consume the malformed note's one chance to be
    /// written. Ordering matters: before the fix the stamp fault arriving
    /// *first* made `malformed == 1`, so every later wrong-length
    /// publication landed on `malformed >= 2` and its explaining note was
    /// never pushed — the pane then showed a count with no reason.
    #[test]
    fn an_unstamped_publication_does_not_silence_a_malformed_one() {
        let ctx = egui::Context::default();
        let mut live = LiveState::with(Box::new(FakeLive::scripted(vec![
            // The stamp fault first, which is the order that used to hide
            // the one below.
            publication("app/robot/pose", pose(1.0, 2.0, 3.0), f64::NAN),
            publication("app/robot/pose", vec![0u8; 20], 10.0),
        ])));
        live.start(DeployTarget::remote(
            "https://e.example.com",
            "00000000000000a1",
        ));
        live.poll(&ctx);
        assert_eq!(live.unstamped, 1);
        assert_eq!(live.malformed, 1);
        assert_eq!(
            live.notes.iter().filter(|n| n.contains("20 bytes")).count(),
            1,
            "the malformed publication still gets its reason: {:?}",
            live.notes
        );
        assert_eq!(live.samples, 0, "neither was plotted");
    }

    /// The buffer is bounded, and a full buffer says so rather than
    /// growing until the tab dies or forgetting what a verdict was
    /// computed over.
    #[test]
    fn the_live_buffer_is_bounded_and_announces_that_it_stopped() {
        let ctx = egui::Context::default();
        let mut events: Vec<LiveEvent> = Vec::new();
        for i in 0..MAX_LIVE_SAMPLES + 3 {
            events.push(publication(
                "app/robot/wheels",
                wheels(i as f64, 0.0),
                i as f64,
            ));
        }
        let mut live = LiveState::with(Box::new(FakeLive::scripted(events)));
        live.start(DeployTarget::remote(
            "https://e.example.com",
            "00000000000000a1",
        ));
        live.poll(&ctx);
        assert_eq!(
            live.recorder.trace("w_r").map(<[(f64, f64)]>::len),
            Some(MAX_LIVE_SAMPLES)
        );
        assert!(live.full());
        assert_eq!(live.overflowed, 6, "three publications, two traces each");
        assert_eq!(
            live.notes
                .iter()
                .filter(|n| n.contains("buffer full"))
                .count(),
            1
        );
        // What it kept is the FIRST samples, as the note says.
        assert_eq!(live.recorder.trace("w_r").unwrap()[0], (0.0, 0.0));
    }

    /// A closed session is reported and **not** reopened: a reconnect
    /// mid-upload resends a signed commit the node refuses as a replay.
    #[test]
    fn a_closed_session_is_reported_and_never_reopened() {
        let ctx = egui::Context::default();
        let source = FakeLive::scripted(vec![
            publication("app/robot/pose", pose(0.0, 0.0, 0.0), 0.0),
            LiveEvent::Closed(Some(
                "the gateway closed the connection (code 1006): reconnect by calling \
                 wsgwPort() again"
                    .to_owned(),
            )),
        ]);
        let starts = source.starts();
        let closes = source.closes();
        let mut live = LiveState::with(Box::new(source));
        let target = DeployTarget::remote("https://e.example.com", "00000000000000a1");
        live.start(target.clone());
        live.poll(&ctx);
        live.poll(&ctx);
        live.poll(&ctx);

        let LiveStatus::Closed(Some(reason)) = &live.status else {
            panic!(
                "the session must end closed with its reason: {:?}",
                live.status
            );
        };
        assert!(reason.contains("code 1006"), "verbatim: {reason}");
        assert!(!live.is_active());
        assert_eq!(
            starts.borrow().len(),
            1,
            "polling a closed session must not reopen it"
        );
        assert_eq!(starts.borrow()[0], target);
        // And the trace stays on screen after the drop.
        assert_eq!(live.recorder.trace("x").map(<[(f64, f64)]>::len), Some(1));

        // Opening the session closed whatever was open first (see
        // `closing_the_previous_session_is_what_start_does_first`), so
        // that is one close before the operator's own.
        assert_eq!(closes.get(), 1, "`start` closes before it opens");
        // Closing explicitly is the operator's call, and it reaches the
        // source exactly once per call.
        live.close();
        assert_eq!(closes.get(), 2);
        assert_eq!(live.status, LiveStatus::Closed(None));
    }

    /// A session that is replaced rather than closed is a session nothing
    /// can close: the browser source's JS handle owns `close()`, and
    /// `start` overwrites it. The orphan then keeps its WebSocket, its
    /// ticket and — the part that is not merely untidy — the endpoint
    /// session's streams, which a monitor owns exclusively, so the next
    /// deploy over that endpoint is what pays for it.
    ///
    /// `restarting_discards_the_previous_trace` already covered the
    /// buffer. This covers the session, which is the expensive half.
    #[test]
    fn closing_the_previous_session_is_what_start_does_first() {
        let ctx = egui::Context::default();
        let source = FakeLive::scripted(vec![
            LiveEvent::Ready(Session {
                node: "00000000000000a1".to_owned(),
                abi: 10,
                operator: "operator@example.com".to_owned(),
                keys: Vec::new(),
                telemetry: Vec::new(),
            }),
            publication("app/robot/pose", pose(1.0, 1.0, 0.0), 0.0),
        ]);
        let closes = source.closes();
        let starts = source.starts();
        let mut live = LiveState::with(Box::new(source));
        let target = DeployTarget::remote("https://e.example.com", "00000000000000a1");

        live.start(target.clone());
        live.poll(&ctx);
        assert_eq!(live.status, LiveStatus::Streaming);
        assert_eq!(
            closes.get(),
            1,
            "an idle source is closed too, idempotently"
        );

        // The second session: one more close, and the state is `Opening`
        // rather than the previous session's `Streaming` or a `Closed`
        // left behind by the close that just happened.
        live.start(target.clone());
        assert_eq!(closes.get(), 2, "the previous session was closed");
        assert_eq!(starts.borrow().len(), 2);
        assert_eq!(live.status, LiveStatus::Opening);
        assert!(live.is_active());
        assert_eq!(
            live.session, None,
            "the previous `ready` does not carry over"
        );
    }

    /// Restarting is a fresh trace: a second session is a new clock
    /// origin and possibly a new payload, and splicing them would draw a
    /// line through two unrelated runs.
    #[test]
    fn restarting_discards_the_previous_trace() {
        let ctx = egui::Context::default();
        let mut live = LiveState::with(Box::new(FakeLive::scripted(vec![
            publication("app/robot/pose", pose(1.0, 1.0, 0.0), 500.0),
            LiveEvent::Probe(2.0),
        ])));
        live.start(DeployTarget::remote(
            "https://e.example.com",
            "00000000000000a1",
        ));
        live.poll(&ctx);
        assert_eq!(live.samples, 3);
        assert_eq!(live.latency.n, 1);

        live.start(DeployTarget::remote(
            "https://e.example.com",
            "00000000000000a2",
        ));
        assert_eq!(live.samples, 0);
        assert_eq!(live.latency.n, 0);
        assert!(live.recorder.trace("x").is_none());
        assert_eq!(live.covered_s(), 0.0);
    }

    /// The desktop build has no socket and says where watching happens.
    #[test]
    fn the_native_source_refuses_with_the_cli_instead() {
        let ctx = egui::Context::default();
        let mut live = LiveState::new();
        live.start(DeployTarget::remote(
            "https://e.example.com",
            "00000000000000a1",
        ));
        live.poll(&ctx);
        let LiveStatus::Closed(Some(reason)) = &live.status else {
            panic!("the desktop source must refuse: {:?}", live.status);
        };
        assert!(reason.contains("aluda deploy"), "{reason}");
        assert!(reason.contains("WebSocket"), "{reason}");
        assert!(
            !reason.contains("C7"),
            "no rung may be named, not even as one to come: {reason}"
        );
    }

    #[test]
    fn live_metrics_use_the_reference_arithmetic_over_what_arrived() {
        let mut rec = Recorder::new();
        // An L: (0,0) → (0.25,0) → (0.25,0.25). Every leg is 0.25 and
        // every value is exactly representable, so 0.5 is an exact
        // expectation and not a rounded one.
        for (i, (x, y)) in [(0.0, 0.0), (0.25, 0.0), (0.25, 0.25)].iter().enumerate() {
            let t = i as f64 * 0.01;
            rec.push("x", t, *x);
            rec.push("y", t, *y);
            rec.push("theta", t, 0.9);
        }
        for (i, (r, l)) in [(12.0, 11.0), (5.0, 5.0), (-12.0, 1.0)].iter().enumerate() {
            rec.push("w_r", i as f64 * 0.01, *r);
            rec.push("w_l", i as f64 * 0.01, *l);
        }
        let m = metrics(&rec, (0.25, 0.25), 12.0).expect("a pose trace yields metrics");
        assert_eq!(m.final_error_m, 0.0);
        assert_eq!(m.path_length_m.to_bits(), 0.5_f64.to_bits());
        assert_eq!(
            m.path_length_m,
            path_length(rec.trace("x").unwrap(), rec.trace("y").unwrap())
        );
        assert_eq!(m.final_heading_rad, 0.9);
        assert_eq!(m.min_distance_m, 0.0);
        assert_eq!(m.n_lim, 2, "the first and last wheels samples saturate");
        assert_eq!(m.wheel_limit_time_s, 0.02);
        assert_eq!(m.poses, 3);
        // The sample time of the crossing, not §4.1's interpolation.
        assert_eq!(m.time_to_within_2cm_s, Some(0.02));

        // No pose trace: no metrics, rather than zeroes that read as a
        // robot sitting on its goal.
        let mut wheels_only = Recorder::new();
        wheels_only.push("w_r", 0.0, 1.0);
        assert_eq!(metrics(&wheels_only, (0.0, 0.0), 12.0), None);
        assert_eq!(metrics(&Recorder::new(), (0.0, 0.0), 12.0), None);
    }

    #[test]
    fn a_trace_that_never_converges_has_no_crossing_time() {
        let mut rec = Recorder::new();
        for i in 0..5 {
            rec.push("x", i as f64 * 0.01, 0.0);
            rec.push("y", i as f64 * 0.01, 0.0);
        }
        // Goal a metre away and never approached.
        let m = metrics(&rec, (1.0, 0.0), 12.0).expect("metrics");
        assert_eq!(m.time_to_within_2cm_s, None);
        assert_eq!(m.final_error_m, 1.0);
        assert_eq!(m.n_lim, 0, "no wheels trace is no saturation, not a guess");

        // A trace that starts inside the threshold reports its first
        // sample's own time.
        let mut inside = Recorder::new();
        inside.push("x", 1.5, 0.0);
        inside.push("y", 1.5, 0.0);
        let m = metrics(&inside, (0.001, 0.0), 12.0).expect("metrics");
        assert_eq!(m.time_to_within_2cm_s, Some(1.5));
    }

    /// The §7.5 trajectory rows are judged; the timing rows are
    /// informative. Both halves are asserted, because a profile that
    /// quietly judged timing would be claiming the page closed the loop.
    #[test]
    fn the_live_tolerances_are_the_7_5_trajectory_rows_only() {
        assert_eq!(LIVE_WATCH.final_error_m, 0.005);
        assert_eq!(LIVE_WATCH.path_length_m, 0.010);
        assert_eq!(LIVE_WATCH.final_heading_rad, 0.03);

        let base = report(0.001, 3.5, 1.57, Some(5.0));
        let m = LiveMetrics {
            final_error_m: 0.001,
            time_to_within_2cm_s: Some(9.0),
            path_length_m: 3.5,
            n_lim: 900,
            wheel_limit_time_s: 9.0,
            final_heading_rad: 1.57,
            min_distance_m: 0.001,
            poses: 1500,
        };
        let c = compare(
            Some(&m),
            Some(Baseline {
                name: "tc1_nominal",
                report: &base,
                span_s: 15.0,
            }),
            15.0,
            &LIVE_WATCH,
        );
        let verdict = c.verdict().expect("a complete trace is judged");
        let judged: Vec<&str> = verdict
            .rows
            .iter()
            .filter(|r| r.tolerance.is_some())
            .map(|r| r.name)
            .collect();
        assert_eq!(
            judged,
            ["final_error_m", "path_length_m", "final_heading_rad"],
            "the timing rows must stay informative: the page does not close the loop"
        );
        // Wildly off timing, and still a pass, because those rows are not
        // judged — and the headline says it is not a rung.
        assert!(c.is_pass(), "{:?}", verdict.rows);
        assert!(c.headline().contains("Not a rung"), "{}", c.headline());
        assert!(!c.headline().contains("C7"));
        for name in [
            "time_to_within_2cm_s",
            "n_lim",
            "wheel_limit_time_s",
            "min_distance_m",
        ] {
            let r = verdict.rows.iter().find(|r| r.name == name).expect(name);
            assert_eq!(r.tolerance, None, "{name} must be informative");
            assert!(r.pass, "{name} informative rows always pass");
        }
    }

    #[test]
    fn a_trajectory_outside_the_tolerance_fails_the_row_and_the_verdict() {
        // A zero baseline error, so the delta is the measured value
        // exactly and the bound is tested on the bit rather than near it.
        let base = report(0.0, 3.5, 1.57, Some(5.0));
        let baseline = Baseline {
            name: "tc1_nominal",
            report: &base,
            span_s: 15.0,
        };
        let mut m = LiveMetrics {
            final_error_m: 0.0,
            time_to_within_2cm_s: Some(5.0),
            path_length_m: 3.5,
            n_lim: 7,
            wheel_limit_time_s: 0.07,
            final_heading_rad: 1.57,
            min_distance_m: 0.0,
            poses: 1500,
        };
        // Exactly on the bound passes (`|delta| <= tol`).
        m.final_error_m = 0.005;
        let c = compare(Some(&m), Some(baseline), 15.0, &LIVE_WATCH);
        assert!(c.is_pass(), "a delta of exactly the tolerance passes");

        // One micrometre past it does not.
        m.final_error_m = 0.005_001;
        let c = compare(Some(&m), Some(baseline), 15.0, &LIVE_WATCH);
        assert!(!c.is_pass());
        let verdict = c.verdict().expect("rows");
        let row = verdict
            .rows
            .iter()
            .find(|r| r.name == "final_error_m")
            .expect("the row");
        assert!(!row.pass);
        assert_eq!(row.golden, Some(0.0));
        assert_eq!(row.measured, Some(0.005_001));
        assert_eq!(row.tolerance, Some(0.005));
        assert!(
            row.delta.is_some_and(|d| d > 0.005),
            "the delta is measured - golden: {:?}",
            row.delta
        );
        assert!(c.headline().contains("1 judged row(s)"), "{}", c.headline());
        assert!(!verdict.pass);
    }

    /// `row`'s one-side-absent rule, which is the only place a missing
    /// value can be mistaken for agreement.
    #[test]
    fn a_missing_value_passes_only_when_both_sides_are_missing() {
        // Neither converged (TC-3's shape): judged and passing.
        let neither = row("time_to_within_2cm_s", None, None, Some(0.15));
        assert!(neither.pass);
        assert_eq!(neither.delta, None);
        // One side only: not a pass.
        assert!(!row("time_to_within_2cm_s", Some(5.0), None, Some(0.15)).pass);
        assert!(!row("time_to_within_2cm_s", None, Some(5.0), Some(0.15)).pass);
        // Informative, whatever is missing.
        assert!(row("min_distance_m", Some(5.0), None, None).pass);
    }

    /// No simulated run is the absence of a verdict, said in those words.
    #[test]
    fn no_simulated_run_is_not_a_pass() {
        let m = LiveMetrics {
            final_error_m: 0.0,
            time_to_within_2cm_s: None,
            path_length_m: 0.0,
            n_lim: 0,
            wheel_limit_time_s: 0.0,
            final_heading_rad: 0.0,
            min_distance_m: 0.0,
            poses: 1,
        };
        let c = compare(Some(&m), None, 1.0, &LIVE_WATCH);
        assert_eq!(c, Comparison::NoBaseline);
        assert!(!c.is_pass(), "no baseline must never read as a pass");
        assert!(c.verdict().is_none(), "and there are no rows to misread");
        let text = c.headline();
        assert!(
            text.contains("no simulated run to compare against"),
            "{text}"
        );
        assert!(text.contains("run a scenario"), "{text}");
        assert!(text.contains("rather than a pass"), "{text}");

        // And no telemetry is its own answer, also not a pass.
        let c = compare(None, None, 0.0, &LIVE_WATCH);
        assert_eq!(c, Comparison::NoTelemetry);
        assert!(!c.is_pass());
        assert!(
            c.headline().contains("nothing is claimed"),
            "{}",
            c.headline()
        );
    }

    /// A partial trace is reported and not judged: the §4.1 metrics are
    /// defined over a whole run, so a three-second slice of a fifteen
    /// second scenario would fail every row for the wrong reason.
    #[test]
    fn a_partial_trace_is_reported_and_not_judged() {
        let base = report(0.001, 3.5, 1.57, Some(5.0));
        let baseline = Baseline {
            name: "tc1_nominal",
            report: &base,
            span_s: 15.0,
        };
        let m = LiveMetrics {
            final_error_m: 1.9,
            time_to_within_2cm_s: None,
            path_length_m: 0.6,
            n_lim: 300,
            wheel_limit_time_s: 3.0,
            final_heading_rad: 0.8,
            min_distance_m: 1.9,
            poses: 300,
        };
        let c = compare(Some(&m), Some(baseline), 3.0, &LIVE_WATCH);
        let Comparison::Partial {
            covered_s, span_s, ..
        } = &c
        else {
            panic!("a short trace must be Partial: {c:?}");
        };
        assert_eq!(*covered_s, 3.0);
        assert_eq!(*span_s, 15.0);
        assert!(!c.is_pass(), "a partial trace is not a pass");
        let verdict = c.verdict().expect("the rows are still shown");
        assert!(
            verdict.rows.iter().all(|r| r.tolerance.is_none()),
            "nothing is judged while the trace is short"
        );
        // The numbers are still there to look at.
        let row = verdict
            .rows
            .iter()
            .find(|r| r.name == "final_error_m")
            .expect("row");
        assert_eq!(row.measured, Some(1.9));
        assert_eq!(row.delta, Some(1.9 - 0.001));
        let text = c.headline();
        assert!(text.contains("3.00 s of tc1_nominal's 15.00 s"), "{text}");

        // One controller interval short is complete enough to judge: the
        // page stamps arrival, so the last publication can land late.
        let c = compare(Some(&m), Some(baseline), 15.0 - SPAN_SLACK_S, &LIVE_WATCH);
        assert!(matches!(c, Comparison::Judged { .. }), "{c:?}");
        assert_eq!(SPAN_SLACK_S, 0.01);
        // Two intervals short is not.
        let c = compare(
            Some(&m),
            Some(baseline),
            15.0 - 2.0 * SPAN_SLACK_S,
            &LIVE_WATCH,
        );
        assert!(matches!(c, Comparison::Partial { .. }), "{c:?}");
    }
}
