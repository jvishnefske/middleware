//! The device over Zenoh (feature `zenoh`, off by default: the default
//! mwctl stays free of the cloud crates, `scripts/check-features.sh`).
//!
//! [`ZenohLink`] is an [`Endpoint`] that sends every request as a Zenoh
//! query on the board's per-node key (`@mw/node/<node>/<key>`,
//! `Target::Node`), so exactly one board answers. The host session is a
//! Zenoh peer that either connects to an endpoint (a router, or a board's
//! peer listener) or listens for boards that connect to it (the RT1050
//! base firmware is a Zenoh client of its `sys/zenoh/endpoint`, often the
//! host itself).
//!
//! A board on the network accepts only what its Zenoh gate allows
//! (`firmware-imxrt/src/zenoh_mgmt.rs`, ZN5): uploads and firmware
//! updates with signed commits, and start/stop and firmware
//! reboot/confirm/abort only as signed control requests addressed to the
//! board's [`target`] address. Monitoring is not offered here
//! ([`Endpoint::next_event`] only waits).

use crate::error::Error;
use crate::link::{Endpoint, Event, Pace, Timeouts, pace};
use middleware::Key;
use middleware::transport::{HandlerError, RequestOptions, Requester, SenderId, Target};
use middleware::zenoh::{ClientTls, SessionConfig, ZenohError, ZenohTransport};
use std::time::{Duration, Instant};

/// How long one query on an ordinary key may take, unless `--timeout`
/// says otherwise.
pub const QUERY_TIMEOUT: Duration = Duration::from_secs(2);
/// Floor for the queries a board answers only after erasing or programming
/// flash: an RT1050 erases a 256 KiB HyperFlash block (up to 4 s) inside
/// them.
pub const SLOW_QUERY_TIMEOUT: Duration = Duration::from_secs(8);
/// How long [`ZenohLink::wait_for_board`] waits for the first `sys/info`
/// by default: the board may be reconnecting to a host that just started
/// listening.
pub const BOARD_WAIT: Duration = Duration::from_secs(5);
/// Pause between two `sys/info` queries of [`ZenohLink::wait_for_board`].
const BOARD_RETRY: Duration = Duration::from_millis(500);

/// The timeout of one query on `key`, where `request` is the timeout of an
/// ordinary key ([`QUERY_TIMEOUT`], or `--timeout`). The classes are the
/// serial link's ([`pace`]) with Zenoh's floors: a longer `request` wins,
/// a shorter one does not shorten a floor.
///
/// * [`Pace::Plain`] takes `request`.
/// * [`Pace::Settle`] takes at least the serial link's floor (1 s).
/// * [`Pace::Erase`] and [`Pace::Hash`] (`sys/loader/begin|commit`,
///   `sys/trust/claim`, `sys/fw/begin|confirm|commit`) take at least
///   [`SLOW_QUERY_TIMEOUT`].
/// * Every `sys/os/*` request but `info` (they exist only over Zenoh)
///   takes at least [`SLOW_QUERY_TIMEOUT`]: a chunk is 64 KiB written to
///   the root device. `sys/os/commit` takes at least [`OS_COMMIT_TIMEOUT`].
/// * `sys/native/chunk` takes at least [`SLOW_QUERY_TIMEOUT`] (64 KiB to a
///   file); the other `sys/native/*` requests have their [`Pace`].
/// * `sys/fw/chunk` takes at least [`SLOW_QUERY_TIMEOUT`] too: on the
///   RT1050 a chunk that starts a new HyperFlash block erases it first (up
///   to 4 s), and one query should cover that instead of a resend.
pub fn query_timeout(key: Key<'_>, request: Duration) -> Duration {
    use middleware::os_ab::wire::keys as os;
    if key == os::COMMIT {
        return request.max(OS_COMMIT_TIMEOUT);
    }
    if (key != os::INFO && os::ALL.contains(&key)) || key == middleware::fw_ota::keys::CHUNK {
        return request.max(SLOW_QUERY_TIMEOUT);
    }
    // A native payload's chunk is 64 KiB written to a file.
    if key == middleware::native::keys::CHUNK {
        return request.max(SLOW_QUERY_TIMEOUT);
    }
    match pace(key) {
        Pace::Plain => request,
        Pace::Settle => request.max(Timeouts::default().settle),
        Pace::Erase | Pace::Hash => request.max(SLOW_QUERY_TIMEOUT),
    }
}

/// How long to wait for the board's first `sys/info`: [`BOARD_WAIT`]. An
/// explicit `--timeout` does not shorten it (a board that is still
/// connecting is not a slow answer) and lengthens it only when it is
/// longer, so that one full query fits.
pub fn board_wait(timeout: Option<Duration>) -> Duration {
    BOARD_WAIT.max(timeout.unwrap_or(Duration::ZERO))
}

/// How long `sys/os/commit` may take: a posix-node reads the written slot
/// back to hash it (a few GB from a USB stick) before it answers, and waits
/// as long for its controller (posix-node `sysnode::DIRECT_WAIT_MAX`).
pub const OS_COMMIT_TIMEOUT: Duration = Duration::from_secs(15 * 60);

/// How the host session reaches the board.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    /// Connect to this endpoint (`tcp/<ip>:<port>`).
    Connect(String),
    /// Listen on this endpoint for boards that connect.
    Listen(String),
}

/// The mutual-TLS files in `dir`, named as the mesh CA writes them: `ca`
/// (the router's CA), `cert` and `key` (this client's, PEM, no extensions).
pub fn tls_from_dir(dir: &std::path::Path) -> Result<ClientTls, Error> {
    let file = |name: &str| -> Result<std::path::PathBuf, Error> {
        let p = dir.join(name);
        if p.is_file() {
            Ok(p)
        } else {
            Err(Error::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!(
                    "{}: no {name} file (ca, cert and key are needed)",
                    dir.display()
                ),
            )))
        }
    };
    Ok(ClientTls {
        ca: file("ca")?,
        cert: file("cert")?,
        key: file("key")?,
    })
}

/// The 6-byte address a signed control request names on an RT1050 board:
/// its Ethernet MAC, `02` and the node id's last five bytes
/// (`firmware-imxrt/src/enet/mac.rs`, `mac_from_uid`).
pub fn target(node: SenderId) -> [u8; 6] {
    let n = node.0;
    [0x02, n[3], n[4], n[5], n[6], n[7]]
}

/// Parses a node id: 16 hex digits.
pub fn parse_node(s: &str) -> Option<SenderId> {
    if s.len() != 16 {
        return None;
    }
    let mut id = [0u8; 8];
    for (i, b) in id.iter_mut().enumerate() {
        *b = u8::from_str_radix(s.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(SenderId(id))
}

/// One board over a Zenoh session.
pub struct ZenohLink {
    rt: tokio::runtime::Runtime,
    z: ZenohTransport,
    node: SenderId,
    /// The timeout of a query on an ordinary key ([`query_timeout`]).
    request: Duration,
}

impl ZenohLink {
    /// Opens the host session on `route` for the board `node`.
    /// `tls` presents the client certificate for mutual TLS (`tls/` routers).
    /// `timeout` is an explicit `--timeout`: the timeout of a query on an
    /// ordinary key instead of [`QUERY_TIMEOUT`].
    pub fn open(
        route: &Route,
        node: SenderId,
        tls: Option<ClientTls>,
        timeout: Option<Duration>,
    ) -> Result<Self, Error> {
        let request = timeout.unwrap_or(QUERY_TIMEOUT);
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .map_err(Error::Io)?;
        let mut session = match route {
            // A client: through a router (Zenoh 1.10 does not relay between
            // two peers of one router), and still fine to a node's listener.
            Route::Connect(e) => SessionConfig::new().client().connect(e.clone()),
            Route::Listen(e) => SessionConfig::new().listen(e.clone()),
        };
        if let Some(t) = tls {
            session = session.client_tls(t);
        }
        let config = session.build().map_err(zerr)?;
        let z = rt
            .block_on(ZenohTransport::open(config))
            .map_err(zerr)?
            .with_timeout(request);
        Ok(ZenohLink {
            rt,
            z,
            node,
            request,
        })
    }

    /// The board this link addresses.
    pub const fn node(&self) -> SenderId {
        self.node
    }

    /// Asks `sys/info` until the board answers (it may still be
    /// connecting) or `within` passes. No query outlasts `within`.
    pub fn wait_for_board(&mut self, within: Duration) -> Result<(), Error> {
        let key = middleware::loader::keys::INFO;
        let end = Instant::now() + within;
        // Bounded by `within`: each pass is a query or ends the wait.
        loop {
            let left = end.saturating_duration_since(Instant::now());
            let timeout = query_timeout(key, self.request)
                .min(left)
                .max(Duration::from_millis(1));
            match self.query(key, &[], timeout) {
                Ok(_) => return Ok(()),
                Err(Error::Timeout { .. }) if Instant::now() + BOARD_RETRY < end => {
                    std::thread::sleep(BOARD_RETRY);
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// One query on `key` to the board, answered within `timeout`.
    fn query(&mut self, key: Key<'_>, body: &[u8], timeout: Duration) -> Result<Vec<u8>, Error> {
        let opts = RequestOptions::DEFAULT
            .with_target(Target::Node(self.node))
            .with_timeout(timeout);
        let mut out = vec![0u8; 4096];
        let r = self
            .rt
            .block_on(self.z.request_with(key, body, &mut out, &opts));
        match r {
            Ok(reply) => Ok(reply.to_vec()),
            Err(ZenohError::Handler(status)) => Err(Error::Device {
                key: key.as_str().to_owned(),
                status,
            }),
            Err(ZenohError::NoReply) => Err(Error::Timeout {
                key: key.as_str().to_owned(),
                attempts: 1,
            }),
            Err(ZenohError::BufferTooSmall { .. }) => Err(Error::Device {
                key: key.as_str().to_owned(),
                status: HandlerError::BufferTooSmall,
            }),
            Err(e) => Err(zerr(e)),
        }
    }
}

fn zerr(e: ZenohError) -> Error {
    Error::Io(std::io::Error::other(format!("zenoh: {e:?}")))
}

impl Endpoint for ZenohLink {
    fn request(&mut self, key: Key<'_>, body: &[u8]) -> Result<Vec<u8>, Error> {
        let timeout = query_timeout(key, self.request);
        self.query(key, body, timeout)
    }

    fn take_events(&mut self) -> Vec<Event> {
        Vec::new()
    }

    fn next_event(&mut self, deadline: Instant) -> Result<Option<Event>, Error> {
        std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
        Ok(None)
    }

    fn chunk_size(&self) -> usize {
        middleware::loader::CHUNK_MAX
    }

    fn bulk_chunk_size(&self) -> usize {
        middleware::native::CHUNK_LEN
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_os_commit_waits_for_the_slot_to_be_hashed() {
        use super::{OS_COMMIT_TIMEOUT, QUERY_TIMEOUT, query_timeout};
        use middleware::os_ab::wire::keys as os;
        assert_eq!(query_timeout(os::COMMIT, QUERY_TIMEOUT), OS_COMMIT_TIMEOUT);
        let long = OS_COMMIT_TIMEOUT * 2;
        assert_eq!(
            query_timeout(os::COMMIT, long),
            long,
            "--timeout above it wins"
        );
    }

    use super::*;

    #[test]
    fn node_ids_and_rt_targets() {
        let n = parse_node("310441d265f82484").unwrap();
        assert_eq!(n.0, [0x31, 0x04, 0x41, 0xd2, 0x65, 0xf8, 0x24, 0x84]);
        assert_eq!(target(n), [0x02, 0xd2, 0x65, 0xf8, 0x24, 0x84]);
        for bad in [
            "",
            "310441d265f8248",
            "310441d265f824845",
            "zz0441d265f82484",
        ] {
            assert_eq!(parse_node(bad), None, "{bad}");
        }
    }

    #[test]
    fn tls_dir_needs_ca_cert_and_key() {
        let dir = std::env::temp_dir().join(format!("mwctl-tls-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for f in ["ca", "cert"] {
            std::fs::write(dir.join(f), b"x").unwrap();
        }
        assert!(tls_from_dir(&dir).is_err(), "no key");
        std::fs::write(dir.join("key"), b"x").unwrap();
        let t = tls_from_dir(&dir).unwrap();
        assert_eq!(t.ca, dir.join("ca"));
        assert_eq!(t.cert, dir.join("cert"));
        assert_eq!(t.key, dir.join("key"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ordinary_queries_wait_2_s_and_the_erasing_ones_8_s() {
        use middleware::fw_ota::keys as fw;
        use middleware::loader::keys;
        use middleware::os_ab::wire::keys as os;
        assert_eq!(QUERY_TIMEOUT, Duration::from_secs(2));
        assert_eq!(SLOW_QUERY_TIMEOUT, Duration::from_secs(8));
        let fast = [
            keys::INFO,
            keys::CHUNK,
            keys::STOP,
            keys::MANIFEST,
            keys::TRUST_INFO,
            fw::INFO,
            os::INFO,
        ];
        // After a sector erase or a payload load: within 2 s all the same.
        let settle = [keys::START, keys::BIND, fw::ABORT, fw::REBOOT];
        for key in fast.into_iter().chain(settle) {
            assert_eq!(
                query_timeout(key, QUERY_TIMEOUT),
                Duration::from_secs(2),
                "{}",
                key.as_str()
            );
        }
        // The serial link's erase class, and sys/fw/commit with it.
        let slow = [
            keys::BEGIN,
            keys::COMMIT,
            keys::TRUST_CLAIM,
            fw::BEGIN,
            fw::CONFIRM,
            fw::COMMIT,
        ];
        // A root update: everything but its info (and its commit, which
        // waits for the hash: an_os_commit_waits_for_the_slot_to_be_hashed).
        let root = [os::BEGIN, os::CHUNK, os::REBOOT, os::CONFIRM, os::ABORT];
        for key in slow.into_iter().chain(root) {
            assert_ne!(pace(key), Pace::Settle, "{}", key.as_str());
            assert_eq!(
                query_timeout(key, QUERY_TIMEOUT),
                Duration::from_secs(8),
                "{}",
                key.as_str()
            );
        }
        // A firmware chunk may erase a flash block first: one query covers it.
        assert_eq!(
            query_timeout(fw::CHUNK, QUERY_TIMEOUT),
            Duration::from_secs(8)
        );
    }

    #[test]
    fn an_explicit_timeout_sets_ordinary_queries_and_never_shortens_a_floor() {
        use middleware::fw_ota::keys as fw;
        use middleware::loader::keys;
        use middleware::os_ab::wire::keys as os;
        let short = Duration::from_millis(250);
        assert_eq!(query_timeout(keys::INFO, short), short);
        assert_eq!(query_timeout(fw::INFO, short), short);
        assert_eq!(query_timeout(keys::START, short), Duration::from_secs(1));
        assert_eq!(query_timeout(fw::ABORT, short), Duration::from_secs(1));
        for key in [keys::BEGIN, keys::COMMIT, fw::COMMIT, fw::CHUNK, os::CHUNK] {
            assert_eq!(
                query_timeout(key, short),
                Duration::from_secs(8),
                "{}",
                key.as_str()
            );
        }
        // Longer than a floor: it wins, as on the serial link.
        let long = Duration::from_secs(20);
        for key in [keys::INFO, keys::START, keys::BEGIN, fw::COMMIT, os::CHUNK] {
            assert_eq!(query_timeout(key, long), long, "{}", key.as_str());
        }
    }

    #[test]
    fn the_first_sys_info_waits_5_s_unless_a_longer_timeout_is_given() {
        assert_eq!(BOARD_WAIT, Duration::from_secs(5));
        assert_eq!(board_wait(None), Duration::from_secs(5));
        assert_eq!(
            board_wait(Some(Duration::from_millis(250))),
            Duration::from_secs(5)
        );
        assert_eq!(
            board_wait(Some(Duration::from_secs(12))),
            Duration::from_secs(12)
        );
    }
}
