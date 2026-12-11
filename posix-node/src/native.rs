//! Native payloads (design.md, "Native payloads (Linux)"): one signed
//! executable the node stores, verifies and runs as a supervised child
//! process, beside its WASM payload.
//!
//! The protocol is `middleware::native` (`sys/native/*`). This module is
//! the shell: the store in the state directory, the trust gate, the
//! process and its link.
//!
//! * **Store.** `<state>/native/` holds two slots (`exe-a`, `exe-b`), the
//!   transfer under way (`incoming`), the record (`record`: the active
//!   slot, the version floor, the cert that released the image and whether
//!   it should run) and the payload's own directory (`data/`). An
//!   executable is megabytes, not the 252 KiB of the two-slot WASM store,
//!   so it lives in files, not in the flash model. A commit renames the
//!   transfer over the inactive slot and then replaces the record, each
//!   synced: a power cut leaves the old executable or the new one.
//! * **Trust.** Native code is not confined, so there is no trust on first
//!   use: an unclaimed node answers `info` and refuses the rest on every
//!   link. A commit needs the pinned key's release cert of kind `native`
//!   for this node's chip, with the image's length and SHA-256 and a
//!   version above the floor. Before every start (at boot, on a request,
//!   after the payload ended by itself) the stored file is hashed again
//!   and its cert checked against the key pinned *now*: an executable
//!   changed on disk, or left over from before a re-key, does not run.
//!   Over the network `start` and `stop` are signed control requests with
//!   their own replay counter, kept in the record.
//! * **Process.** The child runs in `data/` with a cleared environment
//!   (`MW_NODE_ID`, `MW_PAYLOAD_DATA`, `MW_PAYLOAD_VERSION`, `PATH` and the
//!   variables the operator named in `MW_POSIX_NODE_NATIVE_ENV`), in its
//!   own process group. A child that ends by itself is started again
//!   after a doubling wait (1 s to 60 s). A stop closes its link, sends
//!   the group SIGTERM and, after [`NativeConfig::stop_grace`], SIGKILL.
//! * **Link.** The child's stdin and stdout carry the serial protocol's
//!   frames (`middleware::serial::frame`), so the payload side is a
//!   `SerialLink` or the `mw-native-payload` crate. What the child
//!   publishes goes out as a payload's publications do (never on `sys/` or
//!   `drv/` keys); a request on a key that is not `sys/` and that no WASM
//!   payload serves is forwarded to it and its answer awaited for
//!   [`NativeConfig::request_timeout`]; publications from the node's links
//!   are forwarded to it. Its stderr lines go to `sys/log`. Every queue is
//!   bounded.

use std::ffi::OsString;
use std::io::{self, BufRead, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command as Process, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TryRecvError, sync_channel};
use std::time::{Duration, Instant};

use middleware::loader::release::{COMMIT_BODY_MAX, CertKind, SignedCert, verify_cert};
use middleware::loader::trust::{ControlCounter, ControlOp, SignedControl, TrustState, Version};
use middleware::native::{Command, NativeInfo, StateCode};
use middleware::os_ab::bootstate::crc32;
use middleware::serial::frame::{
    Frame, MAX_RAW_FRAME, MAX_WIRE_FRAME, Split, Splitter, decode_wire, encode,
};
use middleware::transport::HandlerError;
use middleware::{Key, SenderId};
use sha2::{Digest, Sha256};

use crate::device::Out;

/// The subdirectory of the node's state native payloads live in.
pub const SUBDIR: &str = "native";
/// Default of `MW_POSIX_NODE_NATIVE_MAX_BYTES`.
pub const DEFAULT_CAPACITY: u32 = 64 * 1024 * 1024;
/// Smallest capacity that can be configured.
pub const MIN_CAPACITY: u32 = 64 * 1024;
/// Largest capacity that can be configured.
pub const MAX_CAPACITY: u32 = 1024 * 1024 * 1024;
/// The record's file name.
pub const RECORD_FILE: &str = "record";
/// The record's magic.
pub const RECORD_MAGIC: &[u8; 4] = b"MWNP";
/// The record's format byte.
pub const RECORD_FORMAT: u8 = 1;
/// Bytes of the record file.
pub const RECORD_LEN: usize = 8 + 4 + 4 + 4 + 8 + 32 + COMMIT_BODY_MAX + 4;
/// How long a transfer must have been still before a network `begin` for
/// another image may replace it.
pub const TRANSFER_IDLE: Duration = Duration::from_secs(60);
/// The first wait before a payload that ended is started again, and the
/// longest.
pub const RESTART_WAIT: (Duration, Duration) = (Duration::from_secs(1), Duration::from_secs(60));
/// How often the controller looks at a running child (its publications,
/// its exit).
pub const POLL: Duration = Duration::from_millis(20);
/// Frames queued towards the child before the newest is dropped.
pub const TO_CHILD: usize = 64;
/// Frames and lines queued from the child before its reader waits.
pub const FROM_CHILD: usize = 256;
/// The longest stderr line logged.
pub const LOG_LINE_MAX: usize = 200;

/// Native payloads' settings (`MW_POSIX_NODE_NATIVE*`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeConfig {
    /// The largest executable taken.
    pub capacity: u32,
    /// The variables handed to the payload beside its own.
    pub env: Vec<(OsString, OsString)>,
    /// How long a stopped payload has to end before it is killed.
    pub stop_grace: Duration,
    /// How long a forwarded request waits for the payload's answer.
    pub request_timeout: Duration,
    /// The waits before a payload that ended is started again.
    pub restart_wait: (Duration, Duration),
}

impl Default for NativeConfig {
    fn default() -> Self {
        NativeConfig {
            capacity: DEFAULT_CAPACITY,
            env: Vec::new(),
            // Inside a host's wait for the answer (mwctl: 5 s on a serial port).
            stop_grace: Duration::from_secs(3),
            request_timeout: Duration::from_secs(2),
            restart_wait: RESTART_WAIT,
        }
    }
}

/// The variables a native payload is handed beside the node's own three:
/// `PATH` and each of `names` (`MW_POSIX_NODE_NATIVE_ENV`), as far as the
/// node's environment (`var`) has them.
pub fn passed_env(
    names: &[String],
    var: impl Fn(&str) -> Option<OsString>,
) -> Vec<(OsString, OsString)> {
    std::iter::once("PATH")
        .chain(names.iter().map(String::as_str))
        .filter_map(|name| Some((OsString::from(name), var(name)?)))
        .collect()
}

/// What the node keeps about its native payload, beside the slots.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    /// The slot that holds the installed executable (0 or 1).
    pub active: Option<u8>,
    /// Whether it should run (started and not stopped since).
    pub run: bool,
    /// A new executable's version must exceed this.
    pub floor: u32,
    /// The installed executable's version.
    pub version: u32,
    /// Its length.
    pub len: u32,
    /// The last signed control counter accepted over the network.
    pub control: u64,
    /// Its SHA-256.
    pub sha256: [u8; 32],
    /// The `[cert][signature]` it was committed with.
    pub cert: Vec<u8>,
}

impl Default for Record {
    fn default() -> Self {
        Record {
            active: None,
            run: false,
            floor: 0,
            version: 0,
            len: 0,
            control: 0,
            sha256: [0; 32],
            cert: Vec::new(),
        }
    }
}

impl Record {
    pub fn encode(&self) -> Option<[u8; RECORD_LEN]> {
        let cert_len = u8::try_from(self.cert.len()).ok()?;
        if self.cert.len() > COMMIT_BODY_MAX {
            return None;
        }
        let mut b = [0u8; RECORD_LEN];
        b[0..4].copy_from_slice(RECORD_MAGIC);
        b[4] = RECORD_FORMAT;
        b[5] = self.active.unwrap_or(0xff);
        b[6] = u8::from(self.run);
        b[7] = cert_len;
        b[8..12].copy_from_slice(&self.floor.to_le_bytes());
        b[12..16].copy_from_slice(&self.version.to_le_bytes());
        b[16..20].copy_from_slice(&self.len.to_le_bytes());
        b[20..28].copy_from_slice(&self.control.to_le_bytes());
        b[28..60].copy_from_slice(&self.sha256);
        b[60..60 + self.cert.len()].copy_from_slice(&self.cert);
        let crc = crc32(&b[..RECORD_LEN - 4]);
        b[RECORD_LEN - 4..].copy_from_slice(&crc.to_le_bytes());
        Some(b)
    }

    pub fn decode(b: &[u8]) -> Result<Record, &'static str> {
        if b.len() != RECORD_LEN {
            return Err("length");
        }
        if &b[0..4] != RECORD_MAGIC || b[4] != RECORD_FORMAT {
            return Err("magic or format");
        }
        let crc = u32::from_le_bytes([
            b[RECORD_LEN - 4],
            b[RECORD_LEN - 3],
            b[RECORD_LEN - 2],
            b[RECORD_LEN - 1],
        ]);
        if crc32(&b[..RECORD_LEN - 4]) != crc {
            return Err("bad CRC");
        }
        let u = |at: usize| u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
        let active = match b[5] {
            0xff => None,
            s @ 0..=1 => Some(s),
            _ => return Err("slot"),
        };
        let cert_len = usize::from(b[7]);
        if cert_len > COMMIT_BODY_MAX || b[6] > 1 {
            return Err("cert length or run flag");
        }
        let mut control = [0u8; 8];
        control.copy_from_slice(&b[20..28]);
        let mut sha256 = [0u8; 32];
        sha256.copy_from_slice(&b[28..60]);
        Ok(Record {
            active,
            run: b[6] == 1,
            floor: u(8),
            version: u(12),
            len: u(16),
            control: u64::from_le_bytes(control),
            sha256,
            cert: b[60..60 + cert_len].to_vec(),
        })
    }
}

/// One transfer in flight: the file it is written to and what was declared.
struct Transfer {
    len: u32,
    version: Version,
    sha256: [u8; 32],
    received: u32,
    last_chunk: u32,
    file: std::fs::File,
    hash: Sha256,
    moved: Instant,
}

/// What the child's readers hand over.
enum FromChild {
    Publish {
        key: String,
        body: Vec<u8>,
    },
    Response {
        id: u8,
        result: Result<Vec<u8>, HandlerError>,
    },
    Log(String),
}

/// A running child and its link.
struct Running {
    child: Child,
    to_child: SyncSender<Vec<u8>>,
    from_child: Receiver<FromChild>,
    started: Instant,
}

/// The node's native payload: store, gate, process and link (module docs).
pub struct NativeHost {
    dir: PathBuf,
    config: NativeConfig,
    chip: &'static str,
    node: SenderId,
    target: [u8; 6],
    record: Record,
    transfer: Option<Transfer>,
    running: Option<Running>,
    /// When to start it again after it ended by itself.
    restart: Option<Instant>,
    /// The wait before the last such start (the next one doubles it).
    last_wait: Option<Duration>,
    restarts: u32,
    /// Installed but refused at the last start.
    refused: bool,
    next_id: u8,
    logs: Vec<String>,
    outs: Vec<Out>,
    dropped: u32,
}

impl std::fmt::Debug for NativeHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NativeHost")
            .field("dir", &self.dir)
            .field("record", &self.record)
            .field("running", &self.running.is_some())
            .finish_non_exhaustive()
    }
}

fn slot_name(slot: u8) -> &'static str {
    if slot == 0 { "exe-a" } else { "exe-b" }
}

fn invalid(e: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, e.to_string())
}

/// Replaces `path` with `bytes`, durably: a temporary file, synced, renamed
/// over it, and the directory synced.
fn replace_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = path.with_extension("tmp");
    let mut f = std::fs::File::create(&tmp)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    std::fs::rename(&tmp, path)?;
    sync_dir(path.parent().unwrap_or(Path::new(".")))
}

fn sync_dir(dir: &Path) -> io::Result<()> {
    std::fs::File::open(dir)?.sync_all()
}

/// The SHA-256 and length of the file at `path`.
fn digest_file(path: &Path) -> io::Result<([u8; 32], u64)> {
    let mut f = std::fs::File::open(path)?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut len = 0u64;
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            return Ok((h.finalize().into(), len));
        }
        h.update(&buf[..n]);
        len += n as u64;
    }
}

/// The wait before the next start, the last having been `last` and the
/// payload having run for `ran`: doubled up to the longest, back to the
/// first after a run of the longest wait or more.
pub fn restart_backoff(
    last: Option<Duration>,
    ran: Duration,
    (first, most): (Duration, Duration),
) -> Duration {
    match last {
        Some(d) if ran < most => (d * 2).min(most),
        _ => first,
    }
}

/// Cuts `line` to [`LOG_LINE_MAX`] bytes on a character boundary.
fn cut(line: &str) -> &str {
    let mut end = line.len().min(LOG_LINE_MAX);
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    &line[..end]
}

/// Reads frames from the child's stdout until it closes.
fn read_frames(mut from: impl Read, to: SyncSender<FromChild>) {
    let mut splitter: Box<Splitter<MAX_WIRE_FRAME>> = Box::new(Splitter::new());
    let mut buf = [0u8; 4096];
    loop {
        let n = match from.read(&mut buf) {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        for &byte in &buf[..n] {
            if !matches!(splitter.push(byte), Split::Frame(_)) {
                continue;
            }
            let msg = match decode_wire(splitter.frame()) {
                Ok(Frame::Publish { key, payload }) => FromChild::Publish {
                    key: key.as_str().to_owned(),
                    body: payload.to_vec(),
                },
                Ok(Frame::Response { id, result }) => FromChild::Response {
                    id,
                    result: result.map(<[u8]>::to_vec),
                },
                // The node asks; the payload does not (and noise is skipped).
                Ok(Frame::Request { .. }) | Err(_) => continue,
            };
            if to.send(msg).is_err() {
                return;
            }
        }
    }
}

/// Reads the child's stderr as lines until it closes.
fn read_lines(from: impl Read, to: SyncSender<FromChild>) {
    let mut reader = io::BufReader::new(from);
    let mut line = Vec::new();
    loop {
        line.clear();
        // A line longer than 4 KiB is read (and logged) in pieces.
        let mut limited = (&mut reader).take(4096);
        match limited.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        let text = String::from_utf8_lossy(&line);
        let text = text.trim_end_matches(['\n', '\r']);
        if text.is_empty() {
            continue;
        }
        if to.send(FromChild::Log(cut(text).to_owned())).is_err() {
            return;
        }
    }
}

/// Writes queued frames to the child's stdin; ends (closing it) when the
/// queue's sender is dropped or a write fails.
fn write_frames(mut to: impl Write, from: Receiver<Vec<u8>>) {
    while let Ok(bytes) = from.recv() {
        if to.write_all(&bytes).and_then(|()| to.flush()).is_err() {
            return;
        }
    }
}

/// One frame, encoded for the wire.
fn wire(frame: &Frame<'_>) -> Option<Vec<u8>> {
    let mut scratch = [0u8; MAX_RAW_FRAME];
    let mut out = vec![0u8; MAX_WIRE_FRAME];
    let n = encode(frame, &mut scratch, &mut out).ok()?;
    out.truncate(n);
    Some(out)
}

impl NativeHost {
    /// Opens the store under `state` (created if missing) for node `node`
    /// reporting `chip`. An unreadable record is an error: the node then
    /// serves no native payload rather than forget its floor.
    pub fn open(
        state: &Path,
        config: NativeConfig,
        chip: &'static str,
        node: SenderId,
    ) -> io::Result<Self> {
        let dir = state.join(SUBDIR);
        std::fs::create_dir_all(dir.join("data"))?;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
        let record_path = dir.join(RECORD_FILE);
        let record = match std::fs::read(&record_path) {
            Ok(b) => Record::decode(&b)
                .map_err(|e| invalid(format!("{}: {e}", record_path.display())))?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Record::default(),
            Err(e) => return Err(e),
        };
        // A transfer does not outlive the node: the host begins again.
        let _ = std::fs::remove_file(dir.join("incoming"));
        Ok(NativeHost {
            dir,
            config,
            chip,
            node,
            target: crate::os::control_target(node),
            record,
            transfer: None,
            running: None,
            restart: None,
            last_wait: None,
            restarts: 0,
            refused: false,
            next_id: 0,
            logs: Vec::new(),
            outs: Vec::new(),
            dropped: 0,
        })
    }

    /// The record (for the node's log and tests).
    pub fn record(&self) -> &Record {
        &self.record
    }

    /// Whether the child runs.
    pub fn running(&self) -> bool {
        self.running.is_some()
    }

    /// Lines for `sys/log` since the last call.
    pub fn take_logs(&mut self) -> Vec<String> {
        std::mem::take(&mut self.logs)
    }

    /// What the payload published since the last call.
    pub fn take_outs(&mut self) -> Vec<Out> {
        std::mem::take(&mut self.outs)
    }

    /// Frames towards the payload that were dropped because its queue was
    /// full, and publications of its own on keys it may not use.
    pub fn dropped(&self) -> u32 {
        self.dropped
    }

    /// How long until the controller should call [`NativeHost::poll`]
    /// again: [`POLL`] while a child runs, the time to the next start
    /// while one is due, `None` otherwise.
    pub fn wake_in(&self) -> Option<Duration> {
        if self.running.is_some() {
            return Some(POLL);
        }
        self.restart
            .map(|at| at.saturating_duration_since(Instant::now()))
    }

    fn log(&mut self, line: impl Into<String>) {
        self.logs.push(format!("native: {}", line.into()));
    }

    fn save_record(&mut self) -> Result<(), HandlerError> {
        let bytes = self.record.encode().ok_or(HandlerError::Internal)?;
        replace_file(&self.dir.join(RECORD_FILE), &bytes).map_err(|e| {
            self.logs.push(format!("native: record not saved: {e}"));
            HandlerError::Internal
        })
    }

    /// The state `sys/native/info` reports.
    pub fn state(&self) -> StateCode {
        if self.running.is_some() {
            StateCode::Running
        } else if self.record.active.is_none() {
            StateCode::Empty
        } else if self.restart.is_some() {
            StateCode::Restarting
        } else if self.refused {
            StateCode::Refused
        } else {
            StateCode::Stopped
        }
    }

    /// `sys/native/info`.
    pub fn info(&self) -> NativeInfo {
        let installed = self.record.active.is_some();
        NativeInfo {
            state: self.state(),
            receiving: self.transfer.is_some(),
            version: if installed { self.record.version } else { 0 },
            floor: self.record.floor,
            len: if installed { self.record.len } else { 0 },
            capacity: self.config.capacity,
            restarts: self.restarts,
        }
    }

    /// Answers one `sys/native/*` request. `trust` is the node's root of
    /// trust (`None` when its record could not be read); `network` is
    /// whether the request came from off the board rather than over the
    /// local serial port.
    pub fn handle(
        &mut self,
        key: Key<'_>,
        body: &[u8],
        trust: Option<&TrustState>,
        network: bool,
        out: &mut [u8],
    ) -> Result<usize, HandlerError> {
        let command = Command::parse(key, body)?.ok_or(HandlerError::NotFound)?;
        if command == Command::Info {
            return self.info().encode(out).ok_or(HandlerError::BufferTooSmall);
        }
        // Everything else installs or runs native code: only for the key
        // the node pinned, on every link.
        let trust = trust.ok_or(HandlerError::Unavailable)?;
        if !matches!(trust, TrustState::Claimed { .. }) {
            self.log(format!(
                "{} refused: the node is unclaimed, and native code never runs unsigned (claim it first)",
                key.as_str()
            ));
            return Err(HandlerError::Denied);
        }
        match command {
            Command::Info => Ok(()),
            Command::Begin {
                len,
                version,
                sha256,
            } => self.begin(len, version, sha256, network),
            Command::Chunk { offset, data } => self.chunk(offset, data),
            Command::Commit { cert } => self.commit(cert, trust),
            Command::Start { control } => {
                self.gate(ControlOp::NativeStart, control, trust, network)?;
                self.start(trust)
            }
            Command::Stop { control } => {
                self.gate(ControlOp::NativeStop, control, trust, network)?;
                self.stop()
            }
        }
        .map(|()| 0)
    }

    /// A control request (start, stop). Over the network it must be signed
    /// by the pinned key for this node, with a counter above the last one
    /// accepted (saved before the action). Over the local serial port it
    /// needs no signature: physical access, on a node already claimed.
    fn gate(
        &mut self,
        op: ControlOp,
        control: Option<SignedControl>,
        trust: &TrustState,
        network: bool,
    ) -> Result<(), HandlerError> {
        if !network {
            return Ok(());
        }
        let Some(auth) = control else {
            self.log("a start or stop over the network must be signed by the pinned key");
            return Err(HandlerError::Denied);
        };
        let next =
            trust.accept_control(ControlCounter(self.record.control), op, &self.target, &auth)?;
        self.record.control = next.0;
        self.save_record()
    }

    fn begin(
        &mut self,
        len: u32,
        version: Version,
        sha256: [u8; 32],
        network: bool,
    ) -> Result<(), HandlerError> {
        if let Some(t) = &self.transfer {
            if t.len == len && t.version == version && t.sha256 == sha256 && t.received == 0 {
                return Ok(()); // a resent begin
            }
            if network && t.moved.elapsed() < TRANSFER_IDLE {
                return Err(HandlerError::Unavailable); // another transfer is under way
            }
        }
        if version.0 <= self.record.floor {
            return Err(HandlerError::Denied);
        }
        if len == 0 {
            return Err(HandlerError::InvalidRequest);
        }
        if len > self.config.capacity {
            return Err(HandlerError::BufferTooSmall);
        }
        self.transfer = None;
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o700)
            .open(self.dir.join("incoming"))
            .map_err(|_| HandlerError::Internal)?;
        self.transfer = Some(Transfer {
            len,
            version,
            sha256,
            received: 0,
            last_chunk: 0,
            file,
            hash: Sha256::new(),
            moved: Instant::now(),
        });
        Ok(())
    }

    fn chunk(&mut self, offset: u32, data: &[u8]) -> Result<(), HandlerError> {
        let Some(t) = self.transfer.as_mut() else {
            return Err(HandlerError::Unavailable); // no begin
        };
        let len = u32::try_from(data.len()).map_err(|_| HandlerError::InvalidRequest)?;
        // The chunk just taken, sent again (its reply was lost).
        if offset.checked_add(len) == Some(t.received) && len == t.last_chunk {
            return Ok(());
        }
        if offset != t.received || len > t.len - t.received {
            return Err(HandlerError::InvalidRequest);
        }
        t.file.write_all(data).map_err(|_| HandlerError::Internal)?;
        t.hash.update(data);
        t.received += len;
        t.last_chunk = len;
        t.moved = Instant::now();
        Ok(())
    }

    /// Whether `signed` is the pinned key's native release of exactly this
    /// image for this node's chip.
    fn cert_is_for(
        &self,
        signed: &SignedCert<'_>,
        trust: &TrustState,
        len: u32,
        version: u32,
        sha256: &[u8; 32],
    ) -> bool {
        let TrustState::Claimed { key, .. } = trust else {
            return false;
        };
        let c = &signed.cert;
        c.kind == CertKind::Native
            && c.target == self.chip
            && c.len == len
            && c.sha256 == *sha256
            && c.version.0 == version
            && verify_cert(key, signed)
    }

    fn commit(
        &mut self,
        cert: Option<SignedCert<'_>>,
        trust: &TrustState,
    ) -> Result<(), HandlerError> {
        let Some(t) = self.transfer.as_ref() else {
            // The commit just taken, sent again (its reply was lost).
            let mut again = [0u8; COMMIT_BODY_MAX];
            let resent = cert.and_then(|sc| sc.encode(&mut again)).is_some_and(|n| {
                self.record.active.is_some() && again[..n] == self.record.cert[..]
            });
            return if resent {
                Ok(())
            } else {
                Err(HandlerError::Unavailable)
            };
        };
        if t.received != t.len {
            return Err(HandlerError::InvalidRequest); // not every byte arrived
        }
        let (len, version, sha256) = (t.len, t.version.0, t.sha256);
        let signed = cert.ok_or(HandlerError::Denied);
        let allowed = signed.and_then(|sc| {
            let ok =
                version > self.record.floor && self.cert_is_for(&sc, trust, len, version, &sha256);
            ok.then_some(sc).ok_or(HandlerError::Denied)
        });
        let sc = match allowed {
            Ok(sc) => sc,
            Err(e) => {
                self.log(format!(
                    "commit denied (needs the pinned key's native release for {} and a version above {})",
                    self.chip, self.record.floor
                ));
                return Err(e);
            }
        };
        let mut cert_bytes = vec![0u8; COMMIT_BODY_MAX];
        let n = sc.encode(&mut cert_bytes).ok_or(HandlerError::Internal)?;
        cert_bytes.truncate(n);
        // The bytes received are the ones the cert names.
        let Some(t) = self.transfer.take() else {
            return Err(HandlerError::Unavailable);
        };
        let digest: [u8; 32] = t.hash.finalize().into();
        if digest != sha256 {
            self.log("commit refused: the bytes received do not have the declared SHA-256");
            return Err(HandlerError::InvalidRequest);
        }
        t.file.sync_all().map_err(|_| HandlerError::Internal)?;
        drop(t.file);
        // The new executable replaces the one that runs.
        self.end_child("replaced by a new image");
        self.forget_restart();
        let slot = match self.record.active {
            Some(0) => 1,
            _ => 0,
        };
        let installed = std::fs::rename(self.dir.join("incoming"), self.dir.join(slot_name(slot)))
            .and_then(|()| sync_dir(&self.dir));
        if let Err(e) = installed {
            self.log(format!("commit failed: {e}"));
            return Err(HandlerError::Internal);
        }
        self.record = Record {
            active: Some(slot),
            run: false,
            floor: version,
            version,
            len,
            control: self.record.control,
            sha256,
            cert: cert_bytes,
        };
        self.refused = false;
        self.save_record()?;
        self.log(format!(
            "installed version {version} ({len} bytes) in slot {}",
            if slot == 0 { "a" } else { "b" }
        ));
        Ok(())
    }

    /// The installed executable's path, once the node may run it: claimed,
    /// the stored cert the pinned key's release of it, and the file on
    /// disk the bytes that cert names.
    fn verified(&self, trust: Option<&TrustState>) -> Result<PathBuf, String> {
        let slot = self.record.active.ok_or("nothing installed")?;
        let trust = trust.ok_or("the trust record is unreadable")?;
        if !matches!(trust, TrustState::Claimed { .. }) {
            return Err("the node is unclaimed".into());
        }
        let signed =
            SignedCert::decode(&self.record.cert).ok_or("the stored cert is unreadable")?;
        let r = &self.record;
        if !self.cert_is_for(&signed, trust, r.len, r.version, &r.sha256) {
            return Err("the stored cert is not the pinned key's release of this image".into());
        }
        let path = self.dir.join(slot_name(slot));
        let (digest, len) = digest_file(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        if len != u64::from(r.len) || digest != r.sha256 {
            return Err("the stored executable is not the image its cert names".into());
        }
        Ok(path)
    }

    fn spawn(&mut self, path: &Path) -> io::Result<Running> {
        let data = self.dir.join("data");
        let mut cmd = Process::new(path);
        cmd.env_clear()
            .envs(self.config.env.iter().map(|(k, v)| (k, v)))
            .env("MW_NODE_ID", crate::node_id::hex(self.node))
            .env("MW_PAYLOAD_DATA", &data)
            .env("MW_PAYLOAD_VERSION", self.record.version.to_string())
            .current_dir(&data)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);
        // A file just written may still be open for writing in a child
        // another thread forked a moment ago (ETXTBSY): try again shortly.
        let mut tries = 0;
        let mut child = loop {
            match cmd.spawn() {
                Err(e) if e.kind() == io::ErrorKind::ExecutableFileBusy && tries < 20 => {
                    tries += 1;
                    std::thread::sleep(Duration::from_millis(10));
                }
                other => break other?,
            }
        };
        let (to_child, queue) = sync_channel::<Vec<u8>>(TO_CHILD);
        let (from_tx, from_child) = sync_channel::<FromChild>(FROM_CHILD);
        let pipes = (child.stdin.take(), child.stdout.take(), child.stderr.take());
        let (Some(stdin), Some(stdout), Some(stderr)) = pipes else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::other("the child has no pipes"));
        };
        let lines = from_tx.clone();
        let threads = [
            std::thread::Builder::new()
                .name("mw-native-in".into())
                .spawn(move || write_frames(stdin, queue)),
            std::thread::Builder::new()
                .name("mw-native-out".into())
                .spawn(move || read_frames(stdout, from_tx)),
            std::thread::Builder::new()
                .name("mw-native-err".into())
                .spawn(move || read_lines(stderr, lines)),
        ];
        if let Some(e) = threads.into_iter().find_map(Result::err) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(e);
        }
        Ok(Running {
            child,
            to_child,
            from_child,
            started: Instant::now(),
        })
    }

    /// Verifies and runs the installed executable. `Ok` when it runs
    /// (already, too).
    fn launch(&mut self, trust: Option<&TrustState>) -> Result<(), HandlerError> {
        if self.running.is_some() {
            return Ok(());
        }
        let path = match self.verified(trust) {
            Ok(p) => p,
            Err(why) => {
                self.refused = self.record.active.is_some();
                self.log(format!("not started: {why}"));
                return Err(if self.record.active.is_some() {
                    HandlerError::Denied
                } else {
                    HandlerError::Unavailable
                });
            }
        };
        self.refused = false;
        match self.spawn(&path) {
            Ok(r) => {
                self.log(format!(
                    "started version {} (pid {})",
                    self.record.version,
                    r.child.id()
                ));
                self.running = Some(r);
                Ok(())
            }
            Err(e) => {
                self.log(format!("not started: {}: {e}", path.display()));
                Err(HandlerError::Internal)
            }
        }
    }

    /// An explicit start, stop or install: no start is pending and the
    /// next backoff begins at the first wait.
    fn forget_restart(&mut self) {
        self.restart = None;
        self.last_wait = None;
    }

    fn start(&mut self, trust: &TrustState) -> Result<(), HandlerError> {
        self.forget_restart();
        self.launch(Some(trust))?;
        if !self.record.run {
            self.record.run = true;
            self.save_record()?;
        }
        Ok(())
    }

    fn stop(&mut self) -> Result<(), HandlerError> {
        self.forget_restart();
        self.end_child("stopped");
        if self.record.run {
            self.record.run = false;
            self.save_record()?;
        }
        Ok(())
    }

    /// At the node's start: runs the installed payload if it was running
    /// when the node stopped.
    pub fn boot(&mut self, trust: Option<&TrustState>) {
        match self.record.active {
            None => self.log("none installed"),
            Some(_) => self.log(format!(
                "version {} installed ({} bytes), {}",
                self.record.version,
                self.record.len,
                if self.record.run { "to run" } else { "stopped" }
            )),
        }
        if self.record.active.is_some() && self.record.run {
            let _ = self.launch(trust);
        }
    }

    /// Ends the child, if one runs: its link closed and its group sent
    /// SIGTERM, then SIGKILL after the grace. What it still published or
    /// logged is kept.
    fn end_child(&mut self, why: &str) {
        let Some(Running {
            mut child,
            to_child,
            from_child,
            ..
        }) = self.running.take()
        else {
            return;
        };
        drop(to_child); // the writer ends and closes the child's stdin
        let group = nix::unistd::Pid::from_raw(i32::try_from(child.id()).unwrap_or(i32::MAX));
        let _ = nix::sys::signal::killpg(group, nix::sys::signal::Signal::SIGTERM);
        let deadline = Instant::now() + self.config.stop_grace;
        let mut status = None;
        while status.is_none() && Instant::now() < deadline {
            status = child.try_wait().ok().flatten();
            if status.is_none() {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        // Whatever of the group is left (the child itself, or what it started).
        let _ = nix::sys::signal::killpg(group, nix::sys::signal::Signal::SIGKILL);
        let killed = status.is_none();
        let _ = child.wait();
        self.absorb(&from_child, None);
        self.log(if killed {
            format!("{why}: killed after {:?}", self.config.stop_grace)
        } else {
            why.to_owned()
        });
    }

    /// Takes what the child sent: publications to the outbox, stderr lines
    /// to the log. With `want`, stops at the response with that id and
    /// returns it.
    fn absorb(
        &mut self,
        from: &Receiver<FromChild>,
        want: Option<(u8, Instant)>,
    ) -> Option<Result<Vec<u8>, HandlerError>> {
        loop {
            let msg = match want {
                None => match from.try_recv() {
                    Ok(m) => m,
                    Err(TryRecvError::Empty | TryRecvError::Disconnected) => return None,
                },
                Some((_, deadline)) => {
                    match from.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                        Ok(m) => m,
                        Err(RecvTimeoutError::Timeout) => {
                            return Some(Err(HandlerError::DeadlineExceeded));
                        }
                        Err(RecvTimeoutError::Disconnected) => {
                            return Some(Err(HandlerError::Unavailable));
                        }
                    }
                }
            };
            match msg {
                FromChild::Publish { key, body } => {
                    // A payload's keys only: never the node's own, never a driver's.
                    if key.starts_with("sys/") || key.starts_with("drv/") {
                        self.dropped = self.dropped.saturating_add(1);
                    } else {
                        self.outs.push(Out { key, payload: body });
                    }
                }
                FromChild::Log(line) => self.logs.push(format!("native: | {line}")),
                FromChild::Response { id, result } => {
                    if want.is_some_and(|(w, _)| w == id) {
                        return Some(result);
                    }
                }
            }
        }
    }

    /// Looks at the child: takes what it sent, notices that it ended and
    /// starts it again when that is due. `trust` is the node's root of
    /// trust now (a start verifies against it).
    pub fn poll(&mut self, trust: Option<&TrustState>) {
        if let Some(mut r) = self.running.take() {
            self.absorb(&r.from_child, None);
            match r.child.try_wait() {
                Ok(None) => self.running = Some(r),
                ended => {
                    let ran = r.started.elapsed();
                    // What it started may still run: the group goes with it.
                    let group =
                        nix::unistd::Pid::from_raw(i32::try_from(r.child.id()).unwrap_or(i32::MAX));
                    let _ = nix::sys::signal::killpg(group, nix::sys::signal::Signal::SIGKILL);
                    // Its last lines, once its pipes have drained.
                    std::thread::sleep(Duration::from_millis(5));
                    self.absorb(&r.from_child, None);
                    let wait = restart_backoff(self.last_wait, ran, self.config.restart_wait);
                    let what = match ended {
                        Ok(Some(s)) => s.to_string(),
                        _ => "unknown status".to_owned(),
                    };
                    self.log(format!(
                        "ended by itself ({what}) after {:.1} s; again in {wait:?}",
                        ran.as_secs_f64()
                    ));
                    self.restart = Some(Instant::now() + wait);
                    self.last_wait = Some(wait);
                }
            }
            return;
        }
        let Some(at) = self.restart else {
            return;
        };
        if Instant::now() < at {
            return;
        }
        self.restart = None;
        self.restarts = self.restarts.saturating_add(1);
        // A start that is refused (the executable changed on disk, the node
        // re-keyed) is not tried again: `start` asks for it explicitly.
        let _ = self.launch(trust);
    }

    /// Forwards a request to the payload and waits for its answer:
    /// `Unavailable` when none runs or its queue is full,
    /// `DeadlineExceeded` when it does not answer in time.
    pub fn request(&mut self, key: Key<'_>, body: &[u8]) -> Result<Vec<u8>, HandlerError> {
        let Some(r) = self.running.take() else {
            return Err(HandlerError::Unavailable);
        };
        self.next_id = self.next_id.wrapping_add(1);
        let id = self.next_id;
        let frame = Frame::Request {
            id,
            key,
            payload: body,
        };
        let sent = wire(&frame)
            .ok_or(HandlerError::BufferTooSmall)
            .and_then(|w| {
                r.to_child
                    .try_send(w)
                    .map_err(|_| HandlerError::Unavailable)
            });
        let answer = match sent {
            Ok(()) => {
                let deadline = Instant::now() + self.config.request_timeout;
                self.absorb(&r.from_child, Some((id, deadline)))
                    .unwrap_or(Err(HandlerError::Unavailable))
            }
            Err(e) => Err(e),
        };
        self.running = Some(r);
        answer
    }

    /// Forwards a publication from one of the node's links to the payload
    /// (dropped, and counted, when its queue is full).
    pub fn deliver(&mut self, key: Key<'_>, body: &[u8]) {
        let Some(r) = self.running.as_ref() else {
            return;
        };
        let frame = Frame::Publish { key, payload: body };
        let sent = wire(&frame).is_some_and(|w| r.to_child.try_send(w).is_ok());
        if !sent {
            self.dropped = self.dropped.saturating_add(1);
        }
    }

    /// Stops the child at the node's end. Whether it should run is kept,
    /// so the next start of the node runs it again.
    pub fn shutdown(&mut self) {
        self.forget_restart();
        self.end_child("stopped (node shutting down)");
    }
}

impl Drop for NativeHost {
    fn drop(&mut self) {
        // A node that ends without a shutdown leaves no child behind.
        if self.running.is_some() {
            self.shutdown();
        }
    }
}

#[cfg(test)]
mod tests;
