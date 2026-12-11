//! The application without a deployment: the wire bytes of its messages,
//! the handler as a pure function, and the loop over the in-process
//! backend with each codec.

use std::convert::Infallible;
use std::time::Duration;

use middleware::clock::Clock;
use middleware::codec::Codec;
use middleware::codec::postcard::Postcard;
use middleware::codec::prost::Prost;
use middleware::discovery::{Browse, Event};
use middleware::kv::table::KvTable;
use middleware::kv::{Entry, Expect, Flow, KvError, KvLimits, KvStoreSync, Revision, Scan};
use middleware::transport::memory::{MemoryBus, MemoryError};
use middleware::transport::{Handler, HandlerError, Publisher, Request, RequestMeta, Responder};
use middleware::typed::Client;
use middleware::{Key, KeyFilter, RequestOptions, SenderId};
use mw_example_thermostat::app::{
    DEFAULT_SET_POINT_MK, KIND, MAX_MESSAGE, MAX_SET_POINT_MK, MIN_SET_POINT_MK, Pair,
    PublishError, READING, RunError, SET_POINT, STORED, Thermostat, announce, publish_reading, run,
    until,
};
use mw_example_thermostat::messages::{Ack, Reading, SetPoint};

type Store = KvTable<1, 32, 4>;

const WARM: Reading = Reading {
    millikelvin: 294_000,
    heating: true,
};
const WANTED: SetPoint = SetPoint {
    millikelvin: 295_150,
};

fn encoded<T, C: Codec<T>>(codec: &C, value: &T) -> Vec<u8> {
    let mut buf = [0u8; MAX_MESSAGE];
    let n = codec.encode(value, &mut buf).expect("fits MAX_MESSAGE");
    buf[..n].to_vec()
}

/// The bytes a peer generated from the `.proto` in `messages` reads and
/// writes: field 1 as a varint, field 2 as a varint, defaults left out.
#[test]
fn protobuf_bytes_are_the_schema_in_the_docs() {
    assert_eq!(encoded(&Prost, &WARM), [0x08, 0xF0, 0xF8, 0x11, 0x10, 0x01]);
    let cold = Reading {
        millikelvin: 1,
        heating: false,
    };
    assert_eq!(encoded(&Prost, &cold), [0x08, 0x01]);
    assert_eq!(encoded(&Prost, &WANTED), [0x08, 0xEE, 0x81, 0x12]);
    let ack = Ack {
        millikelvin: WANTED.millikelvin,
        revision: 1,
    };
    assert_eq!(encoded(&Prost, &ack), [0x08, 0xEE, 0x81, 0x12, 0x10, 0x01]);
    assert_eq!(
        Codec::<Ack>::decode(&Prost, &encoded(&Prost, &ack)),
        Ok(ack)
    );
}

/// The two codecs do not read each other: a key carries one of them.
#[test]
fn postcard_bytes_are_not_protobuf() {
    let postcard = encoded(&Postcard, &WARM);
    assert_eq!(postcard, [0xF0, 0xF8, 0x11, 0x01]);
    assert_ne!(postcard, encoded(&Prost, &WARM));
    assert_eq!(Codec::<Reading>::decode(&Postcard, &postcard), Ok(WARM));
    // Largest values of every field fit the buffer in both codecs.
    let widest = Ack {
        millikelvin: u32::MAX,
        revision: u64::MAX,
    };
    assert!(encoded(&Prost, &widest).len() <= MAX_MESSAGE);
    assert!(encoded(&Postcard, &widest).len() <= MAX_MESSAGE);
}

fn ask<H: Handler>(
    handler: &mut H,
    key: Key<'_>,
    body: &[u8],
    meta: RequestMeta<'_>,
) -> Result<Ack, HandlerError> {
    let mut out = [0u8; MAX_MESSAGE];
    let n = handler.handle(&Request::new(key, body).with_meta(meta), &mut out)?;
    Ok(Codec::<Ack>::decode(&Prost, &out[..n]).expect("an ack"))
}

#[test]
fn handler_checks_key_body_and_range_then_stores() {
    let mut app = Thermostat::new(Prost, Store::new());
    assert_eq!(app.set_point_mk(), DEFAULT_SET_POINT_MK);
    assert!(!app.reading(294_000).heating);

    let wanted = encoded(&Prost, &WANTED);
    let none = RequestMeta::NONE;
    assert_eq!(
        ask(&mut app, READING, &wanted, none),
        Err(HandlerError::NotFound)
    );
    assert_eq!(
        ask(&mut app, SET_POINT, &[0xFF], none),
        Err(HandlerError::InvalidRequest)
    );
    for out_of_range in [MIN_SET_POINT_MK - 1, MAX_SET_POINT_MK + 1] {
        let body = encoded(
            &Prost,
            &SetPoint {
                millikelvin: out_of_range,
            },
        );
        assert_eq!(
            ask(&mut app, SET_POINT, &body, none),
            Err(HandlerError::InvalidRequest)
        );
    }
    assert_eq!(app.set_point_mk(), DEFAULT_SET_POINT_MK);

    // A response buffer too small for the ack: nothing else is wrong.
    let mut tiny = [0u8; 1];
    assert_eq!(
        app.handle(&Request::new(SET_POINT, &wanted), &mut tiny),
        Err(HandlerError::BufferTooSmall)
    );

    let ack = ask(&mut app, SET_POINT, &wanted, none).expect("accepted");
    assert_eq!(ack.millikelvin, WANTED.millikelvin);
    assert_eq!(app.set_point_mk(), WANTED.millikelvin);
    assert_eq!(app.reading(294_000), WARM);

    // A restart with the same store comes back with the set point.
    let mut store = app.into_store();
    let mut raw = [0u8; 4];
    let stored = store
        .get(STORED, &mut raw)
        .expect("readable")
        .expect("stored");
    assert_eq!(stored.revision, Revision(ack.revision));
    let restarted = Thermostat::new(Prost, store);
    assert_eq!(restarted.set_point_mk(), WANTED.millikelvin);
}

#[test]
fn operator_is_the_only_caller_once_one_is_named() {
    const OPERATOR: &str = "spiffe://cluster.local/ns/apps/sa/thermostat-operator";
    let mut app = Thermostat::new(Prost, Store::new()).with_operator(OPERATOR);
    let wanted = encoded(&Prost, &WANTED);
    // A transport that authenticates nobody reports no principal.
    assert_eq!(
        ask(&mut app, SET_POINT, &wanted, RequestMeta::NONE),
        Err(HandlerError::Denied)
    );
    let stranger = RequestMeta::NONE.with_principal("spiffe://cluster.local/ns/apps/sa/other");
    assert_eq!(
        ask(&mut app, SET_POINT, &wanted, stranger),
        Err(HandlerError::Denied)
    );
    let operator = RequestMeta::NONE.with_principal(OPERATOR);
    assert!(ask(&mut app, SET_POINT, &wanted, operator).is_ok());
}

/// A store with no room.
struct Full;

impl KvStoreSync for Full {
    type Error = Infallible;
    const LIMITS: KvLimits = KvLimits {
        max_key: 32,
        max_value: 4,
    };

    fn get<'b>(
        &mut self,
        _: Key<'_>,
        _: &'b mut [u8],
    ) -> Result<Option<Entry<'b>>, KvError<Infallible>> {
        Err(KvError::Full)
    }

    fn put(&mut self, _: Key<'_>, _: &[u8], _: Expect) -> Result<Revision, KvError<Infallible>> {
        Err(KvError::Full)
    }

    fn delete(&mut self, _: Key<'_>, _: Expect) -> Result<Option<Revision>, KvError<Infallible>> {
        Err(KvError::Full)
    }

    fn scan<F>(
        &mut self,
        _: KeyFilter<'_>,
        _: Option<Key<'_>>,
        _: &mut [u8],
        _: F,
    ) -> Result<Scan, KvError<Infallible>>
    where
        F: FnMut(Key<'_>, Entry<'_>) -> Flow,
    {
        Err(KvError::Full)
    }
}

#[test]
fn a_set_point_that_cannot_be_stored_is_not_put_in_force() {
    let mut app = Thermostat::new(Prost, Full);
    assert_eq!(app.set_point_mk(), DEFAULT_SET_POINT_MK);
    assert_eq!(
        ask(
            &mut app,
            SET_POINT,
            &encoded(&Prost, &WANTED),
            RequestMeta::NONE
        ),
        Err(HandlerError::Internal)
    );
    assert_eq!(app.set_point_mk(), DEFAULT_SET_POINT_MK);
}

/// tokio's timer as the application's clock.
struct TestClock(tokio::time::Instant);

impl Clock for TestClock {
    fn now_ms(&mut self) -> u64 {
        u64::try_from(self.0.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    async fn sleep_until_ms(&mut self, deadline_ms: u64) {
        tokio::time::sleep_until(self.0 + Duration::from_millis(deadline_ms)).await;
    }
}

#[tokio::test(start_paused = true)]
async fn until_gives_the_output_or_gives_up_at_the_deadline() {
    let mut clock = TestClock(tokio::time::Instant::now());
    assert_eq!(until(&mut clock, 50, async { 7 }).await, Some(7));
    let never = std::future::pending::<()>();
    assert_eq!(until(&mut clock, 50, never).await, None);
    assert!(clock.now_ms() >= 50);
}

/// The whole application over the in-process bus: the thermostat on one
/// node, an operator on another.
async fn runs_over_the_memory_backend<C>(codec: C)
where
    C: Codec<SetPoint> + Codec<Ack, Error = <C as Codec<SetPoint>>::Error> + Codec<Reading> + Copy,
    <C as Codec<SetPoint>>::Error: std::fmt::Debug,
    <C as Codec<Reading>>::Error: std::fmt::Debug,
{
    let bus = MemoryBus::new();
    let device = bus.node(SenderId([1; 8]));
    let operator = bus.node(SenderId([2; 8]));

    let mut node = Pair {
        responder: device
            .responder(KeyFilter::Exact(SET_POINT))
            .expect("responder"),
        publisher: device,
    };
    let mut app = Thermostat::new(codec, Store::new());
    let mut clock = TestClock(tokio::time::Instant::now());
    let mut scratch = [0u8; 256];
    let thermostat = run(
        &mut node,
        &mut clock,
        &mut app,
        || 294_000,
        100,
        &mut scratch,
    );

    let readings = operator
        .subscriber(KeyFilter::Exact(READING))
        .expect("subscriber");
    let asks = async {
        let mut readings: Client<_, _, 64> = Client::new(readings, codec);
        // Before any request the heater is off: 20.85 °C is above 20 °C.
        let first = readings.recv::<Reading>().await.expect("a reading");
        assert_eq!(first.message.millikelvin, 294_000);
        assert!(!first.message.heating);
        assert_eq!(first.meta.sender, Some(SenderId([1; 8])));

        let mut caller: Client<_, _, 64> = Client::new(operator, codec);
        let options = RequestOptions::DEFAULT.with_timeout(Duration::from_secs(1));
        let ack: Ack = caller
            .request_with(SET_POINT, &WANTED, &options)
            .await
            .expect("an ack");
        assert_eq!(ack.millikelvin, WANTED.millikelvin);
        loop {
            let next = readings.recv::<Reading>().await.expect("a reading");
            if next.message.heating {
                break;
            }
        }
    };
    tokio::select! {
        stopped = thermostat => panic!("the thermostat stopped: {stopped:?}"),
        () = asks => {}
    }
    assert_eq!(app.set_point_mk(), WANTED.millikelvin);
}

#[tokio::test(start_paused = true)]
async fn the_loop_serves_and_reports_with_protobuf() {
    runs_over_the_memory_backend(Prost).await;
}

#[tokio::test(start_paused = true)]
async fn the_loop_serves_and_reports_with_postcard() {
    runs_over_the_memory_backend(Postcard).await;
}

#[tokio::test(start_paused = true)]
async fn announce_is_seen_by_a_browser() {
    let bus = MemoryBus::new();
    let mut browser = bus.node(SenderId([2; 8])).discovery().expect("discovery");
    browser
        .browse(KeyFilter::Exact(KIND.key()))
        .await
        .expect("browse");
    let mut announcer = bus.node(SenderId([1; 8])).discovery().expect("discovery");
    announce(&mut announcer, "bench-1").await.expect("announce");
    let mut buf = [0u8; 256];
    match browser.next(&mut buf).await.expect("an event") {
        Event::Up(service) => {
            assert_eq!(service.kind, KIND);
            assert_eq!(service.instance, "bench-1");
        }
        other => panic!("expected Up, got {other:?}"),
    }
}

/// A node that fails where it is told to.
struct Broken {
    publish: Result<(), MemoryError>,
    serve: Result<(), MemoryError>,
}

impl Publisher for Broken {
    type Error = MemoryError;

    async fn publish(&mut self, _: Key<'_>, _: &[u8]) -> Result<(), MemoryError> {
        self.publish.clone()
    }
}

impl Responder for Broken {
    type Error = MemoryError;

    async fn serve_one<H: Handler>(&mut self, _: &mut H, _: &mut [u8]) -> Result<(), MemoryError> {
        match self.serve.clone() {
            // Nothing to serve: wait for the report instead.
            Ok(()) => std::future::pending().await,
            Err(e) => Err(e),
        }
    }
}

/// A codec that claims a length whatever the message.
#[derive(Clone, Copy)]
struct Claims(Result<usize, ()>);

impl<T: Default> Codec<T> for Claims {
    type Error = ();

    fn encode(&self, _: &T, _: &mut [u8]) -> Result<usize, ()> {
        self.0
    }

    fn decode(&self, _: &[u8]) -> Result<T, ()> {
        Ok(T::default())
    }
}

async fn stops_with<C>(node: Broken, codec: C) -> RunError<MemoryError, MemoryError>
where
    C: Codec<SetPoint> + Codec<Ack> + Codec<Reading>,
{
    let mut node = node;
    let mut app = Thermostat::new(codec, Store::new());
    let mut clock = TestClock(tokio::time::Instant::now());
    let mut scratch = [0u8; 64];
    match run(&mut node, &mut clock, &mut app, || 0, 10, &mut scratch).await {
        Ok(never) => match never {},
        Err(e) => e,
    }
}

#[tokio::test(start_paused = true)]
async fn the_loop_stops_on_the_first_failure_and_says_which() {
    let healthy = || Broken {
        publish: Ok(()),
        serve: Ok(()),
    };
    let serve = Broken {
        serve: Err(MemoryError::Timeout),
        ..healthy()
    };
    assert_eq!(
        stops_with(serve, Prost).await,
        RunError::Serve(MemoryError::Timeout)
    );
    let publish = Broken {
        publish: Err(MemoryError::NoResponder),
        ..healthy()
    };
    assert_eq!(
        stops_with(publish, Prost).await,
        RunError::Publish(MemoryError::NoResponder)
    );
    assert_eq!(
        stops_with(healthy(), Claims(Err(()))).await,
        RunError::Encode
    );

    // A codec that reports more bytes than the buffer has is an encode
    // failure, not a panic.
    let mut node = healthy();
    assert_eq!(
        publish_reading(&mut node, &Claims(Ok(MAX_MESSAGE + 1)), &WARM).await,
        Err(PublishError::Encode)
    );
    assert_eq!(
        publish_reading(&mut node, &Claims(Ok(MAX_MESSAGE)), &WARM).await,
        Ok(())
    );
}
