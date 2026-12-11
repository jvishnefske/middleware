//! The thermostat wired every way this crate has, in one process on
//! loopback, each asked for a new set point by an operator:
//!
//! * **serial board**: [`board::serial`] over an in-memory byte pipe (what
//!   a UART or USB CDC port is to the firmware), postcard messages. The
//!   operator holds the other end with a [`SerialLink`] of its own.
//! * **zenoh board**: [`board::zenoh`], the heap-free Zenoh client, over a
//!   TCP stream to the operator's Zenoh session, postcard messages.
//! * **posix**: [`posix::daemon`] connecting to the operator's Zenoh
//!   session, protobuf messages, the set point in a file, the temperature
//!   from a file in the format of a Linux thermal zone. The operator finds
//!   it by browsing.
//! * **mesh**: [`mesh::service`] run by `mw-service` on a loopback
//!   listener, protobuf messages. No sidecar runs here, so the operator
//!   sends the `x-forwarded-client-cert` header Envoy would add; a second
//!   caller with another identity is refused.
//!
//! The first three publish readings, and the operator waits for one that
//! says the heater is on (the sensor reads 20.85 °C, the new set point is
//! 22 °C). The mesh service only answers; see `mesh`.
//!
//! Run with
//! `cargo run -p mw-example-thermostat --example three_wirings --all-features`.
//! It finishes in a few seconds and exits 0; `cargo test --all-features`
//! runs it as the test `every_wiring_takes_a_set_point`.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::convert::Infallible;
use std::fmt::Debug;
use std::future::poll_fn;
use std::net::Ipv4Addr;
use std::process::ExitCode;
use std::rc::Rc;
use std::task::{Poll, Waker};
use std::time::Duration;

use embedded_io_async::{ErrorKind, ErrorType, Read, Write};
use middleware::clock::Clock;
use middleware::codec::Codec;
use middleware::codec::postcard::Postcard;
use middleware::codec::prost::Prost;
use middleware::discovery::{Browse, Event};
use middleware::grpc::{GrpcTransport, HealthClient, ServingStatus};
use middleware::serial::link::{RECV_BUF_LEN, SerialLink};
use middleware::typed::{Client, TypedError};
use middleware::zenoh::{SessionConfig, ZenohTransport};
use middleware::zenoh_lite::Zid;
use middleware::zenoh_lite::client::sender_id_of;
use middleware::{HandlerError, KeyFilter, RequestOptions, Subscriber, Target};
use mw_example_thermostat::app::{KIND, READING, SET_POINT, until};
use mw_example_thermostat::messages::{Ack, Reading, SetPoint};
use mw_example_thermostat::posix::{Link, Settings, TokioClock};
use mw_example_thermostat::{board, mesh, posix};
use mw_service::{Config, RunOptions};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tonic::service::interceptor::InterceptedService;
use tonic::transport::Channel;

/// What every sensor here reads: 20.85 °C.
const MEASURED_MK: u32 = 294_000;
/// The set point the operator asks for: 22 °C, above the measurement.
const WANTED: SetPoint = SetPoint {
    millikelvin: 295_150,
};
/// Milliseconds between readings.
const PERIOD_MS: u64 = 100;
/// Bound on each step of the operator.
const STEP: Duration = Duration::from_secs(10);
/// Bound on each call.
const CALL: RequestOptions = RequestOptions::DEFAULT.with_timeout(Duration::from_secs(1));
/// The POSIX daemon's sensor file, in the run's directory.
const SENSOR_FILE: &str = "temp";
/// The identity the mesh service takes set points from.
const OPERATOR: &str = "spiffe://cluster.local/ns/apps/sa/thermostat-operator";
/// An identity it does not.
const STRANGER: &str = "spiffe://cluster.local/ns/apps/sa/someone-else";

/// What the operator saw of one node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Seen {
    /// The answer to the set point request.
    pub ack: Ack,
    /// The first reading with the heater on.
    pub reading: Reading,
}

/// What [`run`] saw, for the test.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Summary {
    /// The board on a serial link.
    pub serial_board: Seen,
    /// The board on Zenoh.
    pub zenoh_board: Seen,
    /// The POSIX daemon.
    pub posix: Seen,
    /// The mesh service's answer to the operator.
    pub mesh: Ack,
    /// Whether the mesh service refused the other caller as `Denied`.
    pub mesh_refused_stranger: bool,
}

/// Maps any error to a message naming the step that failed.
fn fail<E: Debug>(what: &'static str) -> impl FnOnce(E) -> String {
    move |e| format!("{what}: {e:?}")
}

fn show(node: &str, seen: &Seen) {
    println!(
        "{node:<12} set point {} mK acked at revision {}; reading {} mK, heating {}",
        seen.ack.millikelvin, seen.ack.revision, seen.reading.millikelvin, seen.reading.heating
    );
}

/// One direction of the in-memory cable.
#[derive(Default)]
struct Wire {
    bytes: VecDeque<u8>,
    reader: Option<Waker>,
}

/// One end of the cable: an `embedded-io-async` stream, as a UART is.
struct End {
    rx: Rc<RefCell<Wire>>,
    tx: Rc<RefCell<Wire>>,
}

fn cable() -> (End, End) {
    let (a, b) = (Rc::<RefCell<Wire>>::default(), Rc::default());
    let near = End {
        rx: Rc::clone(&a),
        tx: Rc::clone(&b),
    };
    (near, End { rx: b, tx: a })
}

impl ErrorType for End {
    type Error = Infallible;
}

impl Read for End {
    /// Waits for bytes and takes them only when it completes (cancel safe).
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, Infallible> {
        poll_fn(|cx| {
            let mut wire = self.rx.borrow_mut();
            if wire.bytes.is_empty() {
                wire.reader = Some(cx.waker().clone());
                return Poll::Pending;
            }
            let n = buf.len().min(wire.bytes.len());
            for (dst, src) in buf.iter_mut().zip(wire.bytes.drain(..n)) {
                *dst = src;
            }
            Poll::Ready(Ok(n))
        })
        .await
    }
}

impl Write for End {
    async fn write(&mut self, buf: &[u8]) -> Result<usize, Infallible> {
        let mut wire = self.tx.borrow_mut();
        wire.bytes.extend(buf);
        if let Some(reader) = wire.reader.take() {
            reader.wake();
        }
        Ok(buf.len())
    }

    async fn flush(&mut self) -> Result<(), Infallible> {
        Ok(())
    }
}

/// A tokio TCP stream as an `embedded-io-async` stream, as the board's
/// embassy-net socket is.
struct Tcp(TcpStream);

#[derive(Debug)]
struct IoError(std::io::ErrorKind);

impl std::fmt::Display for IoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}", self.0)
    }
}

impl std::error::Error for IoError {}

impl embedded_io_async::Error for IoError {
    fn kind(&self) -> ErrorKind {
        ErrorKind::Other
    }
}

impl ErrorType for Tcp {
    type Error = IoError;
}

impl Read for Tcp {
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, IoError> {
        self.0.read(buf).await.map_err(|e| IoError(e.kind()))
    }
}

impl Write for Tcp {
    async fn write(&mut self, buf: &[u8]) -> Result<usize, IoError> {
        self.0.write(buf).await.map_err(|e| IoError(e.kind()))
    }

    async fn flush(&mut self) -> Result<(), IoError> {
        self.0.flush().await.map_err(|e| IoError(e.kind()))
    }
}

/// The first reading from `readings` with the heater on, within [`STEP`].
async fn heating<S, C>(readings: S, codec: C) -> Result<Reading, String>
where
    S: Subscriber,
    C: Codec<Reading>,
{
    let mut client: Client<S, C, RECV_BUF_LEN> = Client::new(readings, codec);
    tokio::time::timeout(STEP, async {
        loop {
            let sample = client.recv::<Reading>().await.map_err(|e| match e {
                TypedError::Transport(e) => format!("receiving a reading: {e:?}"),
                TypedError::Encode(_) | TypedError::Decode(_) => "decoding a reading".to_owned(),
            })?;
            if sample.message.heating {
                return Ok(sample.message);
            }
        }
    })
    .await
    .map_err(fail("waiting for a reading"))?
}

/// The board on a serial link; the operator on the other end of the cable.
async fn serial_board() -> Result<Seen, String> {
    let (board_end, operator_end) = cable();
    let board = board::serial(
        board_end,
        TokioClock::new(),
        Postcard,
        || MEASURED_MK,
        PERIOD_MS,
    );
    let operator = async {
        let mut clock = TokioClock::new();
        let step_ms = u64::try_from(STEP.as_millis()).unwrap_or(u64::MAX);
        let deadline = clock.now_ms().saturating_add(step_ms);
        let mut client: Client<_, _, RECV_BUF_LEN> =
            Client::new(SerialLink::new(operator_end), Postcard);
        // A serial link has no timeout of its own: the caller bounds the
        // call, here with the application's own `until`.
        let ack: Ack = until(&mut clock, deadline, client.request(SET_POINT, &WANTED))
            .await
            .ok_or("the board did not answer in time")?
            .map_err(fail("serial request"))?;
        let (link, codec) = client.into_parts();
        let reading = heating(link, codec).await?;
        Ok(Seen { ack, reading })
    };
    tokio::select! {
        stopped = board => Err(format!("the serial board stopped: {stopped:?}")),
        seen = operator => seen,
    }
}

/// A free loopback TCP port: bound on port 0 and released, never probed.
fn free_port() -> Result<u16, String> {
    let l = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(fail("bind"))?;
    Ok(l.local_addr().map_err(fail("local addr"))?.port())
}

/// The operator's Zenoh session, listening on one loopback endpoint.
async fn operator_session() -> Result<(ZenohTransport, u16), String> {
    let port = free_port()?;
    let config = SessionConfig::new()
        .listen(format!("tcp/127.0.0.1:{port}"))
        .build()
        .map_err(fail("zenoh config"))?;
    let session = ZenohTransport::open(config)
        .await
        .map_err(fail("zenoh open"))?;
    Ok((session, port))
}

/// Asks the node `target` for the set point until it answers: its
/// responder may not be declared at the operator yet.
async fn ask<C>(operator: &ZenohTransport, codec: C, target: Target) -> Result<Ack, String>
where
    C: Codec<SetPoint> + Codec<Ack, Error = <C as Codec<SetPoint>>::Error>,
    <C as Codec<SetPoint>>::Error: Debug,
{
    let mut client: Client<_, _, 64> = Client::new(operator.clone(), codec);
    let options = CALL.with_target(target);
    tokio::time::timeout(STEP, async {
        loop {
            match client.request_with(SET_POINT, &WANTED, &options).await {
                Ok(ack) => return ack,
                Err(_) => tokio::time::sleep(Duration::from_millis(50)).await,
            }
        }
    })
    .await
    .map_err(fail("waiting for the node to answer"))
}

/// The board on Zenoh: its heap-free client over TCP to the operator.
async fn zenoh_board() -> Result<Seen, String> {
    let (operator, port) = operator_session().await?;
    let readings = operator
        .subscriber(READING)
        .await
        .map_err(fail("subscribe"))?;
    let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port))
        .await
        .map_err(fail("connect"))?;
    let zid = Zid::new([0x4c; 16]).ok_or("zero zenoh id")?;
    let board = board::zenoh(
        Tcp(stream),
        TokioClock::new(),
        zid,
        Postcard,
        || MEASURED_MK,
        PERIOD_MS,
    );
    let operator = async {
        let ack = ask(&operator, Postcard, Target::Node(sender_id_of(zid))).await?;
        let reading = heating(readings, Postcard).await?;
        Ok(Seen { ack, reading })
    };
    tokio::select! {
        stopped = board => Err(format!("the zenoh board stopped: {stopped:?}")),
        seen = operator => seen,
    }
}

/// The POSIX daemon, found by browsing, its store and sensor file in `dir`.
async fn posix_daemon(dir: &std::path::Path) -> Result<Seen, String> {
    let (operator, port) = operator_session().await?;
    let readings = operator
        .subscriber(READING)
        .await
        .map_err(fail("subscribe"))?;
    let mut browser = operator.discovery();
    browser
        .browse(KeyFilter::Exact(KIND.key()))
        .await
        .map_err(fail("browse"))?;
    let settings = Settings {
        link: Link::Connect(format!("tcp/127.0.0.1:{port}")),
        state: dir.join("set-point.kv"),
        sensor: dir.join(SENSOR_FILE),
        instance: "posix-1".to_owned(),
        period_ms: PERIOD_MS,
        run_ms: None,
    };
    let daemon = posix::daemon(settings, Prost);
    let operator = async {
        let mut buf = [0u8; 512];
        let found = tokio::time::timeout(STEP, browser.next(&mut buf))
            .await
            .map_err(fail("waiting for the daemon's announcement"))?
            .map_err(fail("browse"))?;
        let Event::Up(service) = found else {
            return Err("the daemon withdrew".to_owned());
        };
        println!(
            "posix        discovered as {} {}",
            service.kind, service.instance
        );
        let node = service.node.ok_or("the announcement names no node")?;
        let ack = ask(&operator, Prost, Target::Node(node)).await?;
        let reading = heating(readings, Prost).await?;
        Ok(Seen { ack, reading })
    };
    tokio::select! {
        stopped = daemon => Err(format!("the daemon stopped: {stopped:?}")),
        seen = operator => seen,
    }
}

/// A typed client that calls `channel` as `principal`: the header an
/// Istio sidecar sets on a call it authenticated.
fn calling_as(
    channel: &Channel,
    principal: &'static str,
) -> Client<impl middleware::Requester<Error = middleware::grpc::GrpcError>, Prost, 64> {
    let xfcc = format!("By=spiffe://cluster.local/ns/apps/sa/thermostat;Hash=00;URI={principal}");
    let with_identity = move |mut request: tonic::Request<()>| {
        let value = xfcc
            .parse()
            .map_err(|_| tonic::Status::internal("header"))?;
        request
            .metadata_mut()
            .insert("x-forwarded-client-cert", value);
        Ok(request)
    };
    Client::new(
        GrpcTransport::new(InterceptedService::new(channel.clone(), with_identity)),
        Prost,
    )
}

/// The mesh service on a loopback listener: the operator's answer, and
/// whether another identity was refused.
async fn mesh_service() -> Result<(Ack, bool), String> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .map_err(fail("bind"))?;
    let addr = listener.local_addr().map_err(fail("local addr"))?;
    let service = mesh::service(Prost, OPERATOR).map_err(fail("service"))?;
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let runner = tokio::spawn(service.run_with_options(
        Config::default(),
        RunOptions::new().listener(listener),
        async {
            let _ = stopped.await;
        },
    ));
    let channel = Channel::from_shared(format!("http://{addr}"))
        .map_err(fail("uri"))?
        .connect_lazy();
    let mut health = HealthClient::new(channel.clone());
    tokio::time::timeout(STEP, async {
        while health.check("").await.ok() != Some(ServingStatus::Serving) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .map_err(fail("waiting for the service to be ready"))?;

    let ack: Ack = calling_as(&channel, OPERATOR)
        .request_with(SET_POINT, &WANTED, &CALL)
        .await
        .map_err(fail("mesh request"))?;
    let refused: Result<Ack, _> = calling_as(&channel, STRANGER)
        .request_with(SET_POINT, &WANTED, &CALL)
        .await;
    let refused = matches!(
        &refused,
        Err(TypedError::Transport(e)) if e.handler_error() == Some(HandlerError::Denied)
    );

    drop(stop);
    tokio::time::timeout(STEP, runner)
        .await
        .map_err(fail("waiting for the service to stop"))?
        .map_err(fail("service task"))?
        .map_err(fail("service"))?;
    Ok((ack, refused))
}

/// Runs every wiring; see the module docs. `dir` holds the POSIX daemon's
/// sensor file ([`SENSOR_FILE`]) and gets its store.
pub async fn run(dir: &std::path::Path) -> Result<Summary, String> {
    let serial_board = serial_board().await?;
    show("serial board", &serial_board);
    let zenoh_board = zenoh_board().await?;
    show("zenoh board", &zenoh_board);
    let posix = posix_daemon(dir).await?;
    show("posix", &posix);
    let (mesh, mesh_refused_stranger) = mesh_service().await?;
    println!(
        "mesh         set point {} mK acked at revision {}; another identity refused: {}",
        mesh.millikelvin, mesh.revision, mesh_refused_stranger
    );
    Ok(Summary {
        serial_board,
        zenoh_board,
        posix,
        mesh,
        mesh_refused_stranger,
    })
}

/// [`run`] on a multi-thread runtime, in a fresh directory that is removed
/// afterwards. On a thread with the main thread's 8 MiB stack: unoptimised,
/// polling every backend's futures in one task needs more than a test
/// thread has.
fn run_blocking() -> Result<Summary, String> {
    let thread = std::thread::Builder::new()
        .stack_size(8 << 20)
        .spawn(|| {
            let dir = std::env::temp_dir().join(format!("mw-thermostat-{}", std::process::id()));
            std::fs::create_dir_all(&dir).map_err(fail("create directory"))?;
            // A Linux thermal zone reports millidegrees Celsius: 20.85 °C.
            std::fs::write(dir.join(SENSOR_FILE), "20850\n").map_err(fail("sensor file"))?;
            let summary = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .map_err(fail("runtime"))
                .and_then(|rt| {
                    rt.block_on(async {
                        tokio::time::timeout(Duration::from_secs(60), run(&dir))
                            .await
                            .map_err(fail("run"))?
                    })
                });
            let _ = std::fs::remove_dir_all(&dir);
            summary
        })
        .map_err(fail("thread"))?;
    thread.join().map_err(|_| "the run panicked".to_owned())?
}

fn main() -> ExitCode {
    match run_blocking() {
        Ok(_) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("three_wirings: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_wiring_takes_a_set_point() {
        let summary = run_blocking().expect("runs");
        let seen = |revision| Seen {
            ack: Ack {
                millikelvin: WANTED.millikelvin,
                revision,
            },
            reading: Reading {
                millikelvin: MEASURED_MK,
                heating: true,
            },
        };
        // Revision 1: each node's store took its first write.
        assert_eq!(
            summary,
            Summary {
                serial_board: seen(1),
                zenoh_board: seen(1),
                posix: seen(1),
                mesh: seen(1).ack,
                mesh_refused_stranger: true,
            }
        );
    }
}
