//! The controller: owns the dispatcher state, the payload store and (with
//! the `wasm` feature) the running payload.
//!
//! It runs on the main task and alternates between two sessions:
//!
//! * **idle** — no payload runs; requests are dispatched and storage actions
//!   performed. A `sys/payload/start` ends the session.
//! * **running** (`wasm` only) — at boot only if the shell's boot decision
//!   is [`Autostart::Start`] (a valid image, and the board's safe-mode pin
//!   not held, [`crate::board::autostart`]), later on `sys/payload/start`.
//!   The stored image is read and CRC checked; if the free heap covers the payload's bound plus margin
//!   ([`crate::start`], the bound charging linear memory at the
//!   module's declared maximum; otherwise the start fails with the free
//!   and needed bytes on `sys/log` and the image buffer is freed), it is
//!   compiled, freed and the module instantiated into a [`Payload`] with
//!   the board's linear-memory cap and fuel per call
//!   ([`crate::board::Board::fuel_per_call`]); the session then loops:
//!   1. drain the interrupt event queue ([`irq`]), at most `MAX_EVENTS`
//!      events per iteration, into `Payload::dispatch` (`on_irq`), and log
//!      on `sys/log` when the queue's overflow count has risen;
//!   2. wait for whichever comes first: an inbound message, the payload's
//!      next tick, a newly queued event ([`irq::WAKE`]), or SPI/UART work
//!      completing ([`EspDevice::io`], which queues `DmaDone` / `UartRx`).
//!
//!   Every iteration first yields to the executor once: a busy payload
//!   (say, a decoder whose 1 ms timer has always fired again by the time
//!   its call returns) keeps one of those waits ready, and without the
//!   yield the serial link tasks, which carry the start reply, and the
//!   radio task would never run.
//!
//!   With [`crate::perf::ENABLED`] every payload operation (delivery,
//!   `on_irq`, `tick`) is timed with the microsecond clock and its fuel
//!   read from [`Payload::fuel_stats`], as are the wait and the yield;
//!   every [`crate::perf::REPORT_INTERVAL_US`] the window is logged on
//!   `sys/log` as two `perf:` lines (busy time, fuel per second while busy,
//!   the split per operation kind, waiting, yielding, the radio task's
//!   time) and restarted.
//!
//!   Requests are dispatched as when idle. A publication (from a serial
//!   port, or with `espnow` a sample received over ESP-NOW) on the key of a
//!   sink route goes to that route ([`EspDevice::route_message`], which
//!   DMAs it to the display) and never to the payload; otherwise it is
//!   delivered if the payload subscribed to its key. A trap,
//!   `sys/payload/stop`, a serial `sys/loader/begin` or an activated
//!   commit ends the session and drops the payload, whose device stops
//!   timers, aborts DMA, disables interrupts, releases the pins and clears
//!   the queue. A transfer begun over the air stages beside the running
//!   payload (erase and writes of the inactive slot, `Context::staging`)
//!   and ends the session only when its signed commit activates the new
//!   image.
//!
//! Origin: every request carries where it came from
//! ([`crate::ota::Origin`]: a serial port, or an ESP-NOW peer's MAC,
//! answered by the radio task). Before dispatch [`crate::ota::admit`]
//! decides whether it may run, from the trust state, the last accepted
//! control counter and this device's own MAC ([`crate::ota::Facts`]):
//! over the air only the update keys, only on a claimed device; a loader
//! `chunk` or `commit` only from the requester whose `begin` started the
//! transfer in progress (the controller keeps that owner,
//! [`crate::ota::owner_after`]), so a `begin` from the other side
//! aborts a transfer cleanly; then, over the air, commits only signed and
//! `start`/`stop` only with a signed control body. For an accepted
//! control request ([`crate::ota::Admission::Control`]) the controller
//! first saves the new counter with the trust record (answering
//! `Internal` and doing nothing if that fails), then dispatches the key
//! with an empty body. Requests over the air are dispatched with
//! `Context::staging`. Refusals are answered (`Denied`, or
//! `InvalidRequest` for a transfer owned by someone else) and logged; the
//! owner's unsigned commit over the air also ends the transfer, as a
//! refused commit does on serial; over-the-air `begin`, `commit`, `start`
//! and `stop` are logged with the requester's MAC.
//!
//! Each request reaches `crate::dispatch::handle_request` as a
//! middleware `Request` with its `RequestMeta`: empty for a serial port
//! (it names no caller), the sender's MAC as `SenderId` for a request over
//! the air (unauthenticated; admission is the over-the-air policy's).
//!
//! Trust: each request is dispatched with `Context::rekey_window` taken
//! from [`presence::window_open`]. A `Claim` action saves the trust record
//! ([`TrustStore::save`], on the flash the payload store lends; the new
//! key's control counter starts at 0) and closes the window. An
//! `Activate` that raises `min_version` saves the record inside
//! [`PayloadStore::activate_with`], after the image CRC check and before
//! the slot header (the ordering is explained in
//! `crate::trust_store`). A failed storage action leaves the state of
//! [`crate::dispatch::after_storage_failure`] (a running payload keeps
//! running unless a serial `begin` stopped it) with the trust state and
//! control counter adopted from flash. Refused claims, commits and
//! control requests are logged.
//!
//! Serving (ABI 5, `wasm`): before admission, a serial request is routed by
//! [`crate::serve::route_request`]. A key the running payload serves
//! goes to `Payload::request` with a 512-byte reply buffer and the
//! request's meta (serial: no sender, no deadline), and its reply or
//! `HandlerError` is the answer; a trap answers `Internal` and ends the
//! session like any trap. A key the last run served while no payload
//! runs is `Unavailable`; `sys/...` and unserved keys go on to admission
//! and dispatch as before (`NotFound` for an application key). The
//! controller keeps the last run's keys and clears them when an upload
//! changes the image ([`crate::serve::served_after`]). Requests over
//! ESP-NOW are not routed to the payload: over the air only the update
//! keys are admitted ([`crate::ota::admit`]), and serving a payload's
//! keys to unauthenticated radio peers would widen that policy, so they
//! stay `NotOverAir` refusals.
//!
//! All decisions come from `crate::dispatch` and `crate::serve`;
//! this module performs them.
//! Status changes are published on `sys/payload/status`, notable events as
//! `sys/log` lines.

use crate::binding_store::{self, BindingStore};
use crate::board::Autostart;
use crate::dispatch::{Action, Context, Outcome, State, after_storage_failure, handle_request};
use crate::ota::{self, Admission, Facts, Mac, Origin};
use crate::serve::{Route, ServedKeys, route_request, served_after};
use crate::store::{PayloadStore, StoreError};
use crate::trust_store::{Persisted, TrustStore};
use esp_storage::FlashStorage;
use heapless::Vec;
use middleware::Key;
use middleware::loader::trust::TrustState;
use middleware::loader::{Loader, PayloadStatus, keys};
use middleware::transport::{HandlerError, Request, RequestMeta, SenderId};

use super::bus::{Bus, Inbound, Kind, MAX_REPLY, Port, Reply};
use super::presence;

#[cfg(feature = "wasm")]
use {
    super::device::{EspDevice, now_ms},
    super::irq,
    crate::board::Board,
    crate::dispatch::{route_publication, tick_delay},
    crate::perf::{self, CallKind, Cost, RadioTime, Window},
    crate::start::{HeapShort, check_heap, check_heap_holding},
    alloc::vec::Vec as AllocVec,
    embassy_futures::select::{Either, Either4, select, select4},
    embassy_futures::yield_now,
    embassy_time::Timer,
    middleware::wasm_abi::events::MAX_EVENTS,
    wasm_host::{Compiled, Limits, LoadError, Payload, Trap},
};

/// The flash-backed payload store.
pub type Store = PayloadStore<FlashStorage<'static>>;

/// What handling one request asks of the session.
struct Handled {
    /// Reply to send now (`None` when the reply waits for a payload start).
    reply: Option<Reply>,
    /// The payload must stop.
    #[cfg_attr(not(feature = "wasm"), allow(dead_code))]
    stop: bool,
}

/// Owner of the device's state.
pub struct Controller {
    state: State,
    ctx: Context<'static>,
    store: Option<Store>,
    /// The trust partition; `None` when the partition table has none.
    trust: Option<TrustStore>,
    /// The binding partition (BD3); `None` when the partition table has
    /// none (binds are `Unavailable`).
    binding: Option<BindingStore>,
    /// Who started the loader transfer in progress.
    owner: Option<Origin>,
    /// This device's ESP-NOW (station) MAC: signed control requests must
    /// name it.
    own: Mac,
    bus: &'static Bus,
    /// The board: pin policy, memory limit and fuel per call.
    #[cfg(feature = "wasm")]
    board: &'static Board,
    /// The keys the payload run that ended served (`crate::serve`).
    served: ServedKeys,
}

#[cfg(feature = "wasm")]
enum StartError {
    Store(StoreError),
    /// The free heap is below the payload's bound plus margin.
    NoHeap(HeapShort),
    NoMemory,
    NoPins,
    Load(LoadError),
}

#[cfg(feature = "wasm")]
impl core::fmt::Display for StartError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            StartError::Store(e) => write!(f, "{e}"),
            StartError::NoHeap(short) => write!(f, "{short}"),
            StartError::NoMemory => f.write_str("not enough heap for the image"),
            StartError::NoPins => f.write_str("pins unavailable"),
            StartError::Load(e) => write!(f, "{e}"),
        }
    }
}

impl Controller {
    /// A controller starting from `state`.
    #[cfg_attr(feature = "wasm", allow(clippy::too_many_arguments))]
    pub fn new(
        state: State,
        ctx: Context<'static>,
        store: Option<Store>,
        trust: Option<TrustStore>,
        binding: Option<BindingStore>,
        own: Mac,
        bus: &'static Bus,
        #[cfg(feature = "wasm")] board: &'static Board,
    ) -> Self {
        Controller {
            state,
            ctx,
            store,
            trust,
            binding,
            owner: None,
            own,
            bus,
            #[cfg(feature = "wasm")]
            board,
            served: ServedKeys::new(),
        }
    }

    /// Runs forever: starts the stored payload if `autostart` says so (the
    /// boot decision, [`crate::board::autostart`]), then serves requests.
    pub async fn run(mut self, autostart: Autostart) -> ! {
        self.bus.status(self.state.status());
        #[cfg(feature = "wasm")]
        let mut start = (autostart == Autostart::Start).then_some(None);
        #[cfg(not(feature = "wasm"))]
        let _ = autostart;
        loop {
            #[cfg(feature = "wasm")]
            if let Some(pending) = start.take() {
                self.running(pending).await;
            }
            let (port, id) = self.idle().await;
            #[cfg(feature = "wasm")]
            {
                start = Some(Some((port, id)));
            }
            #[cfg(not(feature = "wasm"))]
            self.bus.reply(
                port,
                Reply {
                    id,
                    result: Err(HandlerError::NotFound),
                },
            );
        }
    }

    fn set_state(&mut self, next: State) {
        if next.status() != self.state.status() {
            self.bus.status(next.status());
        }
        self.state = next;
    }

    fn store(&mut self) -> Result<&mut Store, StoreError> {
        self.store.as_mut().ok_or(StoreError::NoImage)
    }

    fn storage(&mut self, outcome: &Outcome<'_>) -> Result<(), StoreError> {
        // The counter the next state carries (reset to 0 by a claim).
        let control = outcome.state.control();
        match outcome.action {
            Action::Erase { len, .. } => self.store()?.erase(len),
            Action::Write { offset, data } => self.store()?.write(offset, data),
            Action::Activate {
                len,
                crc,
                trust: None,
            } => self.store()?.activate(len, crc),
            Action::Activate {
                len,
                crc,
                trust: Some(next),
            } => {
                let (Some(store), Some(ts)) = (self.store.as_mut(), self.trust.as_mut()) else {
                    return Err(StoreError::Flash);
                };
                store.activate_with(len, crc, |flash| {
                    ts.save(
                        flash,
                        &Persisted {
                            trust: next,
                            control,
                        },
                    )
                })
            }
            Action::Claim { trust } => self.save_trust(&Persisted { trust, control }),
            // Performed by `binding_store::perform` in `dispatch`.
            Action::None | Action::Start | Action::Stop | Action::Bind { .. } | Action::Binding => {
                Ok(())
            }
        }
    }

    /// Saves the trust record on the flash the payload store lends.
    fn save_trust(&mut self, state: &Persisted) -> Result<(), StoreError> {
        let (Some(store), Some(ts)) = (self.store.as_mut(), self.trust.as_mut()) else {
            return Err(StoreError::Flash);
        };
        ts.save(store.flash(), state)
    }

    /// The state with the trust record on flash adopted (what a reboot
    /// would load), so RAM never trusts less than flash does.
    fn adopt_persisted(&self, state: State) -> State {
        match self.trust.as_ref() {
            Some(ts) => {
                let p = ts.persisted();
                state.with_trust(p.trust).with_control(p.control)
            }
            None => state,
        }
    }

    /// Logs what a trust-related request did.
    fn log_trust(&self, key: &str, outcome: &Outcome<'_>) {
        if let Action::Claim {
            trust: TrustState::Claimed { key, .. },
        } = outcome.action
        {
            let k = key.as_bytes();
            self.bus.log(format_args!(
                "trust: {} key {:02x}{:02x}{:02x}{:02x}... pinned, min_version 0; re-key window closed",
                key.kind().name(),
                k[0],
                k[1],
                k[2],
                k[3]
            ));
        }
        if let Action::Activate {
            trust: Some(TrustState::Claimed { min_version, .. }),
            ..
        } = outcome.action
        {
            self.bus.log(format_args!(
                "trust: signed payload accepted, min_version {}",
                min_version.0
            ));
        }
        if let Action::Activate { .. } = outcome.action
            && self.state.status() == PayloadStatus::Running
        {
            self.bus.log(format_args!(
                "ota: new image active; stopping the payload that ran the old one"
            ));
        }
        if outcome.reply == Err(HandlerError::Denied) {
            if key == keys::COMMIT.as_str() {
                let min = match self.state.trust() {
                    TrustState::Claimed { min_version, .. } => min_version.0,
                    TrustState::Unclaimed => 0,
                };
                self.bus.log(format_args!(
                    "trust: commit denied (needs a valid signature and version > {min}); previous payload kept"
                ));
            } else {
                self.bus.log(format_args!(
                    "trust: claim denied; hold BOOT 3 s to open the re-key window"
                ));
            }
        }
    }

    /// Logs a refused request, or an over-the-air one worth noting.
    fn log_origin(&self, origin: Origin, key: Key<'_>, refused: Option<ota::Refusal>) {
        let notable = [keys::BEGIN, keys::COMMIT, keys::START, keys::STOP].contains(&key);
        match (origin, refused) {
            (Origin::Air(m), Some(r)) => self.bus.log(format_args!(
                "ota: {} from {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x} refused: {}",
                key.as_str(),
                m[0],
                m[1],
                m[2],
                m[3],
                m[4],
                m[5],
                r.reason()
            )),
            (Origin::Serial, Some(r)) => self.bus.log(format_args!(
                "loader: {} from serial refused: {}",
                key.as_str(),
                r.reason()
            )),
            (Origin::Air(m), None) if notable => self.bus.log(format_args!(
                "ota: {} from {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
                key.as_str(),
                m[0],
                m[1],
                m[2],
                m[3],
                m[4],
                m[5]
            )),
            _ => {}
        }
    }

    /// Admits, dispatches one request and performs its storage action.
    /// `None` reply means a start was requested.
    fn handle(&mut self, id: u8, origin: Origin, key: &str, body: &[u8]) -> Handled {
        let refuse = |result: HandlerError| Handled {
            reply: Some(Reply {
                id,
                result: Err(result),
            }),
            stop: false,
        };
        let Ok(key) = Key::new(key) else {
            return refuse(HandlerError::InvalidRequest);
        };
        let facts = Facts {
            trust: self.state.trust(),
            control: self.state.control(),
            own: self.own,
        };
        let body = match ota::admit(&facts, self.owner, origin, key, body) {
            Err(refusal) => {
                self.log_origin(origin, key, Some(refusal));
                if refusal.abandons_transfer() {
                    self.set_state(self.state.storage_failed());
                    self.owner = None;
                }
                return refuse(refusal.error());
            }
            Ok(Admission::Control { counter }) => {
                // Persist before acting: a captured request can never act
                // twice, even across a power cut.
                let next = Persisted {
                    trust: self.state.trust(),
                    control: counter,
                };
                if let Err(e) = self.save_trust(&next) {
                    self.bus.log(format_args!(
                        "trust: control counter not saved ({e}); request ignored"
                    ));
                    self.set_state(self.adopt_persisted(self.state));
                    return refuse(HandlerError::Internal);
                }
                self.set_state(self.state.with_control(counter));
                self.log_origin(origin, key, None);
                self.bus.log(format_args!(
                    "trust: signed {} accepted, counter {}",
                    key.as_str(),
                    counter.0
                ));
                &[][..]
            }
            Ok(Admission::Dispatch) => {
                self.log_origin(origin, key, None);
                body
            }
        };
        let handled = self.dispatch(id, origin, key, body);
        let receiving = matches!(self.state.loader(), Loader::Receiving { .. });
        self.owner = ota::owner_after(self.owner, origin, key, receiving);
        handled
    }

    /// Dispatches one admitted request and performs its storage action.
    /// Requests over the air are dispatched with `Context::staging`.
    fn dispatch(&mut self, id: u8, origin: Origin, key: Key<'_>, body: &[u8]) -> Handled {
        let staging = matches!(origin, Origin::Air(_));
        let mut out = [0u8; MAX_REPLY];
        let ctx = Context {
            rekey_window: presence::window_open(),
            staging,
            ..self.ctx
        };
        // A serial port names no caller; an ESP-NOW request names its
        // sender's MAC (unauthenticated: the over-the-air policy, not the
        // sender, is what admitted it). No principal, no deadline.
        let meta = match origin {
            Origin::Serial => RequestMeta::NONE,
            Origin::Air(mac) => RequestMeta::NONE.with_sender(SenderId::from_mac(mac)),
        };
        let req = Request::new(key, body).with_meta(meta);
        let outcome = handle_request(self.state, &ctx, &req, &mut out);
        if matches!(outcome.action, Action::Bind { .. } | Action::Binding) {
            let done = match self.store.as_mut() {
                Some(st) => {
                    binding_store::perform(self.binding.as_mut(), st.flash(), &outcome, &mut out)
                }
                None => Some((outcome.state, Err(HandlerError::Unavailable))),
            };
            if let Some((next, reply)) = done {
                self.set_state(next);
                let result = reply.and_then(|n| {
                    out.get(..n)
                        .and_then(|b| Vec::from_slice(b).ok())
                        .ok_or(HandlerError::BufferTooSmall)
                });
                return Handled {
                    reply: Some(Reply { id, result }),
                    stop: false,
                };
            }
        }
        if outcome.action == Action::Start {
            return Handled {
                reply: None,
                stop: false,
            };
        }
        if let Action::Erase { stop: false, .. } = outcome.action
            && self.state.status() == PayloadStatus::Running
        {
            self.bus.log(format_args!(
                "ota: staging into the inactive slot; the payload keeps running"
            ));
        }
        let mut stop = outcome.action.stops_payload();
        let result = match self.storage(&outcome) {
            Ok(()) => {
                if let Action::Activate { len, .. } = outcome.action {
                    self.bus
                        .log(format_args!("payload installed ({len} bytes)"));
                }
                if let Action::Claim { .. } = outcome.action {
                    presence::close();
                }
                self.log_trust(key.as_str(), &outcome);
                self.set_state(outcome.state);
                self.served = served_after(&outcome.action, core::mem::take(&mut self.served));
                outcome.reply
            }
            Err(e) => {
                self.bus.log(format_args!("storage: {e}"));
                // The trust record may already be on flash (saved before
                // the slot header): trust what a reboot would load, never
                // an older min_version.
                let (failed, stops) = after_storage_failure(self.state, &outcome.action);
                stop = stops;
                self.set_state(self.adopt_persisted(failed));
                Err(HandlerError::Internal)
            }
        };
        let result = result.and_then(|n| {
            out.get(..n)
                .and_then(|b| Vec::from_slice(b).ok())
                .ok_or(HandlerError::BufferTooSmall)
        });
        Handled {
            reply: Some(Reply { id, result }),
            stop,
        }
    }

    /// Where a serial request on `key` goes, given the keys a payload
    /// serves (the running payload's while it runs, else the last run's).
    /// Requests over the air are never routed to the payload.
    fn route<'s>(&self, origin: Origin, key: &str, served: impl Iterator<Item = &'s str>) -> Route {
        match (origin, Key::new(key)) {
            (Origin::Serial, Ok(k)) => route_request(k, self.state.status(), served),
            _ => Route::System,
        }
    }

    /// Serves requests until a payload start is requested; returns the
    /// requester.
    async fn idle(&mut self) -> (Port, u8) {
        loop {
            let msg: Inbound = self.bus.receive_inbound().await;
            if let Kind::Request { id } = msg.kind {
                if let Route::Refuse(e) = self.route(msg.origin, &msg.key, self.served.iter()) {
                    self.bus.reply(msg.port, Reply { id, result: Err(e) });
                    continue;
                }
                match self.handle(id, msg.origin, &msg.key, &msg.body).reply {
                    Some(reply) => self.bus.reply(msg.port, reply),
                    None => return (msg.port, id),
                }
            }
        }
    }

    /// Loads the stored payload in two steps, compile then instantiate,
    /// freeing the image buffer between them. Refuses, with nothing left
    /// allocated, if the free heap is below the payload's bound plus
    /// [`crate::start::HEAP_MARGIN`]: first if it cannot even hold the
    /// image, then, with the image read (the bound charges linear memory at
    /// the module's declared maximum, [`Limits::heap_needed`]), if the heap
    /// free before the read is below the whole bound. Translation is eager,
    /// so once this succeeds the payload's later calls stay within heap
    /// that was free here.
    #[cfg(feature = "wasm")]
    fn load(&mut self) -> Result<Payload<EspDevice>, StartError> {
        let limits = Limits::bytes(self.board.profile().max_memory_bytes)
            .with_fuel(self.board.fuel_per_call());
        let store = self.store().map_err(StartError::Store)?;
        let header = store
            .header()
            .ok_or(StartError::Store(StoreError::NoImage))?;
        check_heap(esp_alloc::HEAP.free(), header.len).map_err(StartError::NoHeap)?;
        let len = header.len as usize;
        let mut image = AllocVec::new();
        image
            .try_reserve_exact(len)
            .map_err(|_| StartError::NoMemory)?;
        image.resize(len, 0u8);
        store.load(header, &mut image).map_err(StartError::Store)?;
        let bound = limits.heap_needed(&image);
        let needed = check_heap_holding(esp_alloc::HEAP.free(), image.capacity(), bound)
            .map_err(StartError::NoHeap)?;
        // The stored binding, if it is for this image (BD4).
        let mut record = [0u8; middleware::loader::binding::BINDING_MAX];
        let n = match (self.binding.as_ref(), self.store.as_mut()) {
            (Some(b), Some(st)) => b.load(st.flash(), &mut record).ok().flatten(),
            _ => None,
        };
        let binding = match n {
            Some(n) => match binding_store::for_image(&record[..n], &image) {
                Ok(b) => Some(b),
                Err(why) => {
                    self.bus
                        .log(format_args!("payload: stored binding ignored ({why:?})"));
                    None
                }
            },
            None => None,
        };
        let compiled = Compiled::new(&image, limits).map_err(StartError::Load)?;
        drop(image);
        let node = self.ctx.node.unwrap_or(SenderId([0; 8]));
        let device =
            EspDevice::new(self.board.profile(), self.bus, node).ok_or(StartError::NoPins)?;
        let payload = Payload::instantiate_bound(compiled, device, binding.as_ref())
            .map_err(StartError::Load)?;
        self.bus.log(format_args!(
            "payload loaded ({} bytes): heap {} B free, needed at most {needed} B",
            header.len,
            esp_alloc::HEAP.free(),
        ));
        Ok(payload)
    }

    /// Routes one publication: to the sink route on its key, else to the
    /// payload if subscribed. Returns what the delivery cost the payload
    /// ([`Cost::ZERO`] when it was not delivered).
    #[cfg(feature = "wasm")]
    async fn publication(
        &mut self,
        payload: &mut Payload<EspDevice>,
        key: &str,
        body: &[u8],
    ) -> Result<Cost, Trap> {
        let Ok(key) = Key::new(key) else {
            return Ok(Cost::ZERO);
        };
        if let Some(handle) = payload.device().sink_for(key) {
            payload.device().route_message(handle, body).await;
            return Ok(Cost::ZERO);
        }
        if route_publication(&self.state, key, payload.subscriptions()) {
            let (delivered, cost) = timed(payload, |p| p.deliver(key, body));
            delivered?;
            return Ok(cost);
        }
        Ok(Cost::ZERO)
    }

    /// Logs and restarts `window` when it is due ([`perf::ENABLED`] only).
    #[cfg(feature = "wasm")]
    fn report(&self, window: Window) -> Window {
        let now = irq::now_us();
        if !perf::ENABLED || !window.due(now) {
            return window;
        }
        let summary = window.summary(now, radio_time());
        self.bus.log(format_args!("{}", summary.wasm_line()));
        self.bus.log(format_args!("{}", summary.host_line()));
        Window::new(now)
    }

    #[cfg(feature = "wasm")]
    fn trapped(&mut self, trap: &Trap) {
        self.bus.log(format_args!("payload trapped: {trap}"));
        self.set_state(self.state.trapped());
    }

    /// Loads and runs the payload until it traps or must stop. `pending` is
    /// the start request to answer once the load has succeeded or failed.
    #[cfg(feature = "wasm")]
    async fn running(&mut self, pending: Option<(Port, u8)>) {
        let answer = |bus: &Bus, result: Result<(), HandlerError>| {
            if let Some((port, id)) = pending {
                bus.reply(
                    port,
                    Reply {
                        id,
                        result: result.map(|()| Vec::new()),
                    },
                );
            }
        };
        let mut payload = match self.load() {
            Ok(p) => p,
            Err(e) => {
                self.bus.log(format_args!("payload start failed: {e}"));
                let next = match e {
                    StartError::Store(_) => self.state.storage_failed(),
                    _ => self.state.trapped(),
                };
                self.set_state(next);
                answer(self.bus, Err(HandlerError::Internal));
                return;
            }
        };
        self.set_state(self.state.started());
        answer(self.bus, Ok(()));
        self.session(&mut payload).await;
        self.served = ServedKeys::from_run(payload.serves());
    }

    /// The running session's loop, until the payload traps or must stop.
    #[cfg(feature = "wasm")]
    async fn session(&mut self, payload: &mut Payload<EspDevice>) {
        #[cfg(feature = "espnow")]
        super::radio::clear();
        // Start the radio's count with the window.
        let _ = radio_time();
        let mut window = Window::new(irq::now_us());
        loop {
            // Let every other task run once per iteration. The waits below
            // are often ready at once (a payload's timer that fired during
            // a long call, a full radio queue), and an embassy task that
            // never sees a pending future never returns to the executor:
            // the serial links (and the start reply) and the radio would
            // starve for as long as the payload stays busy.
            let t = irq::now_us();
            yield_now().await;
            window = window.yielded(irq::now_us().saturating_sub(t));
            window = self.report(window);
            for _ in 0..MAX_EVENTS {
                let Some(event) = irq::pop() else { break };
                let (result, cost) = timed(payload, |p| p.dispatch(event));
                window = window.op(CallKind::Irq, cost);
                if let Err(trap) = result {
                    self.trapped(&trap);
                    return;
                }
            }
            if let Some(n) = irq::overflow_report() {
                self.bus
                    .log(format_args!("irq queue full: {n} events dropped"));
            }
            let delay = payload.next_tick().map(|due| tick_delay(now_ms(), due));
            let tick = async move {
                match delay {
                    Some(ms) => Timer::after_millis(u64::from(ms)).await,
                    None => core::future::pending::<()>().await,
                }
            };
            let inbound = select(self.bus.receive_inbound(), radio_sample());
            let t = irq::now_us();
            let woke = select4(inbound, tick, irq::WAKE.wait(), payload.device().io()).await;
            window = window.waited(irq::now_us().saturating_sub(t));
            match woke {
                Either4::Third(()) | Either4::Fourth(()) => {}
                Either4::Second(()) => {
                    let (result, cost) = timed(payload, |p| p.tick(now_ms()));
                    window = window.op(CallKind::Tick, cost);
                    if let Err(trap) = result {
                        self.trapped(&trap);
                        return;
                    }
                }
                Either4::First(Either::Second((key, body))) => {
                    match self.publication(payload, &key, &body).await {
                        Ok(cost) => window = window.op(CallKind::Message, cost),
                        Err(trap) => {
                            self.trapped(&trap);
                            return;
                        }
                    }
                }
                Either4::First(Either::First(msg)) => match msg.kind {
                    Kind::Publish => match self.publication(payload, &msg.key, &msg.body).await {
                        Ok(cost) => window = window.op(CallKind::Message, cost),
                        Err(trap) => {
                            self.trapped(&trap);
                            return;
                        }
                    },
                    Kind::Request { id } => {
                        match self.route(msg.origin, &msg.key, payload.serves()) {
                            Route::Payload => {
                                let (reply, cost) =
                                    timed(payload, |p| request(p, &msg.key, &msg.body));
                                window = window.op(CallKind::Message, cost);
                                self.bus.reply(
                                    msg.port,
                                    Reply {
                                        id,
                                        result: reply.result,
                                    },
                                );
                                if let Some(trap) = reply.trap {
                                    self.trapped(&trap);
                                    return;
                                }
                                continue;
                            }
                            Route::Refuse(e) => {
                                self.bus.reply(msg.port, Reply { id, result: Err(e) });
                                continue;
                            }
                            Route::System => {}
                        }
                        let handled = self.handle(id, msg.origin, &msg.key, &msg.body);
                        // A start while running is answered by dispatch, so
                        // a reply is always present here.
                        let reply = handled.reply.unwrap_or(Reply {
                            id,
                            result: Ok(Vec::new()),
                        });
                        self.bus.reply(msg.port, reply);
                        if handled.stop {
                            self.bus.log(format_args!("payload stopped"));
                            return;
                        }
                    }
                },
            }
        }
    }
}

/// A payload's answer to a serial request on a key it serves.
#[cfg(feature = "wasm")]
struct Served {
    /// The reply, or the error to send (`Internal` for a trap).
    result: Result<Vec<u8, MAX_REPLY>, HandlerError>,
    /// The payload trapped.
    trap: Option<Trap>,
}

/// Hands a serial request to the payload (`crate::serve::payload_reply`
/// decides the answer); serial requests name no sender and no deadline.
#[cfg(feature = "wasm")]
fn request(payload: &mut Payload<EspDevice>, key: &str, body: &[u8]) -> Served {
    let Ok(key) = Key::new(key) else {
        return Served {
            result: Err(HandlerError::InvalidRequest),
            trap: None,
        };
    };
    let mut out = [0u8; MAX_REPLY];
    let result = payload.request(key, body, &RequestMeta::NONE, &mut out);
    let trap = result.as_ref().err().cloned();
    let answer = crate::serve::payload_reply(result);
    let result = answer.reply.and_then(|n| {
        out.get(..n)
            .and_then(|b| Vec::from_slice(b).ok())
            .ok_or(HandlerError::BufferTooSmall)
    });
    Served { result, trap }
}

/// Runs one payload operation; returns its result and what it cost (export
/// calls and fuel from [`Payload::fuel_stats`], wall time from the
/// microsecond clock).
#[cfg(feature = "wasm")]
fn timed<R>(
    payload: &mut Payload<EspDevice>,
    op: impl FnOnce(&mut Payload<EspDevice>) -> R,
) -> (R, Cost) {
    let before = payload.fuel_stats();
    let start = irq::now_us();
    let result = op(payload);
    let end = irq::now_us();
    let after = payload.fuel_stats();
    let cost = Cost::between(
        (before.calls, before.total),
        (after.calls, after.total),
        start,
        end,
    );
    (result, cost)
}

/// The radio task's time on received frames since the last call.
#[cfg(feature = "espnow")]
fn radio_time() -> RadioTime {
    super::radio::take_time()
}

/// Without `espnow` there is no radio task.
#[cfg(all(feature = "wasm", not(feature = "espnow")))]
fn radio_time() -> RadioTime {
    RadioTime::ZERO
}

/// The next sample received over ESP-NOW, as key and body.
#[cfg(feature = "espnow")]
async fn radio_sample() -> (
    heapless::String<{ crate::radio::KEY_CAPACITY }>,
    Vec<u8, { crate::radio::RX_PAYLOAD }>,
) {
    let r = super::radio::receive().await;
    (r.key, r.payload)
}

/// Without `espnow` nothing is ever received by radio.
#[cfg(all(feature = "wasm", not(feature = "espnow")))]
async fn radio_sample() -> (heapless::String<1>, Vec<u8, 1>) {
    core::future::pending().await
}
