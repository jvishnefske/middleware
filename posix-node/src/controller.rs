//! The controller: the request service and the running payload, as one
//! synchronous state machine the shell drives. It does what the base
//! firmwares' controller loops do (rp-base's `shell/controller.rs`,
//! esp-base's), minus the waiting: the shell ([`crate::shell`]) owns the
//! links and the timer and calls in.
//!
//! * [`Controller::boot`] logs what the flash holds, publishes the status
//!   and starts an installed payload, as a board does at power-up.
//! * [`Controller::request_via`] routes one request with `esp_base::serve`
//!   (rp-base's `requests::handle`): `sys/...` and keys nothing serves to
//!   the [`Service`]; a key the running payload serves to
//!   `Payload::request` with a 512-byte reply
//!   (`esp_base::serve::REPLY_CAPACITY`) and the request's meta; the last
//!   run's keys while none runs `Unavailable`. A start the service
//!   answers [`Reply::Start`] loads the image (read from the store,
//!   compiled, instantiated against a [`PiDevice`] under the configured
//!   [`Limits`]) and answers `Ok` once it runs, `Internal` if it failed. A
//!   trap (in a request too, answered `Internal`), `sys/payload/stop`, a
//!   `begin` or an activated commit ends the run; the service keeps the
//!   keys it served.
//! * [`Controller::publication`] delivers a publication when the payload
//!   subscribed to the key (`esp_base::dispatch::route_publication`).
//! * [`Controller::poll`] fires due timers, hands at most `MAX_EVENTS`
//!   queued events to `on_irq` and runs `tick` when it is due, and looks
//!   for an accepted key while one is pending
//!   ([`Controller::set_provision`]); [`Controller::next_wake_us`] says
//!   when to poll next.
//! * [`Controller::drain`] takes what to send: the payload's publications
//!   and log lines, the service's notes on `sys/log` and every status
//!   change on `sys/payload/status`, oldest first, in a bounded outbox.
//!
//! * ABI 9 drivers ([`crate::driver`]): what the payload publishes on a
//!   driver point's `drv/<point>` key goes to [`Driver::write`], never to
//!   the outbox; what [`Driver::poll`] reads is delivered on `drv/<point>`
//!   when the payload subscribed (its binding put it there), with a
//!   snapshot of every input right after a start; `sys/manifest/cm` lists
//!   the points; a start whose driver targets name a missing point, or
//!   one of another kind or direction, fails ([`crate::driver::check_binding`]).
//!
//! * Claiming a node that has no serial port of its own
//!   ([`crate::provision`]): `sys/trust/propose` keeps a key pending and
//!   answers its fingerprint, [`crate::provision::STATUS`] answers the
//!   node's own record, and a key the operator accepted on the machine is
//!   pinned here through the local claim path. Every line those log names
//!   the key's fingerprint and never a caller: a Zenoh request carries no
//!   authenticated principal.
//!
//! * Deploying from the mesh ([`Via::Mesh`], the responders of
//!   [`crate::sysnode`]): because a Zenoh query names no principal, the
//!   gateway's updater gate can never admit one, so the deploy keys come
//!   here instead and the node gates them on its own pinned key.
//!   `sys/payload/start` and `sys/payload/stop` must carry a signed
//!   control request ([`Controller::gate_control`]); a `sys/payload/bind`
//!   must be signed too, and a `sys/loader/begin` stages beside the
//!   running payload rather than stopping it, because the dispatcher
//!   stages for these requests ([`Via::staging`]). A commit already needs
//!   the pinned key's signature on a claimed node, on every link.
//!
//! * Native payloads ([`crate::native`], when the node takes them):
//!   `sys/native/*` goes to the host, which gates it on the pinned key on
//!   every link; a request on a key that is not `sys/...` and that no WASM
//!   payload serves is forwarded to the running native payload; what it
//!   publishes and logs leaves through the same outbox; publications from
//!   the links reach it too.
//!
//! There is no heap check before a start (`esp_base::start`): the node
//! runs on an operating system with virtual memory, and the payload's
//! linear memory is capped by [`Limits::max_memory_bytes`].

use embedded_storage::nor_flash::NorFlash;
use esp_base::dispatch::{route_publication, tick_delay};
use esp_base::periph::overflow_report;
use esp_base::serve::{REPLY_CAPACITY, Route, ServedKeys, payload_reply, route_request};
use esp_base::store::StoreError;
use middleware::Key;
use middleware::loader::trust::{ControlOp, SignedControl, TrustState};
use middleware::loader::{PayloadStatus, keys};
use middleware::serial::frame::MAX_RAW_FRAME;
use middleware::transport::{HandlerError, RequestMeta};
use middleware::wasm_abi::events::MAX_EVENTS;
use wasm_host::{Compiled, Limits, LoadError, Payload, Trap};

use crate::device::{Clock, OUTBOX, Out, Outbox, PiDevice};
use crate::driver::{Driver, NoDriver, check_binding, index_of};
use crate::flash::Durable;
use crate::service::{Boot, Facts, Handled, Reply, Service, StartFailure};

/// Room for the controller's own lines beside a payload call's outbox.
pub const CONTROL_OUTBOX: usize = OUTBOX + 16;

/// Which link a request arrived on. The node asks different things of
/// each, because they have authenticated different amounts:
///
/// * [`Via::Serial`] — the node's own serial port. Physical access, so
///   nothing is signed (trust on first use), as on a board.
/// * [`Via::Gateway`] — the gateway's link (`gw/sys`). The gateway has
///   already matched the caller's mTLS principal against its updaters and
///   verified the signature on a control request, and it strips the body
///   before forwarding (`gateway::update::UpdateGate::admit`), so the node
///   sees an authorised request with no signature left in it. A board
///   treats this link the same way (`firmware::ota::admit` gates
///   `Origin::Air`, never `Origin::Gateway`).
/// * [`Via::Mesh`] — a Zenoh responder for the node's own keys
///   ([`crate::sysnode`]). A Zenoh query carries no authenticated
///   principal (`src/zenoh.rs`), so nothing upstream of the node has
///   vouched for it: a claimed node verifies the operator's signature
///   itself, against the key it pinned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Via {
    /// The local serial port.
    Serial,
    /// The gateway's link.
    Gateway,
    /// A Zenoh responder for the node's own keys.
    Mesh,
}

impl Via {
    /// Whether the request came from off the board rather than from the
    /// local serial port: what `sys/cert/*` and `sys/os/*` call `network`
    /// (see [`crate::os`]).
    pub const fn network(self) -> bool {
        !matches!(self, Via::Serial)
    }

    /// Whether the dispatcher stages (`Context::staging`): only from the
    /// mesh, the one link that authenticated nothing, where a
    /// `sys/loader/begin` must not stop the running payload and an
    /// unsigned bind must be refused ([`crate::service::Service::handle_from`]).
    pub const fn staging(self) -> bool {
        matches!(self, Via::Mesh)
    }
}

/// The control command a deploy key names, if any (`firmware::ota`'s
/// `control_op`): the two keys whose body is a [`SignedControl`] over the
/// network and empty on the wire to the dispatcher.
fn control_op(key: Key<'_>) -> Option<ControlOp> {
    if key == keys::START {
        Some(ControlOp::Start)
    } else if key == keys::STOP {
        Some(ControlOp::Stop)
    } else {
        None
    }
}

/// Why a start failed.
#[derive(Debug)]
enum StartError {
    Store(StoreError),
    Load(LoadError),
    Driver(String),
}

impl core::fmt::Display for StartError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            StartError::Store(e) => write!(f, "{e}"),
            StartError::Load(e) => write!(f, "{e}"),
            StartError::Driver(e) => write!(f, "driver: {e}"),
        }
    }
}

/// The node's state (module docs).
pub struct Controller<F, C: Clock + 'static> {
    svc: Service<F>,
    payload: Option<Payload<PiDevice<C>>>,
    clock: C,
    limits: Limits,
    outbox: Outbox,
    published: Option<PayloadStatus>,
    events_dropped: u32,
    driver: Box<dyn Driver>,
    os: Option<crate::os::OsUpdates>,
    certs: Option<crate::cert::CertStore>,
    provision: Option<crate::provision::Provision>,
    native: Option<crate::native::NativeHost>,
}

impl<F: NorFlash + Durable, C: Clock + Clone + 'static> Controller<F, C> {
    /// Opens the service on `flash`; payloads run under `limits` with
    /// `clock`.
    pub fn open(flash: F, facts: Facts, limits: Limits, clock: C) -> (Self, Boot) {
        Self::open_with_driver(flash, facts, limits, clock, Box::new(NoDriver))
    }

    /// [`Controller::open`] with `driver`'s control-module points (the
    /// manifest names them when `facts` does: [`crate::facts_with_driver`]).
    pub fn open_with_driver(
        flash: F,
        facts: Facts,
        limits: Limits,
        clock: C,
        driver: Box<dyn Driver>,
    ) -> (Self, Boot) {
        let (svc, boot) = Service::open(flash, facts);
        let ctl = Controller {
            svc,
            payload: None,
            clock,
            limits,
            outbox: Outbox::with_capacity(CONTROL_OUTBOX),
            published: None,
            events_dropped: 0,
            driver,
            os: None,
            certs: None,
            provision: None,
            native: None,
        };
        (ctl, boot)
    }

    /// Logs the start, publishes the status and starts an installed
    /// payload.
    pub fn boot(&mut self, boot: &Boot) {
        let node = crate::node_id::hex(self.svc.node());
        self.outbox.log(&format!(
            "mw-posix-node {} up: node {node}, capacity {} bytes",
            env!("CARGO_PKG_VERSION"),
            self.svc.capacity()
        ));
        let installed = match boot.installed {
            Some(Ok(h)) => format!("payload: {} bytes installed", h.len),
            Some(Err(e)) => format!("payload: none ({e})"),
            None => "payload: store unavailable".to_owned(),
        };
        self.outbox.log(&installed);
        match boot.trust {
            None => self
                .outbox
                .log("trust: record unreadable; installs refused"),
            Some(p) => self.outbox.log(&format!("trust: {:?}", p.trust)),
        }
        if self.svc.state().startable() {
            let _ = self.start();
        }
        let trust = self.svc.trust_state();
        if let Some(n) = self.native.as_mut() {
            n.boot(trust.as_ref());
        }
        self.settle();
    }

    /// The payload status.
    pub fn status(&self) -> PayloadStatus {
        self.svc.status()
    }

    /// Whether a payload runs.
    pub fn running(&self) -> bool {
        self.payload.is_some()
    }

    /// The clock payloads run on.
    pub fn clock(&self) -> &C {
        &self.clock
    }

    /// The service (its state and store).
    pub fn service(&self) -> &Service<F> {
        &self.svc
    }

    /// The driver.
    pub fn driver(&mut self) -> &mut dyn Driver {
        self.driver.as_mut()
    }

    /// Handles one request: the reply body or the error.
    /// The Linux A/B root's update state; without one `sys/os/*` is
    /// `NotFound`.
    pub fn set_os(&mut self, os: crate::os::OsUpdates) {
        self.os = Some(os);
    }

    /// The board's certificate store (`sys/cert/*`).
    pub fn set_certs(&mut self, certs: crate::cert::CertStore) {
        self.certs = Some(certs);
    }

    /// The store that claims a node with no serial port of its own
    /// ([`crate::provision`]). Without one, `sys/trust/propose` and
    /// `sys/node/status` are `NotFound`.
    pub fn set_provision(&mut self, provision: crate::provision::Provision) {
        self.provision = Some(provision);
    }

    /// The native payload host (`sys/native/*`, [`crate::native`]). Set it
    /// before [`Controller::boot`], which starts an installed native
    /// payload. Without one, `sys/native/*` is `NotFound`.
    pub fn set_native(&mut self, native: crate::native::NativeHost) {
        self.native = Some(native);
    }

    /// The native payload host, if the node has one.
    pub fn native(&self) -> Option<&crate::native::NativeHost> {
        self.native.as_ref()
    }

    /// Whether a key is pinned. Only the node itself can see this: the
    /// trust record is in its own flash, under its lock.
    fn claimed(&self) -> bool {
        matches!(
            self.svc.trust_state(),
            Some(middleware::loader::trust::TrustState::Claimed { .. })
        )
    }

    /// What the node says about itself ([`crate::provision::NodeRecord`]):
    /// its id and host, the key its flash pinned and the key waiting for an
    /// accept. The `sys/node/status` answer adds the seconds since boot;
    /// the announcements to come carry the same lines without it.
    pub fn node_record(&self) -> crate::provision::NodeRecord {
        let pinned = match self.svc.trust_state() {
            Some(middleware::loader::trust::TrustState::Claimed { key, .. }) => Some(key),
            _ => None,
        };
        let pending = self.provision.as_ref().and_then(|p| p.pending_record());
        crate::provision::NodeRecord::new(
            crate::node_id::hex(self.svc.node()),
            crate::provision::host_name(),
        )
        .with_trust(pinned.as_ref(), pending.as_ref())
    }

    /// A request from the gateway's link (what `gw/sys` forwards).
    pub fn request(
        &mut self,
        key: Key<'_>,
        body: &[u8],
        meta: &RequestMeta<'_>,
    ) -> Result<Vec<u8>, HandlerError> {
        self.request_via(key, body, meta, Via::Gateway)
    }

    /// A request from the link `via` ([`Via`]): which decides whether
    /// `sys/cert/*` and `sys/os/*` need a signature (`network`), whether
    /// a deploy control request needs one ([`Controller::gate_control`]),
    /// and whether the dispatcher stages.
    pub fn request_via(
        &mut self,
        key: Key<'_>,
        body: &[u8],
        meta: &RequestMeta<'_>,
        via: Via,
    ) -> Result<Vec<u8>, HandlerError> {
        let network = via.network();
        let mut out = vec![0u8; MAX_RAW_FRAME];
        if key.as_str().starts_with("sys/cert/") {
            let trust = self.svc.trust_state();
            let r = match self.certs.as_ref() {
                Some(c) => c.handle(key, body, trust.as_ref(), network, &mut out),
                None => Err(HandlerError::NotFound),
            };
            return r.and_then(|n| {
                out.get(..n)
                    .map(<[u8]>::to_vec)
                    .ok_or(HandlerError::BufferTooSmall)
            });
        }
        if key.as_str() == crate::provision::PROPOSE {
            // Whether a key is pinned is the controller's to say: the trust
            // record is in the node's own flash.
            let claimed = self.claimed();
            let r = match self.provision.as_mut() {
                Some(p) => p.propose(body, claimed, &mut out),
                None => Err(HandlerError::NotFound),
            };
            if let Ok(n) = r {
                let fp = String::from_utf8_lossy(&out[..n]).into_owned();
                self.outbox.log(&format!(
                    "trust: key {fp} proposed; accept it on the machine"
                ));
            }
            return r.and_then(|n| {
                out.get(..n)
                    .map(<[u8]>::to_vec)
                    .ok_or(HandlerError::BufferTooSmall)
            });
        }
        if key.as_str() == crate::provision::STATUS {
            // Read-only: the body is ignored. `up` is the node's own clock,
            // so a caller times a boot without a relay.
            let record = self
                .node_record()
                .with_up(crate::provision::uptime_seconds());
            return Ok(record.to_string().into_bytes());
        }
        if key.as_str().starts_with("sys/os/") {
            let trust = self.svc.trust_state();
            let chips = crate::os::cert_targets(crate::service::CHIP, None);
            let r = match self.os.as_mut() {
                Some(os) => os.handle(key, body, trust.as_ref(), &chips, network, &mut out),
                None => Err(HandlerError::NotFound),
            };
            return r.and_then(|n| {
                out.get(..n)
                    .map(<[u8]>::to_vec)
                    .ok_or(HandlerError::BufferTooSmall)
            });
        }
        if key.as_str().starts_with(middleware::native::PREFIX) {
            let trust = self.svc.trust_state();
            let r = match self.native.as_mut() {
                Some(n) => n.handle(key, body, trust.as_ref(), network, &mut out),
                None => Err(HandlerError::NotFound),
            };
            self.settle();
            return r.and_then(|n| {
                out.get(..n)
                    .map(<[u8]>::to_vec)
                    .ok_or(HandlerError::BufferTooSmall)
            });
        }
        if key == keys::CONTROL_MODULES {
            let n = crate::driver::serve_page(self.driver.points(), body, &mut out)?;
            out.truncate(n);
            return Ok(out);
        }
        // A deploy control request off the mesh: the node's own signature
        // gate, and the body stripped before dispatch.
        let body = match control_op(key).filter(|_| via == Via::Mesh) {
            Some(op) => {
                self.gate_control(key, op, body)?;
                &[][..]
            }
            None => body,
        };
        let running = self.payload.is_some() && self.svc.status() == PayloadStatus::Running;
        let route = match self.payload.as_ref() {
            Some(p) if running => route_request(key, PayloadStatus::Running, p.serves()),
            _ => self.svc.route_idle(key),
        };
        // A key that is not the node's own and that no WASM payload serves
        // is the native payload's to answer, while one runs.
        let wasm_serves = matches!(route, Route::Payload | Route::Refuse(_));
        if !key.as_str().starts_with("sys/")
            && !wasm_serves
            && let Some(n) = self.native.as_mut().filter(|n| n.running())
        {
            let answer = n.request(key, body);
            self.settle();
            return answer;
        }
        let result = match route {
            Route::Payload if running => self.ask_payload(key, body, meta, &mut out),
            Route::Refuse(e) => Err(e),
            Route::System | Route::Payload => self.ask_service(key, body, &mut out, via.staging()),
        };
        self.settle();
        result.and_then(|n| {
            out.get(..n)
                .map(<[u8]>::to_vec)
                .ok_or(HandlerError::BufferTooSmall)
        })
    }

    /// A request on a key the running payload serves.
    fn ask_payload(
        &mut self,
        key: Key<'_>,
        body: &[u8],
        meta: &RequestMeta<'_>,
        out: &mut [u8],
    ) -> Result<usize, HandlerError> {
        let Some(p) = self.payload.as_mut() else {
            return Err(HandlerError::NotFound);
        };
        let cap = out.len().min(REPLY_CAPACITY);
        let result = p.request(key, body, meta, out.get_mut(..cap).unwrap_or_default());
        let trap = result.as_ref().err().cloned();
        let answered = payload_reply(result);
        if answered.trapped {
            let what = trap.map_or_else(|| "poisoned".to_owned(), |t| t.to_string());
            self.outbox.log(&format!(
                "payload trapped on request {}: {what}",
                key.as_str()
            ));
            self.svc.trapped();
            self.end_run();
        }
        answered.reply
    }

    /// A deploy control request (`sys/payload/start`, `sys/payload/stop`)
    /// off the mesh. Over the network, on a CLAIMED node, it must carry a
    /// [`SignedControl`] verified against the pinned key with a counter
    /// above the last accepted; the body is then stripped to empty before
    /// dispatch, and the new counter persisted. Unclaimed, or over the
    /// local serial port, no signature is needed (trust on first use, and
    /// physical access).
    ///
    /// The counter is persisted *before* the request acts
    /// ([`Service::accept_control`]), so a captured request cannot act
    /// twice, not even across a restart; a counter that cannot be saved
    /// refuses the request rather than acting on it. The caller strips the
    /// body whatever this answers, because the dispatcher takes none on
    /// these keys (`middleware::loader::Command::parse`) — the gateway and
    /// the firmwares' air path strip it the same way
    /// (`gateway::update`, `firmware::ota::Admission::Control`).
    ///
    /// `Unavailable` when the trust record could not be read: a node that
    /// does not know whether it is claimed refuses rather than guesses.
    fn gate_control(
        &mut self,
        key: Key<'_>,
        op: ControlOp,
        body: &[u8],
    ) -> Result<(), HandlerError> {
        let trust = self.svc.trust_state().ok_or(HandlerError::Unavailable)?;
        if !matches!(trust, TrustState::Claimed { .. }) {
            return Ok(());
        }
        let Ok(Some(auth)) = SignedControl::parse_body(body) else {
            self.outbox.log(&format!(
                "trust: {} over the mesh must be signed by the pinned key",
                key.as_str()
            ));
            return Err(HandlerError::Denied);
        };
        let target = crate::os::control_target(self.svc.node());
        let next = match trust.accept_control(self.svc.state().control(), op, &target, &auth) {
            Ok(n) => n,
            Err(e) => {
                self.outbox.log(&format!(
                    "trust: {} refused (signature for this node and command, or counter not above the last)",
                    key.as_str()
                ));
                return Err(e);
            }
        };
        match self.svc.accept_control(next) {
            Ok(()) => {
                self.outbox.log(&format!(
                    "trust: signed {} accepted, counter {}",
                    key.as_str(),
                    next.0
                ));
                Ok(())
            }
            Err(e) => {
                self.outbox.log(&format!(
                    "trust: control counter not saved ({e}); {} ignored",
                    key.as_str()
                ));
                Err(HandlerError::Internal)
            }
        }
    }

    /// A request for the service (`sys/...`, or a key nothing serves),
    /// dispatched with `staging` ([`Service::handle_from`]).
    fn ask_service(
        &mut self,
        key: Key<'_>,
        body: &[u8],
        out: &mut [u8],
        staging: bool,
    ) -> Result<usize, HandlerError> {
        let Handled { reply, stop, notes } = self.svc.handle_from(key, body, out, staging);
        for note in &notes {
            self.outbox.log(&note.to_string());
        }
        if stop && self.payload.is_some() {
            self.end_run();
            self.outbox.log("payload stopped");
        }
        match reply {
            Reply::Start => self.start().map(|()| 0),
            Reply::Now(r) => r,
        }
    }

    /// A publication from a link: delivered when the running payload
    /// subscribed to `key`.
    pub fn publication(&mut self, key: Key<'_>, body: &[u8]) {
        let state = self.svc.state();
        let delivered = match self.payload.as_mut() {
            Some(p) if route_publication(&state, key, p.subscriptions()) => {
                p.deliver(key, body).map(|_| ())
            }
            _ => Ok(()),
        };
        if let Err(trap) = delivered {
            self.trapped(&trap);
        }
        // The native payload filters for itself: it has no subscription
        // table on the node. Never the node's own keys.
        if !key.as_str().starts_with("sys/")
            && let Some(n) = self.native.as_mut()
        {
            n.deliver(key, body);
        }
        self.settle();
    }

    /// Fires due timers, dispatches queued events and runs a due tick, and
    /// looks for an accepted key; first, what the driver read.
    pub fn poll(&mut self) {
        self.poll_provision();
        let trust = self.svc.trust_state();
        if let Some(n) = self.native.as_mut() {
            n.poll(trust.as_ref());
        }
        let readings = self.driver.poll(self.clock.now_us());
        self.deliver_driver(readings);
        let result = match self.payload.as_mut() {
            Some(p) => Self::run_due(p, &self.clock, &mut self.events_dropped, &mut self.outbox),
            None => Ok(()),
        };
        if let Err(trap) = result {
            self.trapped(&trap);
        }
        self.settle();
    }

    fn run_due(
        p: &mut Payload<PiDevice<C>>,
        clock: &C,
        dropped: &mut u32,
        outbox: &mut Outbox,
    ) -> Result<(), Trap> {
        p.device().fire_timers();
        for _ in 0..MAX_EVENTS {
            let Some(event) = p.device().pop_event() else {
                break;
            };
            p.dispatch(event)?;
        }
        let overflow = p.device().overflow();
        if let Some(n) = overflow_report(*dropped, overflow) {
            outbox.log(&format!("event queue full: {n} events dropped"));
        }
        *dropped = overflow;
        p.tick((clock.now_us() / 1000) as u32).map(|_| ())
    }

    /// Delivers driver readings on their points' keys, to a payload bound
    /// to them.
    fn deliver_driver(&mut self, readings: Vec<(usize, Vec<u8>)>) {
        let Some(p) = self.payload.as_mut() else {
            return;
        };
        let mut trap = None;
        for (i, msg) in readings {
            let Some(point) = self.driver.points().get(i) else {
                continue;
            };
            // A point whose key would be too long is carried nowhere.
            let Some(key) = wasm_host::channels::driver_key(&point.name) else {
                continue;
            };
            let Ok(k) = Key::new(&key) else { continue };
            if !p.subscriptions().any(|s| s == key.as_str()) {
                continue;
            }
            if let Err(t) = p.deliver(k, &msg) {
                trap = Some(t);
                break;
            }
        }
        if let Some(t) = trap {
            self.trapped(&t);
        }
    }

    /// A payload publication: to the driver on a `drv/<point>` key, to the
    /// outbox otherwise.
    fn forward(driver: &mut dyn Driver, outbox: &mut Outbox, now_us: u64, o: Out) {
        if !o.key.starts_with("drv/") {
            outbox.push_out(o);
            return;
        }
        // Never to a link, even for a point this driver does not have.
        let point = Key::new(&o.key)
            .ok()
            .and_then(|k| middleware::loader::binding::driver_point(k).map(str::to_owned));
        let index = point.as_deref().and_then(|p| index_of(driver.points(), p));
        let result = match index {
            Some(i) => driver.write(i, &o.payload, now_us),
            None => Err(crate::driver::DriverError::NotWritable),
        };
        if let Err(e) = result {
            outbox.log(&format!("driver {}: {}: {e:?}", driver.name(), o.key));
        }
    }

    /// A pending key the operator accepted on the machine is pinned here,
    /// through the local claim path (as over the serial port).
    fn poll_provision(&mut self) {
        let outbox = &mut self.outbox;
        let Some(key) = self
            .provision
            .as_mut()
            .and_then(|p| p.take_accepted(&mut |m| outbox.log(m)))
        else {
            return;
        };
        let fp = crate::provision::fingerprint(&key);
        let claim = self.request_via(
            middleware::loader::keys::TRUST_CLAIM,
            key.as_bytes(),
            &RequestMeta::NONE,
            Via::Serial,
        );
        match claim {
            Ok(_) => self
                .outbox
                .log(&format!("trust: key {fp} accepted and pinned")),
            Err(e) => self
                .outbox
                .log(&format!("trust: key {fp} accepted, claim refused: {e:?}")),
        }
    }

    /// When to poll next, in µs on the clock: the next tick, timer or
    /// driver step, and the next look for an accept while a key is pending.
    pub fn next_wake_us(&mut self) -> Option<u64> {
        let now_us = self.clock.now_us();
        let provision = self
            .provision
            .as_mut()
            .and_then(|p| p.next_look())
            .map(|at| {
                let wait = at.saturating_duration_since(std::time::Instant::now());
                now_us.saturating_add(u64::try_from(wait.as_micros()).unwrap_or(u64::MAX))
            });
        let driver = self.driver.next_wake_us(now_us);
        // A native payload's publications and its exit are looked for.
        let native = self
            .native
            .as_ref()
            .and_then(crate::native::NativeHost::wake_in)
            .map(|d| now_us.saturating_add(u64::try_from(d.as_micros()).unwrap_or(u64::MAX)));
        let provision = [provision, native].into_iter().flatten().min();
        // Without a payload nobody reads the driver: it catches up (it
        // integrates from the clock) when one starts.
        let Some(p) = self.payload.as_mut() else {
            return provision;
        };
        let tick = p.next_tick().map(|due| {
            now_us.saturating_add(
                u64::from(tick_delay((self.clock.now_us() / 1000) as u32, due)) * 1000,
            )
        });
        let alarm = p.device().next_alarm_us();
        [tick, alarm, driver, provision].into_iter().flatten().min()
    }

    /// Takes what to send, oldest first.
    pub fn drain(&mut self) -> Vec<Out> {
        self.outbox.drain().collect()
    }

    /// Publications dropped because the outboxes were full.
    pub fn dropped(&mut self) -> u32 {
        let device = self
            .payload
            .as_mut()
            .map_or(0, |p| p.device().outbox().dropped());
        let native = self
            .native
            .as_ref()
            .map_or(0, crate::native::NativeHost::dropped);
        self.outbox
            .dropped()
            .saturating_add(device)
            .saturating_add(native)
    }

    /// Stops a running payload and makes the flash durable.
    pub fn shutdown(&mut self) -> Result<(), StoreError> {
        if self.payload.is_some() {
            self.end_run();
            self.outbox.log("payload stopped (node shutting down)");
        }
        if let Some(n) = self.native.as_mut() {
            n.shutdown();
        }
        self.settle();
        self.svc.sync()
    }

    /// Loads and starts the stored payload.
    fn start(&mut self) -> Result<(), HandlerError> {
        match self.load() {
            Ok((payload, len)) => {
                self.payload = Some(payload);
                self.svc.started();
                self.outbox.log(&format!("payload started ({len} bytes)"));
                let snapshot = self.driver.snapshot(self.clock.now_us());
                self.deliver_driver(snapshot);
                Ok(())
            }
            Err(e) => {
                self.outbox.log(&format!("payload start failed: {e}"));
                self.svc.start_failed(match e {
                    StartError::Store(_) => StartFailure::Store,
                    StartError::Load(_) | StartError::Driver(_) => StartFailure::Load,
                });
                Err(HandlerError::Internal)
            }
        }
    }

    fn load(&mut self) -> Result<(Payload<PiDevice<C>>, u32), StartError> {
        let node = self.svc.node();
        let store = self
            .svc
            .store_mut()
            .ok_or(StartError::Store(StoreError::NoImage))?;
        let header = store
            .header()
            .ok_or(StartError::Store(StoreError::NoImage))?;
        let mut image = vec![0u8; header.len as usize];
        store.load(header, &mut image).map_err(StartError::Store)?;
        // The stored binding, if it is for this image (BD4).
        let mut record = [0u8; middleware::loader::binding::BINDING_MAX];
        let binding = match self.svc.binding_record(&mut record) {
            Some(n) => match esp_base::binding_store::for_image(&record[..n], &image) {
                Ok(b) => Some(b),
                Err(why) => {
                    self.outbox
                        .log(&format!("payload: stored binding ignored ({why:?})"));
                    None
                }
            },
            None => None,
        };
        let compiled = Compiled::new(&image, self.limits).map_err(StartError::Load)?;
        drop(image);
        check_binding(compiled.channels(), binding.as_ref(), self.driver.points())
            .map_err(StartError::Driver)?;
        let device = PiDevice::new(self.clock.clone(), node);
        let payload = Payload::instantiate_bound(compiled, device, binding.as_ref())
            .map_err(StartError::Load)?;
        Ok((payload, header.len))
    }

    fn trapped(&mut self, trap: &Trap) {
        self.outbox.log(&format!("payload trapped: {trap}"));
        self.svc.trapped();
        self.end_run();
    }

    /// Ends the run: the service keeps the served keys; what the payload
    /// queued is still sent.
    fn end_run(&mut self) {
        if let Some(mut p) = self.payload.take() {
            self.svc.run_ended(ServedKeys::from_run(p.serves()));
            let now = self.clock.now_us();
            for o in p.device().outbox().drain() {
                Self::forward(self.driver.as_mut(), &mut self.outbox, now, o);
            }
        }
    }

    /// Moves the payload's outbox into the controller's and publishes a
    /// changed status.
    fn settle(&mut self) {
        if let Some(p) = self.payload.as_mut() {
            let now = self.clock.now_us();
            for o in p.device().outbox().drain() {
                Self::forward(self.driver.as_mut(), &mut self.outbox, now, o);
            }
        }
        if let Some(n) = self.native.as_mut() {
            for line in n.take_logs() {
                self.outbox.log(&line);
            }
            for o in n.take_outs() {
                self.outbox.push_out(o);
            }
        }
        let status = self.svc.status();
        if self.published != Some(status) {
            self.published = Some(status);
            self.outbox.push(keys::STATUS, &[status as u8]);
        }
    }
}

#[cfg(test)]
mod tests;
