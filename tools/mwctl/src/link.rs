//! Request/response and publications over a byte stream.
//!
//! [`Transport`] is the only I/O seam: write bytes, and read with a
//! timeout. The serial port implements it in the binary; the tests use an
//! in-memory fake device.
//!
//! [`Link`] mirrors the web page's `DeviceClient`:
//!
//! * The first write is a lone `0x00`, so the device drops any partial
//!   frame left on the line.
//! * Each *request* gets one correlation id (1..=255, wrapping), and every
//!   attempt at it carries that same id, as [`middleware::rpc::Call`] does
//!   over ESP-NOW ([`crate::air`]). A request that sees no response within
//!   its timeout is resent, up to `retries` more times; whichever attempt
//!   is answered first settles the request, and a second answer to it is
//!   stale and discarded. Error responses are never retried.
//!
//!   The id must not advance per attempt. A resend is for a request that
//!   may never have arrived — but it may equally have arrived, been acted
//!   on, and had only its *answer* delayed past the timeout. The device
//!   then refuses the resend, because refusing it is right: a signed
//!   `sys/loader/commit` is replay-protected by `min_version` and a
//!   `sys/payload/bind` by the binding version, so the second copy is
//!   `Denied`, and a second `commit` after the transfer completed is
//!   `InvalidRequest` — which this tool reports as "CRC-32 mismatch",
//!   diagnosing data corruption that did not happen. With one id per
//!   request the delayed answer is recognised as the answer it is, and the
//!   successful operation is reported as successful.
//! * Publications that arrive meanwhile are queued as [`Event`]s for the
//!   caller ([`Link::take_events`]).
//!
//! Incoming bytes go through the shared frame [`Splitter`]. A delimited run
//! that does not decode is not necessarily noise: a ROM boot banner printed
//! at 74880 baud (garbage at 115200) may carry no `0x00`, so it is glued to
//! the front of the next real frame. [`decode_run`] therefore retries the
//! run's suffixes and keeps the longest one that decodes (COBS + CRC-16), so
//! the frame after the garbage is still received. Only runs with no valid
//! suffix are reported as [`Event::Noise`].

use crate::error::Error;
use middleware::Key;
use middleware::loader::Command;
use middleware::serial::frame::{
    self, Frame, FrameError, MAX_RAW_FRAME, MAX_WIRE_FRAME, Split, Splitter,
};
use middleware::transport::HandlerError;
use std::io;
use std::time::{Duration, Instant};

/// A byte stream to the device.
pub trait Transport {
    /// Writes all of `bytes`.
    fn write_all(&mut self, bytes: &[u8]) -> io::Result<()>;
    /// Waits at most `timeout` for incoming bytes and copies them into
    /// `buf`. `Ok(0)` means nothing arrived in time.
    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize>;
}

/// A request/response path to one device: the serial [`Link`], or
/// [`crate::air::AirLink`] over ESP-NOW through a bridge. [`crate::device::Device`]
/// runs the protocol operations over either.
pub trait Endpoint {
    /// Sends a request and returns the response body.
    fn request(&mut self, key: Key<'_>, body: &[u8]) -> Result<Vec<u8>, Error>;

    /// Publications and noise received since the last call.
    fn take_events(&mut self) -> Vec<Event>;

    /// Waits until `deadline` for the next publication or noise run.
    fn next_event(&mut self, deadline: Instant) -> Result<Option<Event>, Error>;

    /// Largest `sys/loader/chunk` data this path carries in one request.
    fn chunk_size(&self) -> usize;

    /// Largest data run of a bulk transfer whose protocol takes more than
    /// a serial frame where the path does (`sys/native/chunk`): the
    /// loader's chunk unless the path says otherwise (Zenoh: 64 KiB).
    fn bulk_chunk_size(&self) -> usize {
        self.chunk_size()
    }

    /// Sends a loader/system command.
    fn command(&mut self, cmd: &Command<'_>) -> Result<Vec<u8>, Error> {
        let mut body = [0u8; 8 + middleware::loader::CHUNK_MAX];
        let n = cmd
            .encode_body(&mut body)
            .ok_or(Error::Frame(FrameError::TooLarge))?;
        let body = body.get(..n).ok_or(Error::Frame(FrameError::TooLarge))?;
        self.request(cmd.key(), body)
    }
}

impl<T: Transport> Endpoint for Link<T> {
    fn request(&mut self, key: Key<'_>, body: &[u8]) -> Result<Vec<u8>, Error> {
        Link::request(self, key, body)
    }

    fn take_events(&mut self) -> Vec<Event> {
        Link::take_events(self)
    }

    fn next_event(&mut self, deadline: Instant) -> Result<Option<Event>, Error> {
        Link::next_event(self, deadline)
    }

    fn chunk_size(&self) -> usize {
        middleware::loader::CHUNK_MAX
    }
}

/// Something the device sent that is not the response being waited for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// A publication (`sys/log`, `sys/payload/status`, payload topics).
    Publish {
        /// Topic.
        key: String,
        /// Published bytes.
        payload: Vec<u8>,
    },
    /// A delimited byte run that holds no valid frame (boot banner, line
    /// noise, console text).
    Noise(Vec<u8>),
}

/// An owned, decoded incoming frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Incoming {
    /// A response.
    Response {
        /// Correlation id.
        id: u8,
        /// Body or device status.
        result: Result<Vec<u8>, HandlerError>,
    },
    /// A publication.
    Publish {
        /// Topic.
        key: String,
        /// Payload.
        payload: Vec<u8>,
    },
    /// A request from the device (the protocol has none; ignored).
    Request,
}

impl Incoming {
    fn from_frame(f: &Frame<'_>) -> Self {
        match f {
            Frame::Response { id, result } => Incoming::Response {
                id: *id,
                result: result.map(<[u8]>::to_vec),
            },
            Frame::Publish { key, payload } => Incoming::Publish {
                key: key.as_str().to_owned(),
                payload: payload.to_vec(),
            },
            Frame::Request { .. } => Incoming::Request,
        }
    }
}

/// Decodes one delimited COBS run, resynchronising past leading garbage:
/// tries the whole run, then each shorter suffix, and returns the number of
/// garbage bytes skipped with the first frame that decodes.
pub fn decode_run(run: &[u8]) -> Option<(usize, Incoming)> {
    let mut buf = [0u8; MAX_RUN];
    // Bounded by the run length (at most MAX_WIRE_FRAME).
    for skip in 0..run.len() {
        let tail = run.get(skip..)?;
        let dst = buf.get_mut(..tail.len())?;
        dst.copy_from_slice(tail);
        if let Ok(f) = frame::decode_wire(dst) {
            return Some((skip, Incoming::from_frame(&f)));
        }
    }
    None
}

/// How long a device may work on a request before it answers. One
/// classification for every link: [`Timeouts::for_key`] gives each class
/// its serial and UDP floor, `zlink::query_timeout` its Zenoh one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pace {
    /// Answered from RAM at once: `sys/info`, a loader chunk, ...
    Plain,
    /// Answered after a short piece of work: a sector erase or a record
    /// write (`sys/fw/chunk`, `sys/fw/abort`, `sys/fw/reboot`,
    /// `sys/payload/bind`, a `sys/net/addr` set), loading the payload
    /// (`sys/payload/start`), or a query forwarded to another node
    /// (`sys/peer/...`).
    Settle,
    /// Answered after erasing or programming flash: `sys/loader/begin`,
    /// `sys/loader/commit`, `sys/trust/claim`, `sys/fw/begin` and
    /// `sys/fw/confirm`.
    Erase,
    /// `sys/fw/commit`: hashes the whole image and writes its first sector.
    Hash,
}

/// The [`Pace`] of a request on `key`.
pub fn pace(key: Key<'_>) -> Pace {
    use middleware::fw_ota::keys as fw;
    use middleware::loader::keys as loader;
    use middleware::native::keys as native;
    if key == fw::COMMIT {
        Pace::Hash
    } else if key == native::BEGIN
        || key == native::COMMIT
        || key == native::START
        || key == native::STOP
    {
        // A file created, an executable hashed before it runs, a process
        // given three seconds to end.
        Pace::Erase
    } else if key == loader::BEGIN
        || key == loader::COMMIT
        || key == loader::TRUST_CLAIM
        || key == fw::BEGIN
        || key == fw::CONFIRM
    {
        Pace::Erase
    } else if key == loader::START
        || key == loader::BIND
        || key == loader::NET_ADDR
        || key == fw::CHUNK
        || key == fw::ABORT
        || key == fw::REBOOT
        || key
            .as_str()
            .starts_with(middleware::loader::peers::PEER_PREFIX)
    {
        Pace::Settle
    } else {
        Pace::Plain
    }
}

/// Per-request timing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timeouts {
    /// Per-attempt response timeout (`--timeout`).
    pub request: Duration,
    /// Floor for [`Pace::Settle`] requests: a 4 KiB sector erase takes up
    /// to 400 ms, and a board forwarding `sys/peer/...` waits for the other
    /// node itself.
    pub settle: Duration,
    /// Floor for requests that erase or program flash before answering:
    /// `sys/loader/begin`, `sys/loader/commit` and `sys/trust/claim` (a
    /// signed commit and a claim save the trust record: on the RT1050 that
    /// erases a 256 KiB HyperFlash block, up to 4 s), `sys/fw/begin` and
    /// `sys/fw/confirm` (the bootrom's buy rewrites a sector);
    /// `sys/fw/commit`, which hashes the whole image and writes its first
    /// sector, waits three times as long.
    pub begin: Duration,
    /// Additional attempts after a timeout.
    pub retries: u32,
}

impl Default for Timeouts {
    fn default() -> Self {
        Timeouts {
            request: Duration::from_millis(300),
            settle: Duration::from_millis(1000),
            begin: Duration::from_millis(5000),
            retries: 1,
        }
    }
}

impl Timeouts {
    /// The per-attempt timeout for a request on `key`.
    pub fn for_key(&self, key: Key<'_>) -> Duration {
        match pace(key) {
            Pace::Plain => self.request,
            Pace::Settle => self.request.max(self.settle),
            Pace::Erase => self.request.max(self.begin),
            Pace::Hash => self.request.max(self.begin * 3),
        }
    }
}

const RX_CHUNK: usize = 256;

/// Longest delimited run kept for decoding: room for a boot banner glued to
/// the front of a maximal frame. Longer runs are discarded as noise.
pub const MAX_RUN: usize = 4 * MAX_WIRE_FRAME;

/// Host endpoint of the serial protocol.
pub struct Link<T> {
    io: T,
    splitter: Splitter<MAX_RUN>,
    rx: [u8; RX_CHUNK],
    rx_pos: usize,
    rx_len: usize,
    next_id: u8,
    synced: bool,
    events: Vec<Event>,
    timeouts: Timeouts,
}

impl<T: Transport> Link<T> {
    /// Wraps a transport.
    pub fn new(io: T, timeouts: Timeouts) -> Self {
        Link {
            io,
            splitter: Splitter::new(),
            rx: [0; RX_CHUNK],
            rx_pos: 0,
            rx_len: 0,
            next_id: 1,
            synced: false,
            events: Vec::new(),
            timeouts,
        }
    }

    /// The transport.
    pub fn transport(&self) -> &T {
        &self.io
    }

    /// The transport, mutably.
    pub fn transport_mut(&mut self) -> &mut T {
        &mut self.io
    }

    /// The timing in use.
    pub fn timeouts(&self) -> Timeouts {
        self.timeouts
    }

    /// Publications and noise received since the last call.
    pub fn take_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }

    fn write(&mut self, bytes: &[u8]) -> Result<(), Error> {
        if self.synced {
            self.io.write_all(bytes)?;
            return Ok(());
        }
        // The first write leads with the 0x00 resync byte, in the same write as
        // the frame. A lone 0x00 written at once followed by the frame makes the
        // micro:bit DAPLink VCOM glitch the nRF RX (UARTE framing errors that
        // drop the request): 46% of fresh opens replied, 100% with one write.
        // See design.md, "micro:bit v2 base firmware".
        self.synced = true;
        let mut wire = Vec::with_capacity(bytes.len() + 1);
        wire.push(0);
        wire.extend_from_slice(bytes);
        self.io.write_all(&wire)?;
        Ok(())
    }

    fn take_id(&mut self) -> u8 {
        let id = self.next_id;
        self.next_id = if id == u8::MAX { 1 } else { id + 1 };
        id
    }

    /// Waits until `deadline` for the next decodable frame. `None` on
    /// timeout. Undecodable runs are queued as [`Event::Noise`].
    pub fn poll(&mut self, deadline: Instant) -> Result<Option<Incoming>, Error> {
        loop {
            if self.rx_pos == self.rx_len {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Ok(None);
                }
                let n = self.io.read(&mut self.rx, left)?;
                if n == 0 {
                    return Ok(None);
                }
                self.rx_pos = 0;
                self.rx_len = n.min(RX_CHUNK);
            }
            // Bounded by the bytes already read.
            while self.rx_pos < self.rx_len {
                let byte = self.rx.get(self.rx_pos).copied().unwrap_or(0);
                self.rx_pos += 1;
                match self.splitter.push(byte) {
                    Split::Pending => {}
                    Split::Overflow => self.events.push(Event::Noise(Vec::new())),
                    Split::Frame(_) => {
                        let run = self.splitter.frame();
                        match decode_run(run) {
                            Some((skip, inc)) => {
                                if skip > 0 {
                                    let garbage = run.get(..skip).unwrap_or_default().to_vec();
                                    self.events.push(Event::Noise(garbage));
                                }
                                return Ok(Some(inc));
                            }
                            None => self.events.push(Event::Noise(run.to_vec())),
                        }
                    }
                }
            }
        }
    }

    /// Sends a request and returns the response body.
    pub fn request(&mut self, key: Key<'_>, body: &[u8]) -> Result<Vec<u8>, Error> {
        let timeout = self.timeouts.for_key(key);
        let attempts = 1 + self.timeouts.retries;
        let mut scratch = [0u8; MAX_RAW_FRAME];
        let mut wire = [0u8; MAX_WIRE_FRAME];
        // One id for the request, not one per attempt (module docs).
        let id = self.take_id();
        for _ in 0..attempts {
            let n = frame::encode(
                &Frame::Request {
                    id,
                    key,
                    payload: body,
                },
                &mut scratch,
                &mut wire,
            )
            .map_err(Error::Frame)?;
            let bytes = wire.get(..n).ok_or(Error::Frame(FrameError::TooLarge))?;
            self.write(bytes)?;
            let deadline = Instant::now() + timeout;
            // Each iteration consumes a frame or ends at the deadline.
            while let Some(inc) = self.poll(deadline)? {
                match inc {
                    Incoming::Response { id: got, result } if got == id => {
                        return result.map_err(|status| Error::Device {
                            key: key.as_str().to_owned(),
                            status,
                        });
                    }
                    // Stale: an answer to an earlier request, or a second
                    // answer to this one (a resend the device refused after
                    // the first copy was acted on).
                    Incoming::Response { .. } | Incoming::Request => {}
                    Incoming::Publish { key, payload } => {
                        self.events.push(Event::Publish { key, payload });
                    }
                }
            }
        }
        Err(Error::Timeout {
            key: key.as_str().to_owned(),
            attempts,
        })
    }

    /// Waits until `deadline` for the next [`Event`] (publication or noise).
    /// Responses are discarded: nothing is outstanding outside
    /// [`Link::request`].
    pub fn next_event(&mut self, deadline: Instant) -> Result<Option<Event>, Error> {
        loop {
            if !self.events.is_empty() {
                return Ok(Some(self.events.remove(0)));
            }
            match self.poll(deadline)? {
                None if self.events.is_empty() => return Ok(None),
                None => return Ok(Some(self.events.remove(0))),
                Some(Incoming::Publish { key, payload }) => {
                    self.events.push(Event::Publish { key, payload });
                }
                Some(_) => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use middleware::loader::keys;

    fn wire(f: &Frame<'_>) -> Vec<u8> {
        let mut scratch = [0u8; MAX_RAW_FRAME];
        let mut out = [0u8; MAX_WIRE_FRAME];
        let n = frame::encode(f, &mut scratch, &mut out).unwrap();
        out[..n].to_vec()
    }

    fn split_all(bytes: &[u8]) -> Vec<Option<(usize, Incoming)>> {
        let mut s: Splitter<MAX_RUN> = Splitter::new();
        let mut out = Vec::new();
        for &b in bytes {
            if let Split::Frame(_) = s.push(b) {
                out.push(decode_run(s.frame()));
            }
        }
        out
    }

    const LOG: Frame<'static> = Frame::Publish {
        key: keys::LOG,
        payload: b"boot",
    };

    #[test]
    fn garbage_without_delimiter_before_a_frame_is_skipped() {
        // A 74880-baud ROM banner read at 115200: arbitrary non-zero bytes
        // glued to the front of the first real frame.
        let mut stream: Vec<u8> = (0..300u32)
            .map(|i| ((i * 151 + 3) % 255 + 1) as u8)
            .collect();
        stream.extend(wire(&LOG));
        let got = split_all(&stream);
        assert_eq!(got.len(), 1);
        let (skip, inc) = got[0].clone().unwrap();
        assert_eq!(skip, 300);
        assert_eq!(
            inc,
            Incoming::Publish {
                key: "sys/log".into(),
                payload: b"boot".to_vec()
            }
        );
    }

    #[test]
    fn garbage_with_delimiters_is_noise_and_frames_still_decode() {
        let mut stream = b"ets Jan  8 2013,rst cause:2, boot mode:(3,6)\r\n\0\0garbage\0".to_vec();
        stream.extend(wire(&LOG));
        let got = split_all(&stream);
        assert_eq!(got.len(), 3);
        assert!(got[0].is_none() && got[1].is_none());
        assert_eq!(got[2].as_ref().map(|g| g.0), Some(0));
    }

    #[test]
    fn timeouts_extend_the_requests_that_erase() {
        let t = Timeouts::default();
        assert_eq!(t.for_key(keys::BEGIN), Duration::from_millis(5000));
        assert_eq!(t.for_key(keys::CHUNK), Duration::from_millis(300));
        // A signed commit and a claim save the trust record (an RT1050
        // HyperFlash block erase, up to 4 s).
        assert_eq!(t.for_key(keys::COMMIT), Duration::from_millis(5000));
        assert_eq!(t.for_key(keys::TRUST_CLAIM), Duration::from_millis(5000));
        assert_eq!(t.for_key(keys::INFO), Duration::from_millis(300));
        // A native payload: its transfer's ends and its lifecycle wait, a
        // chunk (512 bytes appended to a file) and info do not.
        {
            use middleware::native::keys as native;
            for key in [native::BEGIN, native::COMMIT, native::START, native::STOP] {
                assert_eq!(
                    t.for_key(key),
                    Duration::from_millis(5000),
                    "{}",
                    key.as_str()
                );
            }
            assert_eq!(t.for_key(native::CHUNK), Duration::from_millis(300));
            assert_eq!(t.for_key(native::INFO), Duration::from_millis(300));
        }
        let slow = Timeouts {
            request: Duration::from_secs(9),
            ..t
        };
        assert_eq!(slow.for_key(keys::BEGIN), Duration::from_secs(9));
        use middleware::fw_ota::keys as fw;
        assert_eq!(t.for_key(fw::BEGIN), Duration::from_millis(5000));
        assert_eq!(t.for_key(fw::CONFIRM), Duration::from_millis(5000));
        assert_eq!(t.for_key(fw::COMMIT), Duration::from_millis(15000));
        assert_eq!(t.for_key(fw::CHUNK), Duration::from_millis(1000));
    }

    #[test]
    fn the_default_request_timeout_is_300_ms_and_the_floors_stay() {
        use middleware::fw_ota::keys as fw;
        let t = Timeouts::default();
        assert_eq!(t.request, Duration::from_millis(300));
        assert_eq!(t.request, crate::cli::DEFAULT_TIMEOUT);
        assert_eq!(
            (t.settle, t.begin),
            (Duration::from_secs(1), Duration::from_secs(5))
        );
        // Answered from RAM: the plain timeout.
        for key in [
            keys::INFO,
            keys::CHUNK,
            keys::STOP,
            keys::PEERS,
            keys::BINDING,
            fw::INFO,
        ] {
            assert_eq!(pace(key), Pace::Plain, "{}", key.as_str());
            assert_eq!(
                t.for_key(key),
                Duration::from_millis(300),
                "{}",
                key.as_str()
            );
        }
        // A sector erase, a payload load or a forwarded query first: these
        // keep the 1000 ms the default used to give them.
        let peer =
            middleware::loader::peers::peer_key(middleware::SenderId([7; 8]), "manifest").unwrap();
        let peer = Key::new(&peer).unwrap();
        for key in [
            keys::START,
            keys::BIND,
            keys::NET_ADDR,
            fw::CHUNK,
            fw::ABORT,
            fw::REBOOT,
            peer,
        ] {
            assert_eq!(pace(key), Pace::Settle, "{}", key.as_str());
            assert_eq!(t.for_key(key), Duration::from_secs(1), "{}", key.as_str());
        }
        for key in [
            keys::BEGIN,
            keys::COMMIT,
            keys::TRUST_CLAIM,
            fw::BEGIN,
            fw::CONFIRM,
        ] {
            assert_eq!(pace(key), Pace::Erase, "{}", key.as_str());
            assert_eq!(t.for_key(key), Duration::from_secs(5), "{}", key.as_str());
        }
        assert_eq!(pace(fw::COMMIT), Pace::Hash);
        // A floor is a floor: a longer --timeout wins, a shorter one does
        // not shorten it.
        let long = Timeouts {
            request: Duration::from_secs(20),
            ..t
        };
        let short = Timeouts {
            request: Duration::from_millis(50),
            ..t
        };
        for key in [keys::INFO, keys::START, keys::BEGIN, fw::COMMIT] {
            assert_eq!(
                long.for_key(key),
                Duration::from_secs(20),
                "{}",
                key.as_str()
            );
        }
        assert_eq!(short.for_key(keys::INFO), Duration::from_millis(50));
        assert_eq!(short.for_key(keys::START), Duration::from_secs(1));
        assert_eq!(short.for_key(keys::BEGIN), Duration::from_secs(5));
        assert_eq!(short.for_key(fw::COMMIT), Duration::from_secs(15));
    }
}
