//! The plant's end of the serial loop: a ~100-line publisher/subscriber
//! over the host PTY, speaking the base firmware's frame protocol
//! (`middleware::serial::frame`).
//!
//! This fills the one gap `mwctl` leaves: `mwctl` can send *requests*
//! over a serial port but has no way to *publish* on a key, and the HIL
//! loop is pure pub/sub — `robot/goal` and `robot/pose` go down as
//! `Frame::Publish`, and the payload's `robot/wheels` publications come
//! back the same way (the posix-node broadcasts payload publications to
//! every serial link).
//!
//! The PTY is raw (`socat ... pty,raw,echo=0`), so a plain `File` carries
//! the bytes. A reader thread timestamps chunks as they arrive and hands
//! them over an `mpsc` channel, which gives the main loop `recv_timeout`
//! as its single wait primitive (deadline polling with no async runtime).
//! The thread exits when the PTY closes (the rig kills `socat` on drop).

use middleware::Key;
use middleware::serial::frame::{self, Frame, MAX_WIRE_FRAME, Split, Splitter};
use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::mpsc;
use std::time::Instant;

use crate::HilError;
use crate::link::{PlantTransport, WheelsMsg};

/// The plant's serial link (module docs).
pub struct PlantLink {
    tx: File,
    rx: mpsc::Receiver<(Instant, Vec<u8>)>,
    splitter: Splitter<MAX_WIRE_FRAME>,
    /// The key the payload publishes wheels on, as bound. Not a constant:
    /// the binding record decides it (`crate::binding`), and a link that
    /// filtered on a key the binding does not use would silently see no
    /// traffic.
    wheels_key: String,
    /// Wheels frames that arrived with a wrong length (diagnostic).
    malformed_wheels: u32,
    /// Chunks after the reader thread saw the PTY close.
    closed: bool,
}

impl PlantLink {
    /// Opens the host PTY end and starts the reader thread, watching for
    /// `wheels_key`.
    ///
    /// # Errors
    ///
    /// [`HilError::Io`] when the PTY cannot be opened.
    pub fn open(pty: &Path, wheels_key: &str) -> Result<Self, HilError> {
        let tx = File::options()
            .read(true)
            .write(true)
            .open(pty)
            .map_err(|e| HilError::Io(pty.to_path_buf(), e))?;
        Self::start(tx, pty, wheels_key)
    }

    /// Opens a **real** serial port (a USB cable to a board) for the plant
    /// loop: raw, 8N1, at `baud`.
    ///
    /// A `socat` PTY is born raw; a tty is not, and an FTDI adapter goes
    /// back to its power-on line settings when its last descriptor closes.
    /// So the order here matters: the port is opened first and **kept
    /// open**, `stty` sets the line through that open device, and only then
    /// does the reader thread start — at the right baud from its first
    /// byte. `O_NOCTTY` keeps the port from becoming this process's
    /// controlling terminal (a line hang-up would otherwise signal us).
    ///
    /// `stty` is a subprocess rather than a termios call because termios
    /// needs `unsafe` or a new dependency, and this crate takes neither for
    /// one line of setup.
    ///
    /// Call this only when no `mwctl` is using the port: two readers on one
    /// tty each get part of the bytes.
    ///
    /// # Errors
    ///
    /// [`HilError::Io`] when the port cannot be opened,
    /// [`HilError::Spawn`] when `stty` cannot be run, [`HilError::Deploy`]
    /// when it refuses the settings.
    pub fn open_tty(port: &Path, baud: u32, wheels_key: &str) -> Result<Self, HilError> {
        use std::os::unix::fs::OpenOptionsExt as _;
        let tx = File::options()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOCTTY)
            .open(port)
            .map_err(|e| HilError::Io(port.to_path_buf(), e))?;
        let args = stty_args(port, baud);
        let out = std::process::Command::new("stty")
            .args(&args)
            .output()
            .map_err(|e| HilError::Spawn("stty", e.to_string()))?;
        if !out.status.success() {
            return Err(HilError::Deploy(format!(
                "stty {} failed ({}): {}",
                args.join(" "),
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        Self::start(tx, port, wheels_key)
    }

    /// Starts the reader thread on an open link.
    fn start(tx: File, pty: &Path, wheels_key: &str) -> Result<Self, HilError> {
        let mut reader = tx
            .try_clone()
            .map_err(|e| HilError::Io(pty.to_path_buf(), e))?;
        let (chunk_tx, rx) = mpsc::channel();
        // The thread ends when the PTY closes (socat killed) or the
        // receiver is dropped; either way it holds only its File clone.
        std::thread::Builder::new()
            .name("aluda-hil-plant-rx".into())
            .spawn(move || {
                let mut buf = [0u8; 2048];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) | Err(_) => return,
                        Ok(n) => {
                            let chunk = buf.get(..n).unwrap_or_default().to_vec();
                            if chunk_tx.send((Instant::now(), chunk)).is_err() {
                                return;
                            }
                        }
                    }
                }
            })
            .map_err(|e| HilError::Io(pty.to_path_buf(), e))?;
        Ok(PlantLink {
            tx,
            rx,
            splitter: Splitter::new(),
            wheels_key: wheels_key.to_owned(),
            malformed_wheels: 0,
            closed: false,
        })
    }

    /// Feeds one timestamped chunk through the splitter.
    fn feed(&mut self, at: Instant, chunk: &[u8], got: &mut Vec<WheelsMsg>) {
        for &byte in chunk {
            if let Split::Frame(_) = self.splitter.push(byte)
                && let Ok(Frame::Publish { key, payload }) =
                    frame::decode_wire(self.splitter.frame())
                && key.as_str() == self.wheels_key
            {
                if payload.len() == 16 {
                    let f = |i: usize| {
                        let mut b = [0u8; 8];
                        b.copy_from_slice(payload.get(i..i + 8).unwrap_or(&[0u8; 8]));
                        f64::from_le_bytes(b)
                    };
                    got.push(WheelsMsg {
                        at,
                        wheels: [f(0), f(8)],
                    });
                } else {
                    self.malformed_wheels = self.malformed_wheels.saturating_add(1);
                }
            }
        }
    }
}

impl PlantTransport for PlantLink {
    /// Publishes little-endian `f64`s on `key` as one `Frame::Publish`.
    ///
    /// # Errors
    ///
    /// [`HilError::Deploy`] for a key the middleware key syntax refuses,
    /// [`HilError::Frame`] on an encoding error, [`HilError::LinkIo`] on a
    /// write failure.
    fn publish_f64s(&mut self, key: &str, values: &[f64]) -> Result<(), HilError> {
        let key = Key::new(key).map_err(|e| HilError::Deploy(format!("key {key:?}: {e:?}")))?;
        let payload: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
        let mut scratch = [0u8; MAX_WIRE_FRAME];
        let mut out = [0u8; MAX_WIRE_FRAME];
        let n = frame::encode(
            &Frame::Publish {
                key,
                payload: &payload,
            },
            &mut scratch,
            &mut out,
        )
        .map_err(HilError::Frame)?;
        let wire = out.get(..n).unwrap_or_default();
        self.tx.write_all(wire).map_err(HilError::LinkIo)?;
        self.tx.flush().map_err(HilError::LinkIo)
    }

    /// Collects every wheels publication that arrives before `deadline`,
    /// sleeping on the channel in between (other keys — `sys/log`, status —
    /// are discarded). Returns at the deadline.
    ///
    /// # Errors
    ///
    /// [`HilError::LinkClosed`] once the PTY has closed *and* the channel
    /// drained (the loop must not silently free-run without a device).
    fn wheels_until(&mut self, deadline: Instant) -> Result<Vec<WheelsMsg>, HilError> {
        let mut got = Vec::new();
        loop {
            let now = Instant::now();
            let Some(left) = deadline
                .checked_duration_since(now)
                .filter(|d| !d.is_zero())
            else {
                return Ok(got);
            };
            match self.rx.recv_timeout(left) {
                Ok((at, chunk)) => self.feed(at, &chunk, &mut got),
                Err(mpsc::RecvTimeoutError::Timeout) => return Ok(got),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    if self.closed {
                        return Err(HilError::LinkClosed);
                    }
                    self.closed = true;
                }
            }
        }
    }

    fn malformed_wheels(&self) -> u32 {
        self.malformed_wheels
    }
}

/// The `stty` arguments that make `port` a raw 8N1 line at `baud`:
/// no echo, no line discipline, no modem-control wait (`clocal`).
#[must_use]
pub fn stty_args(port: &Path, baud: u32) -> Vec<String> {
    vec![
        "-F".to_owned(),
        port.display().to_string(),
        baud.to_string(),
        "raw".to_owned(),
        "-echo".to_owned(),
        "clocal".to_owned(),
    ]
}
