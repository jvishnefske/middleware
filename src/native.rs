//! Native payloads (design.md, "Native payloads (Linux)"): `sys/native/*`,
//! the transfer and lifecycle of one signed executable that a Linux node
//! runs as a supervised child process beside its WASM payload.
//!
//! A WASM payload is confined by the interpreter, so an unclaimed board
//! takes one unsigned. A native executable is not confined at all: it runs
//! with the node's own rights. So nothing under `sys/native/` but `info`
//! is answered by an unclaimed node, on any link, and a commit is always
//! the pinned key's release cert ([`CertKind::Native`]) for the node's own
//! chip: there is no unsigned native payload.
//!
//! The layout follows `sys/os/*` ([`crate::os_ab::wire`]): `begin`, `chunk`,
//! `commit` with a `[cert][signature]`, then `start` and `stop` as control
//! requests. All integers are little-endian.
//!
//! | key                 | request body                              | response body |
//! |---------------------|-------------------------------------------|---------------|
//! | `sys/native/info`   | empty                                     | [`NativeInfo`] (24 bytes) |
//! | `sys/native/begin`  | `[len u32][version u32][sha256 32]`       | empty |
//! | `sys/native/chunk`  | `[offset u32][1..=CHUNK_LEN bytes]`       | empty |
//! | `sys/native/commit` | `[cert][signature 64]`                    | empty |
//! | `sys/native/start`  | empty, or a [`SignedControl`] (72 bytes)  | empty |
//! | `sys/native/stop`   | empty, or a [`SignedControl`]             | empty |
//!
//! Chunks arrive in order: a chunk's `offset` is the number of bytes
//! received so far (a chunk that lies wholly before it was already taken
//! and is acknowledged). A chunk carries what the link carries: 512 bytes
//! in a serial frame, up to [`CHUNK_LEN`] over Zenoh.
//!
//! `start` and `stop` are control requests: on a node reached over the
//! network they must be signed by the pinned key
//! ([`ControlOp::NativeStart`], [`ControlOp::NativeStop`], a counter above
//! the last accepted). Over the local serial port the node is in reach and
//! takes them unsigned, as it takes `sys/payload/start`.
//!
//! [`Command::parse`] never panics on hostile input; [`Command::encode_body`]
//! is its inverse, used by hosts.
//!
//! [`CertKind::Native`]: crate::loader::release::CertKind::Native
//! [`ControlOp::NativeStart`]: crate::loader::trust::ControlOp::NativeStart
//! [`ControlOp::NativeStop`]: crate::loader::trust::ControlOp::NativeStop

use crate::key::Key;
use crate::loader::release::SignedCert;
use crate::loader::trust::{SignedControl, Version};
use crate::transport::HandlerError;

/// Longest chunk of `sys/native/chunk`: a 64 KiB data run (a Zenoh link).
pub const CHUNK_LEN: usize = 64 * 1024;
/// `sys/native/begin`'s body.
pub const BEGIN_LEN: usize = 4 + 4 + 32;
/// `sys/native/info`'s body.
pub const INFO_LEN: usize = 24;
/// The key prefix.
pub const PREFIX: &str = "sys/native/";

/// The keys this module serves.
pub mod keys {
    use crate::key::Key;

    pub const INFO: Key<'static> = Key::from_static("sys/native/info");
    pub const BEGIN: Key<'static> = Key::from_static("sys/native/begin");
    pub const CHUNK: Key<'static> = Key::from_static("sys/native/chunk");
    pub const COMMIT: Key<'static> = Key::from_static("sys/native/commit");
    pub const START: Key<'static> = Key::from_static("sys/native/start");
    pub const STOP: Key<'static> = Key::from_static("sys/native/stop");
    /// Every key, in code order.
    pub const ALL: [Key<'static>; 6] = [INFO, BEGIN, CHUNK, COMMIT, START, STOP];
}

/// Where the native payload is, as `sys/native/info` reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum StateCode {
    /// Nothing installed.
    Empty = 0,
    /// Installed and not running.
    Stopped = 1,
    /// Running.
    Running = 2,
    /// It ended by itself and waits to be started again (backoff).
    Restarting = 3,
    /// Installed, but it may not run: the node is unclaimed, or the stored
    /// executable or its cert no longer verifies against the pinned key.
    Refused = 4,
}

impl StateCode {
    pub const fn from_byte(b: u8) -> Option<Self> {
        match b {
            0 => Some(StateCode::Empty),
            1 => Some(StateCode::Stopped),
            2 => Some(StateCode::Running),
            3 => Some(StateCode::Restarting),
            4 => Some(StateCode::Refused),
            _ => None,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            StateCode::Empty => "empty",
            StateCode::Stopped => "stopped",
            StateCode::Running => "running",
            StateCode::Restarting => "restarting",
            StateCode::Refused => "refused",
        }
    }
}

/// The `sys/native/info` response.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeInfo {
    pub state: StateCode,
    /// Whether a transfer is under way (a `begin` without its `commit`).
    pub receiving: bool,
    /// The installed executable's version (0 when none).
    pub version: u32,
    /// The anti-rollback floor: a new executable's version must exceed it.
    pub floor: u32,
    /// The installed executable's length (0 when none).
    pub len: u32,
    /// The largest executable the node takes.
    pub capacity: u32,
    /// How often the node started it again after it ended by itself.
    pub restarts: u32,
}

impl NativeInfo {
    pub fn encode(&self, out: &mut [u8]) -> Option<usize> {
        let out = out.get_mut(..INFO_LEN)?;
        out[0] = self.state as u8;
        out[1] = u8::from(self.receiving);
        out[2] = 0;
        out[3] = 0;
        out[4..8].copy_from_slice(&self.version.to_le_bytes());
        out[8..12].copy_from_slice(&self.floor.to_le_bytes());
        out[12..16].copy_from_slice(&self.len.to_le_bytes());
        out[16..20].copy_from_slice(&self.capacity.to_le_bytes());
        out[20..24].copy_from_slice(&self.restarts.to_le_bytes());
        Some(INFO_LEN)
    }

    pub fn decode(b: &[u8]) -> Option<Self> {
        if b.len() != INFO_LEN || b[1] > 1 || b[2] != 0 || b[3] != 0 {
            return None;
        }
        Some(NativeInfo {
            state: StateCode::from_byte(b[0])?,
            receiving: b[1] == 1,
            version: u32_at(b, 4)?,
            floor: u32_at(b, 8)?,
            len: u32_at(b, 12)?,
            capacity: u32_at(b, 16)?,
            restarts: u32_at(b, 20)?,
        })
    }
}

/// A request, decoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command<'a> {
    Info,
    Begin {
        len: u32,
        version: Version,
        sha256: [u8; 32],
    },
    Chunk {
        offset: u32,
        data: &'a [u8],
    },
    /// `None` when the body is empty: no node accepts that, but the node
    /// says `Denied`, not `InvalidRequest`.
    Commit {
        cert: Option<SignedCert<'a>>,
    },
    /// `control` is the signed form, `None` when the body is empty.
    Start {
        control: Option<SignedControl>,
    },
    Stop {
        control: Option<SignedControl>,
    },
}

impl<'a> Command<'a> {
    /// Parses a request. `Ok(None)` when `key` is not under `sys/native/`;
    /// an unknown `sys/native/` key is `NotFound`, a bad body
    /// `InvalidRequest`.
    pub fn parse(key: Key<'_>, body: &'a [u8]) -> Result<Option<Self>, HandlerError> {
        let bad = HandlerError::InvalidRequest;
        let Some(op) = key.as_str().strip_prefix(PREFIX) else {
            return Ok(None);
        };
        match op {
            "info" if body.is_empty() => Ok(Some(Command::Info)),
            "info" => Err(bad),
            "start" => Ok(Some(Command::Start {
                control: SignedControl::parse_body(body)?,
            })),
            "stop" => Ok(Some(Command::Stop {
                control: SignedControl::parse_body(body)?,
            })),
            "begin" => {
                if body.len() != BEGIN_LEN {
                    return Err(bad);
                }
                let len = u32_at(body, 0).ok_or(bad)?;
                let version = Version(u32_at(body, 4).ok_or(bad)?);
                let sha256 = body
                    .get(8..40)
                    .and_then(|s| <[u8; 32]>::try_from(s).ok())
                    .ok_or(bad)?;
                Ok(Some(Command::Begin {
                    len,
                    version,
                    sha256,
                }))
            }
            "chunk" => {
                let offset = u32_at(body, 0).ok_or(bad)?;
                let data = body.get(4..).ok_or(bad)?;
                if data.is_empty() || data.len() > CHUNK_LEN {
                    return Err(bad);
                }
                Ok(Some(Command::Chunk { offset, data }))
            }
            "commit" if body.is_empty() => Ok(Some(Command::Commit { cert: None })),
            "commit" => {
                let c = SignedCert::decode(body).ok_or(bad)?;
                Ok(Some(Command::Commit { cert: Some(c) }))
            }
            _ => Err(HandlerError::NotFound),
        }
    }

    /// The key this command is sent on.
    pub const fn key(&self) -> Key<'static> {
        match self {
            Command::Info => keys::INFO,
            Command::Begin { .. } => keys::BEGIN,
            Command::Chunk { .. } => keys::CHUNK,
            Command::Commit { .. } => keys::COMMIT,
            Command::Start { .. } => keys::START,
            Command::Stop { .. } => keys::STOP,
        }
    }

    /// Writes the body into `out`; the length, or `None` if it does not fit.
    pub fn encode_body(&self, out: &mut [u8]) -> Option<usize> {
        match *self {
            Command::Begin {
                len,
                version,
                sha256,
            } => {
                let out = out.get_mut(..BEGIN_LEN)?;
                out[0..4].copy_from_slice(&len.to_le_bytes());
                out[4..8].copy_from_slice(&version.0.to_le_bytes());
                out[8..40].copy_from_slice(&sha256);
                Some(BEGIN_LEN)
            }
            Command::Chunk { offset, data } => {
                let n = 4 + data.len();
                let out = out.get_mut(..n)?;
                out[..4].copy_from_slice(&offset.to_le_bytes());
                out[4..].copy_from_slice(data);
                Some(n)
            }
            Command::Commit { cert: Some(c) } => c.encode(out),
            Command::Start { control } | Command::Stop { control } => match control {
                None => Some(0),
                Some(c) => {
                    let b = c.encode();
                    out.get_mut(..b.len())?.copy_from_slice(&b);
                    Some(b.len())
                }
            },
            Command::Commit { cert: None } | Command::Info => Some(0),
        }
    }
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::loader::release::{CertKind, SoftwareCert};
    use crate::loader::trust::{ControlCounter, ControlOp, Signature};

    fn cert() -> SignedCert<'static> {
        SignedCert {
            cert: SoftwareCert {
                kind: CertKind::Native,
                target: "linux-x86_64",
                channel: "push",
                version: Version(7),
                len: 1234,
                sha256: [3; 32],
            },
            signature: Signature([9; 64]),
        }
    }

    fn control() -> SignedControl {
        SignedControl {
            counter: ControlCounter(5),
            signature: Signature([4; 64]),
        }
    }

    #[test]
    fn np1_every_command_round_trips_on_its_key() {
        let data = [7u8; 600];
        let commands = [
            Command::Info,
            Command::Begin {
                len: 99,
                version: Version(3),
                sha256: [1; 32],
            },
            Command::Chunk {
                offset: 512,
                data: &data,
            },
            Command::Commit { cert: None },
            Command::Commit { cert: Some(cert()) },
            Command::Start { control: None },
            Command::Start {
                control: Some(control()),
            },
            Command::Stop { control: None },
            Command::Stop {
                control: Some(control()),
            },
        ];
        for c in commands {
            let mut body = [0u8; 1024];
            let n = c.encode_body(&mut body).expect("fits");
            assert!(c.key().as_str().starts_with(PREFIX));
            assert_eq!(Command::parse(c.key(), &body[..n]), Ok(Some(c)), "{c:?}");
            // A buffer one byte short never panics.
            if n > 0 {
                assert_eq!(c.encode_body(&mut body[..n - 1]), None, "{c:?}");
            }
        }
        assert_eq!(keys::ALL.len(), 6);
    }

    #[test]
    fn np1_malformed_bodies_and_unknown_keys_are_refused() {
        let bad = Err(HandlerError::InvalidRequest);
        assert_eq!(Command::parse(keys::INFO, &[1]), bad);
        assert_eq!(Command::parse(keys::BEGIN, &[0; BEGIN_LEN - 1]), bad);
        assert_eq!(Command::parse(keys::BEGIN, &[0; BEGIN_LEN + 1]), bad);
        assert_eq!(Command::parse(keys::CHUNK, &[0; 3]), bad);
        assert_eq!(Command::parse(keys::CHUNK, &[0; 4]), bad, "no data");
        let long = vec![0u8; 4 + CHUNK_LEN + 1];
        assert_eq!(Command::parse(keys::CHUNK, &long), bad);
        assert!(Command::parse(keys::CHUNK, &long[..4 + CHUNK_LEN]).is_ok());
        assert_eq!(Command::parse(keys::COMMIT, &[1, 2, 3]), bad);
        assert_eq!(Command::parse(keys::START, &[0; 5]), bad);
        assert_eq!(Command::parse(keys::STOP, &[0; 5]), bad);
        assert_eq!(
            Command::parse(Key::from_static("sys/native/remove"), &[]),
            Err(HandlerError::NotFound)
        );
        assert_eq!(
            Command::parse(Key::from_static("sys/os/info"), &[]),
            Ok(None)
        );
    }

    #[test]
    fn np1_info_round_trips_and_names_every_state() {
        let states = [
            StateCode::Empty,
            StateCode::Stopped,
            StateCode::Running,
            StateCode::Restarting,
            StateCode::Refused,
        ];
        let mut names = std::collections::BTreeSet::new();
        for (i, state) in states.into_iter().enumerate() {
            assert_eq!(StateCode::from_byte(i as u8), Some(state));
            names.insert(state.name());
            let info = NativeInfo {
                state,
                receiving: i % 2 == 0,
                version: 0x0102_0304,
                floor: 9,
                len: 20_000_000,
                capacity: 64 << 20,
                restarts: 3,
            };
            let mut b = [0u8; INFO_LEN];
            assert_eq!(info.encode(&mut b), Some(INFO_LEN));
            assert_eq!(NativeInfo::decode(&b), Some(info));
            assert_eq!(info.encode(&mut b[..INFO_LEN - 1]), None);
        }
        assert_eq!(names.len(), states.len());
        assert_eq!(StateCode::from_byte(5), None);
        let mut b = [0u8; INFO_LEN];
        assert_eq!(NativeInfo::decode(&b[..INFO_LEN - 1]), None);
        b[0] = 9;
        assert_eq!(NativeInfo::decode(&b), None, "unknown state");
        b[0] = 0;
        b[1] = 2;
        assert_eq!(NativeInfo::decode(&b), None, "receiving is 0 or 1");
        b[1] = 0;
        b[3] = 1;
        assert_eq!(NativeInfo::decode(&b), None, "reserved bytes are zero");
    }

    #[test]
    fn np1_the_control_ops_have_their_keys() {
        assert_eq!(
            ControlOp::for_key(keys::START.as_str()),
            Some(ControlOp::NativeStart)
        );
        assert_eq!(
            ControlOp::for_key(keys::STOP.as_str()),
            Some(ControlOp::NativeStop)
        );
        assert_eq!(CertKind::from_name("native"), Some(CertKind::Native));
        assert_eq!(CertKind::from_byte(4), Some(CertKind::Native));
        assert_eq!(CertKind::Native.name(), "native");
    }
}
