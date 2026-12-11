//! The POSIX wiring (feature `posix`): a Zenoh session on tokio.
//!
//! [`daemon`] is the whole process, configured from the environment
//! ([`Settings`]); the binary `thermostat-posix` is its `main`.
//!
//! [`zenoh`] takes an open session, so the caller decides how the process
//! reaches its peers ([`SessionConfig`](middleware::zenoh::SessionConfig):
//! a router to connect to, an endpoint to listen on, mutual TLS). It
//! announces the thermostat on that session, then runs the same loop the
//! boards run, with the session as the publisher and a Zenoh responder
//! beside it.

use core::convert::Infallible;
use std::format;
use std::path::PathBuf;
use std::string::String;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use middleware::clock::Clock;
use middleware::codec::Codec;
use middleware::kv::KvStoreSync;
use middleware::kv::file::{FileKv, Options as FileOptions};
use middleware::zenoh::{SessionConfig, ZenohError, ZenohTransport};

use crate::app::{Pair, RunError, SET_POINT, Thermostat, announce, run};
use crate::messages::{Ack, Reading, SetPoint};

/// Bytes for one request and its response.
pub const SCRATCH: usize = 256;

/// tokio's timer as the application's [`Clock`].
#[derive(Debug, Clone, Copy)]
pub struct TokioClock(Instant);

impl TokioClock {
    /// A clock whose zero is now.
    pub fn new() -> Self {
        TokioClock(Instant::now())
    }
}

impl Default for TokioClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for TokioClock {
    fn now_ms(&mut self) -> u64 {
        u64::try_from(self.0.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    async fn sleep_until_ms(&mut self, deadline_ms: u64) {
        let now_ms = self.now_ms();
        tokio::time::sleep(Duration::from_millis(deadline_ms.saturating_sub(now_ms))).await;
    }
}

/// The thermostat on `session`, announced as `instance`, its set point in
/// `store`, reporting every `period_ms`.
pub async fn zenoh<C, S, F>(
    session: ZenohTransport,
    instance: &str,
    codec: C,
    store: S,
    sensor: F,
    period_ms: u64,
) -> Result<Infallible, RunError<ZenohError, ZenohError>>
where
    C: Codec<SetPoint> + Codec<Ack> + Codec<Reading>,
    S: KvStoreSync,
    F: FnMut() -> u32,
{
    let responder = session
        .responder(SET_POINT)
        .await
        .map_err(RunError::Serve)?;
    // The handle holds the announcement, so it lives as long as the loop.
    let mut discovery = session.discovery();
    announce(&mut discovery, instance)
        .await
        .map_err(RunError::Serve)?;
    let mut node = Pair {
        publisher: session,
        responder,
    };
    let mut app = Thermostat::new(codec, store);
    let mut scratch = [0u8; SCRATCH];
    run(
        &mut node,
        &mut TokioClock::new(),
        &mut app,
        sensor,
        period_ms,
        &mut scratch,
    )
    .await
}

/// The offset of the Celsius scale, in millikelvin.
const ZERO_CELSIUS_MK: i64 = 273_150;

/// A temperature in millikelvin from the text of a Linux thermal zone
/// (`/sys/class/thermal/thermal_zone0/temp`: millidegrees Celsius), or
/// `None` when it is not a number or is below absolute zero. Pure.
pub fn millikelvin(sysfs_text: &str) -> Option<u32> {
    let millicelsius: i64 = sysfs_text.trim().parse().ok()?;
    u32::try_from(millicelsius.checked_add(ZERO_CELSIUS_MK)?).ok()
}

/// One reading of the sensor file at `path`, in millikelvin, on the
/// blocking pool; 0 K when the file cannot be read or is not a temperature.
async fn sample(path: PathBuf) -> u32 {
    tokio::task::spawn_blocking(move || {
        std::fs::read_to_string(path)
            .ok()
            .and_then(|text| millikelvin(&text))
    })
    .await
    .ok()
    .flatten()
    .unwrap_or(0)
}

/// How the process reaches its Zenoh peers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Link {
    /// Connects to a router as a client (`MW_ZENOH_ROUTER`).
    Connect(String),
    /// Listens for peers (`THERMOSTAT_LISTEN`).
    Listen(String),
}

/// The daemon's settings, from its environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// The Zenoh endpoint, for example `tcp/192.0.2.10:7447`.
    pub link: Link,
    /// The file the set point is kept in (`THERMOSTAT_STATE`).
    pub state: PathBuf,
    /// The file the temperature is read from (`THERMOSTAT_SENSOR`, by
    /// default the first thermal zone).
    pub sensor: PathBuf,
    /// The instance name announced (`THERMOSTAT_INSTANCE`, by default
    /// `thermostat`).
    pub instance: String,
    /// Milliseconds between readings (`THERMOSTAT_PERIOD_MS`, by default
    /// 1000).
    pub period_ms: u64,
    /// Stop after this many milliseconds (`THERMOSTAT_RUN_MS`); without
    /// it the daemon runs until it fails or is stopped.
    pub run_ms: Option<u64>,
}

/// What the daemon reads when `THERMOSTAT_SENSOR` is unset.
pub const DEFAULT_SENSOR: &str = "/sys/class/thermal/thermal_zone0/temp";

impl Settings {
    /// Parses the variables named on the fields, read through `var`. Pure:
    /// pass `|k| std::env::var(k).ok()` for the process environment.
    pub fn from_env(var: &impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let get = |name: &str| var(name).filter(|v| !v.is_empty());
        let number = |name: &str| {
            get(name)
                .map(|v| {
                    v.parse::<u64>()
                        .map_err(|_| format!("{name}: not a number: {v}"))
                })
                .transpose()
        };
        let link = match (get("THERMOSTAT_LISTEN"), get("MW_ZENOH_ROUTER")) {
            (Some(endpoint), None) => Link::Listen(endpoint),
            (None, Some(endpoint)) => Link::Connect(endpoint),
            (Some(_), Some(_)) => {
                return Err("set MW_ZENOH_ROUTER or THERMOSTAT_LISTEN, not both".into());
            }
            (None, None) => {
                return Err(
                    "set MW_ZENOH_ROUTER (a router to connect to) or THERMOSTAT_LISTEN".into(),
                );
            }
        };
        Ok(Settings {
            link,
            state: get("THERMOSTAT_STATE")
                .ok_or("THERMOSTAT_STATE is not set: the file that keeps the set point")?
                .into(),
            sensor: get("THERMOSTAT_SENSOR")
                .unwrap_or_else(|| DEFAULT_SENSOR.into())
                .into(),
            instance: get("THERMOSTAT_INSTANCE").unwrap_or_else(|| "thermostat".into()),
            period_ms: number("THERMOSTAT_PERIOD_MS")?.unwrap_or(1_000),
            run_ms: number("THERMOSTAT_RUN_MS")?,
        })
    }
}

/// The daemon: opens the store and the session `settings` name and runs
/// the thermostat with `codec`. `Ok` only when `settings.run_ms` elapsed.
/// A sensor file that cannot be read reports 0 K.
pub async fn daemon<C>(settings: Settings, codec: C) -> Result<(), String>
where
    C: Codec<SetPoint> + Codec<Ack> + Codec<Reading>,
{
    // Opening replays the log from disk: off the async threads.
    let state = settings.state.clone();
    let store = tokio::task::spawn_blocking(move || FileKv::open(&state, FileOptions::default()))
        .await
        .map_err(|e| format!("opening the store: {e}"))?
        .map_err(|e| format!("{}: {e:?}", settings.state.display()))?;
    let config = match &settings.link {
        Link::Connect(endpoint) => SessionConfig::new().connect(endpoint.clone()).client(),
        Link::Listen(endpoint) => SessionConfig::new().listen(endpoint.clone()),
    };
    let config = config.build().map_err(|e| format!("zenoh: {e}"))?;
    let session = ZenohTransport::open(config)
        .await
        .map_err(|e| format!("zenoh: {e}"))?;
    // The loop's sensor is a plain function, so the file is read off the
    // async threads, once per period, and the loop takes the latest value.
    let latest = Arc::new(AtomicU32::new(sample(settings.sensor.clone()).await));
    let sampler = tokio::spawn({
        let (latest, path) = (Arc::clone(&latest), settings.sensor.clone());
        let period = Duration::from_millis(settings.period_ms);
        async move {
            loop {
                tokio::time::sleep(period).await;
                latest.store(sample(path.clone()).await, Ordering::Relaxed);
            }
        }
    });
    let running = zenoh(
        session,
        &settings.instance,
        codec,
        store,
        || latest.load(Ordering::Relaxed),
        settings.period_ms,
    );
    let stopped = match settings.run_ms {
        Some(ms) => tokio::time::timeout(Duration::from_millis(ms), running)
            .await
            .ok(),
        None => Some(running.await),
    };
    sampler.abort();
    match stopped {
        None => Ok(()),
        Some(Err(e)) => Err(format!("thermostat: {e:?}")),
        Some(Ok(never)) => match never {},
    }
}
