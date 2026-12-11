//! The application, written once.
//!
//! Nothing here names a transport, a runtime or a codec:
//!
//! * [`Thermostat`] is the state and the request handler. It is a
//!   [`Handler`], so every [`Responder`] can serve it, and it is pure: no
//!   I/O, no clock, unit-testable without a runtime.
//! * [`run`] is the node's loop: serve requests until the next report is
//!   due, then read the sensor and publish a [`Reading`].
//! * [`publish_reading`], [`announce`] and [`until`] are its parts, usable
//!   alone.
//! * [`Pair`] joins a publisher and a responder into the one value `run`
//!   takes, for backends that hand them out separately.

use core::convert::Infallible;
use core::future::{Future, poll_fn};
use core::pin::pin;
use core::task::Poll;

use middleware::Key;
use middleware::clock::Clock;
use middleware::codec::Codec;
use middleware::discovery::{Announce, Endpoint, Service, ServiceKind};
use middleware::kv::{Expect, KvStoreSync};
use middleware::transport::{
    Handler, HandlerError, Limits, Publisher, Request, RequestMeta, Responder,
};

use crate::messages::{Ack, Reading, SetPoint};

/// Readings are published here. Pub/sub keys are free form on every
/// backend; this one is under `app/` because that is the prefix the MCU
/// gateway relays from a serial device to the cluster.
pub const READING: Key<'static> = Key::from_static("app/thermostat/reading");

/// Requests for a new set point arrive here. Exactly two segments,
/// `Service/Method`, because gRPC maps the key to the path
/// `/thermostat.v1.Thermostat/SetPoint`; the other backends take any key.
pub const SET_POINT: Key<'static> = Key::from_static("thermostat.v1.Thermostat/SetPoint");

/// The service kind announced for discovery: the request key.
pub const KIND: ServiceKind<'static> = ServiceKind::new(SET_POINT);

/// Where the set point is persisted in the node's key-value store.
pub const STORED: Key<'static> = Key::from_static("thermostat/set-point");

/// The set point of a node that has never been given one: 20 °C.
pub const DEFAULT_SET_POINT_MK: u32 = 293_150;

/// The lowest set point accepted: 5 °C.
pub const MIN_SET_POINT_MK: u32 = 278_150;

/// The highest set point accepted: 35 °C.
pub const MAX_SET_POINT_MK: u32 = 308_150;

/// Bytes that hold any of the three messages in either codec.
pub const MAX_MESSAGE: usize = 24;

/// Seconds an announcement stays valid.
pub const ANNOUNCE_TTL_S: u32 = 60;

/// The thermostat: its set point, the store that persists it, and the
/// codec of its messages.
pub struct Thermostat<C, S> {
    codec: C,
    store: S,
    set_point_mk: u32,
    operator: Option<&'static str>,
}

impl<C, S: KvStoreSync> Thermostat<C, S> {
    /// A thermostat with the set point `store` holds, or
    /// [`DEFAULT_SET_POINT_MK`] when it holds none.
    pub fn new(codec: C, mut store: S) -> Self {
        let mut raw = [0u8; 4];
        let stored = match store.get(STORED, &mut raw) {
            Ok(Some(entry)) => <[u8; 4]>::try_from(entry.value).ok(),
            _ => None,
        };
        Thermostat {
            codec,
            store,
            set_point_mk: stored.map_or(DEFAULT_SET_POINT_MK, u32::from_le_bytes),
            operator: None,
        }
    }

    /// The same thermostat taking set points only from `principal`, the
    /// authenticated caller a transport reports in
    /// [`RequestMeta::principal`]. Use it only where the transport
    /// authenticates callers; elsewhere every request is then refused.
    pub fn with_operator(self, principal: &'static str) -> Self {
        Thermostat {
            operator: Some(principal),
            ..self
        }
    }

    /// The set point in force, in millikelvin.
    pub fn set_point_mk(&self) -> u32 {
        self.set_point_mk
    }

    /// The store, with whatever the thermostat persisted.
    pub fn into_store(self) -> S {
        self.store
    }

    /// The reading to publish for a measured temperature.
    pub fn reading(&self, millikelvin: u32) -> Reading {
        Reading {
            millikelvin,
            heating: millikelvin < self.set_point_mk,
        }
    }

    /// Applies one request: checks the caller and the range, persists the
    /// new set point, then puts it in force.
    pub fn apply(
        &mut self,
        request: &SetPoint,
        meta: &RequestMeta<'_>,
    ) -> Result<Ack, HandlerError> {
        if self.operator.is_some_and(|o| meta.principal != Some(o)) {
            return Err(HandlerError::Denied);
        }
        if !(MIN_SET_POINT_MK..=MAX_SET_POINT_MK).contains(&request.millikelvin) {
            return Err(HandlerError::InvalidRequest);
        }
        let revision = self
            .store
            .put(STORED, &request.millikelvin.to_le_bytes(), Expect::Any)
            .map_err(|_| HandlerError::Internal)?;
        self.set_point_mk = request.millikelvin;
        Ok(Ack {
            millikelvin: request.millikelvin,
            revision: revision.0,
        })
    }
}

impl<C, S> Handler for Thermostat<C, S>
where
    C: Codec<SetPoint> + Codec<Ack>,
    S: KvStoreSync,
{
    fn handle(&mut self, req: &Request<'_>, response: &mut [u8]) -> Result<usize, HandlerError> {
        if req.key != SET_POINT {
            return Err(HandlerError::NotFound);
        }
        let request: SetPoint = self
            .codec
            .decode(req.body)
            .map_err(|_| HandlerError::InvalidRequest)?;
        let ack = self.apply(&request, &req.meta)?;
        self.codec
            .encode(&ack, response)
            .map_err(|_| HandlerError::BufferTooSmall)
    }
}

/// Why [`publish_reading`] failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PublishError<E> {
    /// The reading did not encode into [`MAX_MESSAGE`] bytes.
    Encode,
    /// The transport failed.
    Transport(E),
}

/// Encodes `reading` with `codec` and publishes it on [`READING`].
pub async fn publish_reading<P, C>(
    publisher: &mut P,
    codec: &C,
    reading: &Reading,
) -> Result<(), PublishError<P::Error>>
where
    P: Publisher,
    C: Codec<Reading>,
{
    let mut buf = [0u8; MAX_MESSAGE];
    let len = codec
        .encode(reading, &mut buf)
        .map_err(|_| PublishError::Encode)?;
    let payload = buf.get(..len).ok_or(PublishError::Encode)?;
    publisher
        .publish(READING, payload)
        .await
        .map_err(PublishError::Transport)
}

/// Announces this node's thermostat as `instance` of [`KIND`].
pub async fn announce<A: Announce>(announcer: &mut A, instance: &str) -> Result<(), A::Error> {
    announcer
        .announce(&Service {
            kind: KIND,
            instance,
            node: None,
            endpoint: Endpoint::Local,
            txt: b"",
            ttl_s: ANNOUNCE_TTL_S,
        })
        .await
}

/// Runs `future` until `deadline_ms` on `clock`: `Some` with its output,
/// or `None` when the deadline came first and the future was dropped.
/// Every transport future is cancel safe, so this is how a caller bounds
/// one on a link that has no timeout of its own.
pub async fn until<K, F>(clock: &mut K, deadline_ms: u64, future: F) -> Option<F::Output>
where
    K: Clock,
    F: Future,
{
    let mut future = pin!(future);
    let mut sleep = pin!(clock.sleep_until_ms(deadline_ms));
    poll_fn(|cx| match future.as_mut().poll(cx) {
        Poll::Ready(output) => Poll::Ready(Some(output)),
        Poll::Pending => sleep.as_mut().poll(cx).map(|()| None),
    })
    .await
}

/// Why [`run`] stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunError<P, R> {
    /// A reading did not encode.
    Encode,
    /// Publishing a reading failed.
    Publish(P),
    /// Serving a request failed.
    Serve(R),
}

/// The node's loop. Serves [`SET_POINT`] requests with `app` until the
/// next report is due, then publishes `app.reading(sensor())`, every
/// `period_ms`, until the node fails.
///
/// `node` is whatever both publishes and answers: a serial link or the
/// board's Zenoh client as they are, a [`Pair`] on a backend that hands
/// the two out separately. `scratch` holds one request and its response;
/// size it from the responder's documentation.
pub async fn run<N, K, C, S, F>(
    node: &mut N,
    clock: &mut K,
    app: &mut Thermostat<C, S>,
    mut sensor: F,
    period_ms: u64,
    scratch: &mut [u8],
) -> Result<Infallible, RunError<<N as Publisher>::Error, <N as Responder>::Error>>
where
    N: Publisher + Responder,
    K: Clock,
    C: Codec<SetPoint> + Codec<Ack> + Codec<Reading>,
    S: KvStoreSync,
    F: FnMut() -> u32,
{
    loop {
        let report_at = clock.now_ms().saturating_add(period_ms);
        while let Some(served) = until(clock, report_at, node.serve_one(app, scratch)).await {
            served.map_err(RunError::Serve)?;
        }
        let reading = app.reading(sensor());
        publish_reading(node, &app.codec, &reading)
            .await
            .map_err(|e| match e {
                PublishError::Encode => RunError::Encode,
                PublishError::Transport(e) => RunError::Publish(e),
            })?;
    }
}

/// A publisher and a responder as one node, for [`run`].
///
/// A serial link is one value that implements every trait. The Zenoh and
/// gRPC backends hand out a responder separately from the session that
/// publishes, and the two may even be different backends.
pub struct Pair<P, R> {
    /// The publishing half.
    pub publisher: P,
    /// The answering half.
    pub responder: R,
}

impl<P: Publisher, R> Publisher for Pair<P, R> {
    type Error = P::Error;

    const LIMITS: Limits = P::LIMITS;

    async fn publish(&mut self, key: Key<'_>, payload: &[u8]) -> Result<(), P::Error> {
        self.publisher.publish(key, payload).await
    }
}

impl<P, R: Responder> Responder for Pair<P, R> {
    type Error = R::Error;

    async fn serve_one<H: Handler>(
        &mut self,
        handler: &mut H,
        scratch: &mut [u8],
    ) -> Result<(), R::Error> {
        self.responder.serve_one(handler, scratch).await
    }
}
