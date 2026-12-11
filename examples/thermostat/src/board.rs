//! The microcontroller wirings (feature `board`): `no_std`, no heap.
//!
//! Both take what a firmware has after bringing its hardware up: a byte
//! stream (`embedded-io-async`), a [`Clock`] and a function that reads the
//! sensor. The firmware's `main` awaits one of them and restarts it when
//! it returns.
//!
//! * [`serial`]: a UART or a USB CDC port. The link is the node: one value
//!   that publishes and answers. This is how the RP, STM32, nRF52 and ESP
//!   base firmwares of this repository talk to their host.
//! * [`zenoh`]: one TCP stream to a Zenoh router, through the heap-free
//!   client `zenoh_lite`. This is how the i.MX RT firmware joins the
//!   router on Ethernet.
//!
//! The codec is the caller's choice. `Postcard` works on every board. The
//! protobuf codec needs `alloc` and does not build for `thumbv6m` at all;
//! see the README, "Protobuf on a microcontroller".

use core::convert::Infallible;

use embedded_io_async::{Read, Write};
use middleware::clock::Clock;
use middleware::codec::Codec;
use middleware::kv::table::KvTable;
use middleware::serial::link::{LinkError, RECV_BUF_LEN, SerialLink};
use middleware::zenoh_lite::{Config, LiteError, ZenohLite, Zid};

use crate::app::{RunError, SET_POINT, Thermostat, run};
use crate::messages::{Ack, Reading, SetPoint};

/// The board's store: one entry in RAM, no heap. The set point lasts until
/// reset; a board that must keep it implements `KvStoreSync` over its
/// flash.
pub type Store = KvTable<1, 32, 4>;

/// Bytes for one Zenoh request and its response.
pub const ZENOH_SCRATCH: usize = 256;

/// The thermostat on a serial link, reporting every `period_ms`.
pub async fn serial<IO, K, C, F>(
    io: IO,
    mut clock: K,
    codec: C,
    sensor: F,
    period_ms: u64,
) -> Result<Infallible, RunError<LinkError<IO::Error>, LinkError<IO::Error>>>
where
    IO: Read + Write,
    K: Clock,
    C: Codec<SetPoint> + Codec<Ack> + Codec<Reading>,
    F: FnMut() -> u32,
{
    let mut link: SerialLink<IO> = SerialLink::new(io);
    let mut app = Thermostat::new(codec, Store::new());
    let mut scratch = [0u8; RECV_BUF_LEN];
    run(
        &mut link,
        &mut clock,
        &mut app,
        sensor,
        period_ms,
        &mut scratch,
    )
    .await
}

/// The thermostat as a Zenoh node over `stream`, a TCP connection to a
/// router or a peer's listener. `clock` is cloned: the client keeps one
/// for its keep-alives and the loop uses the other.
pub async fn zenoh<IO, K, C, F>(
    stream: IO,
    mut clock: K,
    zid: Zid,
    codec: C,
    sensor: F,
    period_ms: u64,
) -> Result<Infallible, RunError<LiteError<IO::Error>, LiteError<IO::Error>>>
where
    IO: Read + Write,
    K: Clock + Clone,
    C: Codec<SetPoint> + Codec<Ack> + Codec<Reading>,
    F: FnMut() -> u32,
{
    let mut client: ZenohLite<IO, K> = ZenohLite::new(stream, clock.clone(), Config::new(zid));
    client.open().await.map_err(RunError::Serve)?;
    client
        .declare_queryable(SET_POINT)
        .await
        .map_err(RunError::Serve)?;
    let mut app = Thermostat::new(codec, Store::new());
    let mut scratch = [0u8; ZENOH_SCRATCH];
    run(
        &mut client,
        &mut clock,
        &mut app,
        sensor,
        period_ms,
        &mut scratch,
    )
    .await
}
