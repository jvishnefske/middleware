//! Errors, with human-readable explanations of device status codes.
//!
//! The device answers a refused request with a [`HandlerError`] status.
//! [`explain`] turns `(key, status)` into what it means for that request,
//! so `sys/payload/start` answering `NotFound` reads as "this firmware has
//! no WASM runtime" rather than a bare code, and `Denied` on
//! `sys/loader/commit` or `sys/trust/claim` says what the pinned key
//! requires.
//!
//! [`Error::code`] and [`Error::exit_status`] are the other side of the
//! same errors: the stable snake_case word a `--json` run reports and the
//! typed exit status `main` ends with, both meant to be matched on where
//! the explanations above are meant to be read.

use crate::plan::PlanError;
use crate::sign::{KeyError, SignError};
use middleware::loader::keys;
use middleware::serial::frame::FrameError;
use middleware::transport::HandlerError;
use std::fmt;

/// Anything an `mwctl` operation can fail with.
#[derive(Debug)]
pub enum Error {
    /// The serial port failed.
    Io(std::io::Error),
    /// A local file (payload image, key file) could not be read or written;
    /// the message names the path.
    File(std::io::Error),
    /// No response within the timeout, after every attempt.
    Timeout {
        /// Request key.
        key: String,
        /// Attempts made.
        attempts: u32,
    },
    /// The device answered with a non-zero status.
    Device {
        /// Request key.
        key: String,
        /// Status returned.
        status: HandlerError,
    },
    /// A response body could not be decoded.
    Malformed {
        /// Request key.
        key: String,
    },
    /// A request frame could not be encoded.
    Frame(FrameError),
    /// The upload plan could not be built.
    Plan(PlanError),
    /// A signing key file or version could not be used.
    Key(KeyError),
    /// Signing failed (a PKCS#11 token refused, an image too large).
    Sign(SignError),
    /// The USB↔ESP-NOW bridge did not answer or misbehaved.
    Bridge(String),
    /// The payload cannot run on the device (found before uploading).
    Payload(String),
    /// A firmware image file cannot be installed.
    Image(crate::fw::ImageError),
    /// A firmware update cannot proceed (checked before sending).
    Fw(String),
    /// Enrolment through the admin server failed (`mwctl enroll`): the
    /// message never carries the bearer token or a key.
    Enroll {
        /// What went wrong, in one sentence.
        message: String,
        /// The server understood the request and refused it (401, 403): a
        /// sign-in that may not enrol, or a name it does not issue.
        denied: bool,
    },
    /// One step of an upload failed.
    Upload {
        /// Zero-based step index.
        step: usize,
        /// Number of steps (including a trailing start, if requested).
        steps: usize,
        /// Key of the failed step.
        key: String,
        /// What went wrong.
        cause: Box<Error>,
    },
    /// A claimed board refused a request, and its `sys/trust/info` says why:
    /// the signer is not the key it pinned, or there was no signer
    /// ([`crate::signer::explain_refusal`]).
    Untrusted {
        /// The device's refusal.
        cause: Box<Error>,
        /// The pinned key and the signer's, in one sentence.
        note: String,
    },
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

impl From<PlanError> for Error {
    fn from(e: PlanError) -> Self {
        Error::Plan(e)
    }
}

impl From<crate::fw::ImageError> for Error {
    fn from(e: crate::fw::ImageError) -> Self {
        Error::Image(e)
    }
}

impl From<KeyError> for Error {
    fn from(e: KeyError) -> Self {
        Error::Key(e)
    }
}

impl From<SignError> for Error {
    fn from(e: SignError) -> Self {
        Error::Sign(e)
    }
}

impl Error {
    /// Whether this is the serial port itself going away: a USB CDC device
    /// that resets drops off the bus, and the open port then fails with a
    /// broken pipe (EPIPE), EIO, ENXIO or ENODEV. After a reboot request
    /// that means the reboot happened.
    pub fn is_port_lost(&self) -> bool {
        let Error::Io(e) = self else { return false };
        matches!(
            e.kind(),
            std::io::ErrorKind::BrokenPipe | std::io::ErrorKind::NotConnected
        ) || matches!(e.raw_os_error(), Some(5 | 6 | 19 | 32))
    }

    /// This error's word in the machine contract's vocabulary: one
    /// snake_case name per variant, what `mwctl --json` puts in
    /// `error.code` ([`crate::report::envelope_error`]). It is the part a
    /// caller is allowed to match on; [`Display`](fmt::Display), which
    /// names keys, paths and statuses, is for people and may be reworded.
    ///
    /// Every variant has its own code: an [`Error::Upload`] stays
    /// `upload_step` (the failing step is what happened) and its cause
    /// appears in the message, while [`Error::status`] and
    /// [`Error::exit_status`] look through it.
    pub const fn code(&self) -> &'static str {
        match self {
            Error::Io(_) => "port_io",
            Error::File(_) => "file_io",
            Error::Timeout { .. } => "timeout",
            Error::Device { .. } => "device_status",
            Error::Malformed { .. } => "malformed_response",
            Error::Frame(_) => "frame_encode",
            Error::Plan(_) => "upload_plan",
            Error::Key(_) => "key",
            Error::Sign(_) => "sign",
            Error::Bridge(_) => "bridge",
            Error::Payload(_) => "payload",
            Error::Image(_) => "image",
            Error::Fw(_) => "fw_update",
            Error::Enroll { .. } => "enroll",
            Error::Upload { .. } => "upload_step",
            Error::Untrusted { .. } => "untrusted_signer",
        }
    }

    /// The process exit status `main` ends with, so a script can tell the
    /// cases apart without reading stderr:
    ///
    /// * `1` — anything else: the port or the bridge failed, the device
    ///   answered with a status, a reply did not decode, or an image or
    ///   payload was refused before it was sent.
    /// * `2` — a usage error. Never an `Error`: [`crate::cli::parse`]
    ///   returns a message and `main` exits with 2 on its own.
    /// * `3` — [`Error::Timeout`]: nothing answered at all (wrong port,
    ///   no device, still booting).
    /// * `4` — the request was understood and refused by policy: the device
    ///   ([`HandlerError::Denied`]), or the admin server refusing an
    ///   enrolment ([`Error::Enroll`] with `denied`).
    /// * `4` — the device understood the request and refused it by policy
    ///   ([`HandlerError::Denied`]): an unsigned or wrongly signed commit
    ///   on a claimed device, a stale control counter, an unclaimed
    ///   device over the air. Retrying unchanged cannot help.
    /// * `5` — [`Error::File`]: a local file could not be read or written.
    /// * `6` — [`Error::Key`] or [`Error::Sign`]: the signing key or the
    ///   token it lives in, nothing was sent to the device.
    ///
    /// An [`Error::Upload`] or [`Error::Untrusted`] exits with its cause's
    /// status, as [`Error::status`] looks through it.
    pub fn exit_status(&self) -> u8 {
        match self {
            Error::Timeout { .. } => 3,
            Error::Device { status, .. } if matches!(*status, HandlerError::Denied) => 4,
            Error::File(_) => 5,
            Error::Enroll { denied, .. } => {
                if *denied {
                    4
                } else {
                    1
                }
            }
            Error::Key(_) | Error::Sign(_) => 6,
            Error::Upload { cause, .. } | Error::Untrusted { cause, .. } => cause.exit_status(),
            _ => 1,
        }
    }

    /// The device status behind this error, looking through upload context.
    pub fn status(&self) -> Option<HandlerError> {
        match self {
            Error::Device { status, .. } => Some(*status),
            Error::Upload { cause, .. } | Error::Untrusted { cause, .. } => cause.status(),
            _ => None,
        }
    }
}

/// The status name used on the wire documentation and in the web UI.
pub const fn status_name(status: HandlerError) -> &'static str {
    match status {
        HandlerError::NotFound => "NotFound",
        HandlerError::InvalidRequest => "InvalidRequest",
        HandlerError::BufferTooSmall => "BufferTooSmall",
        HandlerError::Internal => "Internal",
        HandlerError::Denied => "Denied",
        HandlerError::Unavailable => "Unavailable",
        HandlerError::DeadlineExceeded => "DeadlineExceeded",
        // A status added to the middleware after this build.
        _ => "Unknown",
    }
}

/// What `status` means as the answer to a request on `key`.
pub fn explain(key: &str, status: HandlerError) -> &'static str {
    use HandlerError::*;
    let is = |k: middleware::Key<'static>| key == k.as_str();
    use middleware::fw_ota::keys as fw;
    match status {
        Denied if is(fw::BEGIN) => {
            "the image's version does not exceed the running firmware's or the last committed one \
             (a committed version is used up even if its update did not complete)"
        }
        Denied if is(fw::COMMIT) => {
            "the device has a pinned key: the firmware commit must be signed by it for this device and \
             slot (name it: MW_SIGNER or --key/--pkcs11), with a version above the last \
             committed; nothing was installed"
        }
        InvalidRequest if is(fw::BEGIN) => {
            "an update is committed or on trial: run `fw confirm` or `fw abort` first"
        }
        BufferTooSmall if is(fw::BEGIN) => {
            "the image is larger than the device's firmware partition"
        }
        InvalidRequest if is(fw::CHUNK) => "chunk out of range or no firmware transfer in progress",
        InvalidRequest if is(fw::COMMIT) => {
            "the device rejected the image: transfer incomplete, SHA-256 mismatch after writing, or its \
             IMAGE_DEF is not an RP2350 TBYB executable of the declared version (the transfer was \
             abandoned; the running firmware is unchanged)"
        }
        InvalidRequest if is(fw::REBOOT) => {
            "nothing is committed: send the image (fw update) first"
        }
        InvalidRequest if is(fw::CONFIRM) => {
            "the device is not running a new image on trial (nothing to confirm)"
        }
        Unavailable if is(fw::CONFIRM) => {
            "the new firmware's self-test has not passed yet; if it never does, the bootrom's \
             watchdog reverts to the previous image"
        }
        NotFound if key.starts_with("sys/fw/") => {
            "this firmware has no A/B firmware updater (sys/fw/*): an RP2350 base firmware is needed"
        }
        NotFound if is(keys::START) => {
            "this firmware has no WASM runtime (a `+no-wasm` build such as ESP32-C3 or ESP8266): \
             payloads are stored but cannot be started"
        }
        InvalidRequest if is(keys::START) => {
            "no payload is installed (or a transfer is in progress)"
        }
        InvalidRequest if is(keys::COMMIT) => {
            "the device rejected the image: CRC-32 mismatch or incomplete transfer, or (on a \
             board that compiles at commit, the Colorlight 5A-75B) a module its loader refuses, \
             logged on sys/log (the transfer was abandoned; any previously installed payload is kept)"
        }
        Unavailable if is(keys::BEGIN) => {
            "the device is still storing the previous image in flash; retry in a moment"
        }
        NotFound if is(keys::NET_ADDR) => {
            "this device has no configurable network links (sys/net/addr is answered by the \
             Colorlight 5A-75B gateware)"
        }
        InvalidRequest if is(keys::NET_ADDR) => "no such link (the 5A-75B has links 0 and 1)",
        InvalidRequest if is(keys::CHUNK) => {
            "chunk out of order or no transfer in progress (the transfer was abandoned)"
        }
        BufferTooSmall if is(keys::BEGIN) || is(keys::CHUNK) => {
            "the image is larger than the device's payload capacity"
        }
        Denied if is(keys::COMMIT) => {
            "the device has a pinned key: the commit must be signed by it with a version \
             greater than the last installed (name it: MW_SIGNER or --key/--pkcs11; check \
             --version); \
             the previously installed payload is kept"
        }
        Denied if is(keys::START) || is(keys::STOP) => {
            "over ESP-NOW a claimed device starts or stops its payload only on a control \
             request signed by its pinned key for this device, with a counter above the last \
             one it accepted (name it: MW_SIGNER or --key/--pkcs11; the default counter is \
             this host's clock in \
             milliseconds, so check the clock or pass a larger --counter); the payload is \
             unchanged"
        }
        Denied if is(keys::TRUST_CLAIM) => {
            "the device is already claimed (or the claim came over ESP-NOW, where it is never \
             accepted); hold BOOT for 3 s after boot to open the 60 s re-key window, then \
             claim over the serial port"
        }
        NotFound if is(keys::TRUST_INFO) || is(keys::TRUST_CLAIM) => {
            "this firmware does not support signed payloads (built without `trust`)"
        }
        InvalidRequest if is(keys::TRUST_CLAIM) => "the key is not a valid Ed25519 public key",
        NotFound => "the device does not handle this key",
        InvalidRequest => "the device rejected the request body",
        BufferTooSmall => "the response did not fit the device's buffer",
        Internal => "the device failed internally (for example a flash error)",
        Denied => {
            "the device refused the request by policy (over ESP-NOW a device accepts only \
             sys/info, sys/trust/info, sys/loader/*, signed sys/payload/start|stop, and only \
             once it is claimed)"
        }
        Unavailable => "the device cannot serve this now; try again later",
        DeadlineExceeded => "the device did not answer within the request's deadline",
        _ => "the device answered with a status this mwctl does not know",
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(e) => write!(f, "serial port: {e}"),
            Error::File(e) => write!(f, "{e}"),
            Error::Timeout { key, attempts } => write!(
                f,
                "{key}: no response after {attempts} attempt(s) \
                 (wrong port or baud rate, device not running the base firmware, or still booting?)"
            ),
            Error::Device { key, status } => write!(
                f,
                "{key}: device returned {}: {}",
                status_name(*status),
                explain(key, *status)
            ),
            Error::Malformed { key } => write!(f, "{key}: malformed response body"),
            Error::Frame(e) => write!(f, "could not encode request frame: {e:?}"),
            Error::Plan(e) => write!(f, "{e}"),
            Error::Bridge(e) => write!(f, "ESP-NOW bridge: {e}"),
            Error::Payload(e) => f.write_str(e),
            Error::Image(e) => write!(f, "{e}"),
            Error::Fw(e) => write!(f, "firmware update: {e}"),
            Error::Enroll { message, .. } => write!(f, "enrolment: {message}"),
            Error::Key(e) => write!(f, "{e}"),
            Error::Sign(e) => write!(f, "{e}"),
            Error::Upload {
                step,
                steps,
                key,
                cause,
            } => write!(
                f,
                "upload failed at step {}/{steps} ({key}): {cause}",
                step + 1
            ),
            Error::Untrusted { cause, note } => write!(f, "{cause}\n{note}"),
        }
    }
}

impl std::error::Error for Error {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_not_found_explains_missing_runtime() {
        let e = Error::Device {
            key: keys::START.as_str().into(),
            status: HandlerError::NotFound,
        };
        let s = e.to_string();
        assert!(s.contains("NotFound"), "{s}");
        assert!(s.contains("no WASM runtime"), "{s}");
    }

    #[test]
    fn upload_context_wraps_cause_and_exposes_status() {
        let e = Error::Upload {
            step: 4,
            steps: 5,
            key: keys::COMMIT.as_str().into(),
            cause: Box::new(Error::Device {
                key: keys::COMMIT.as_str().into(),
                status: HandlerError::InvalidRequest,
            }),
        };
        assert_eq!(e.status(), Some(HandlerError::InvalidRequest));
        let s = e.to_string();
        assert!(
            s.starts_with("upload failed at step 5/5 (sys/loader/commit)"),
            "{s}"
        );
        assert!(s.contains("CRC-32 mismatch"), "{s}");
    }

    #[test]
    fn generic_explanations_cover_every_status() {
        for s in HandlerError::ALL {
            assert!(!explain("app/x", s).is_empty());
            assert_eq!(HandlerError::from_code(s.code()), s);
            assert!(!status_name(s).is_empty());
        }
        assert_eq!(status_name(HandlerError::Denied), "Denied");
        assert_eq!(
            status_name(HandlerError::DeadlineExceeded),
            "DeadlineExceeded"
        );
        assert!(explain("sys/loader/commit", HandlerError::Denied).contains("--key"));
        assert!(explain("sys/trust/claim", HandlerError::Denied).contains("BOOT"));
        assert!(explain("sys/payload/stop", HandlerError::Denied).contains("--counter"));
        assert!(explain("sys/payload/start", HandlerError::Denied).contains("--key"));
        assert!(explain("sys/trust/info", HandlerError::NotFound).contains("trust"));
        assert!(explain("sys/loader/begin", HandlerError::BufferTooSmall).contains("capacity"));
    }

    /// The machine contract: one row per [`Error`] variant, with the code
    /// and the exit status it promises. A new variant has to be added
    /// here (the `match` below is exhaustive, so it will not compile
    /// otherwise), and its code has to be new.
    #[test]
    fn every_variant_has_a_distinct_code_and_a_documented_exit_status() {
        let io = || std::io::Error::from(std::io::ErrorKind::BrokenPipe);
        let key = || keys::COMMIT.as_str().to_string();
        let table: &[(Error, &str, u8)] = &[
            (Error::Io(io()), "port_io", 1),
            (Error::File(io()), "file_io", 5),
            (
                Error::Timeout {
                    key: key(),
                    attempts: 2,
                },
                "timeout",
                3,
            ),
            (
                Error::Device {
                    key: key(),
                    status: HandlerError::InvalidRequest,
                },
                "device_status",
                1,
            ),
            (Error::Malformed { key: key() }, "malformed_response", 1),
            (Error::Frame(FrameError::TooLarge), "frame_encode", 1),
            (Error::Plan(PlanError::Empty), "upload_plan", 1),
            (Error::Key(KeyError::Length(31)), "key", 6),
            (Error::Sign(SignError::Token("no PIN".into())), "sign", 6),
            (Error::Bridge("no Hello".into()), "bridge", 1),
            (Error::Payload("ABI v7".into()), "payload", 1),
            (Error::Image(crate::fw::ImageError::Elf), "image", 1),
            (Error::Fw("nothing committed".into()), "fw_update", 1),
            (
                Error::Enroll {
                    message: "the admin server answered HTTP 502".into(),
                    denied: false,
                },
                "enroll",
                1,
            ),
            (
                Error::Upload {
                    step: 0,
                    steps: 1,
                    key: key(),
                    cause: Box::new(Error::Malformed { key: key() }),
                },
                "upload_step",
                1,
            ),
            (
                Error::Untrusted {
                    cause: Box::new(Error::Device {
                        key: key(),
                        status: HandlerError::Denied,
                    }),
                    note: "this board trusts 00; your signer file:a.key is 01".into(),
                },
                "untrusted_signer",
                4,
            ),
        ];
        // Exhaustive: every variant is in the table.
        for (e, _, _) in table {
            match e {
                Error::Io(_)
                | Error::File(_)
                | Error::Timeout { .. }
                | Error::Device { .. }
                | Error::Malformed { .. }
                | Error::Frame(_)
                | Error::Plan(_)
                | Error::Key(_)
                | Error::Sign(_)
                | Error::Bridge(_)
                | Error::Payload(_)
                | Error::Image(_)
                | Error::Fw(_)
                | Error::Enroll { .. }
                | Error::Upload { .. }
                | Error::Untrusted { .. } => {}
            }
        }
        let mut seen: Vec<&str> = Vec::new();
        for (e, code, status) in table {
            assert_eq!(e.code(), *code, "{e}");
            assert_eq!(e.exit_status(), *status, "{e}");
            // snake_case: lowercase letters and '_' only.
            assert!(
                !code.is_empty() && code.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'),
                "'{code}' is not snake_case"
            );
            assert!(!seen.contains(code), "'{code}' is used by two variants");
            seen.push(code);
            // Only the statuses exit_status() documents, and never 0
            // (success) or 2 (reserved for usage errors, which cli::parse
            // reports as a message, not an Error).
            assert!(
                matches!(e.exit_status(), 1 | 3 | 4 | 5 | 6),
                "{e}: undocumented exit status {}",
                e.exit_status()
            );
            assert!(!e.to_string().is_empty(), "'{code}' has no message");
        }
        assert_eq!(seen.len(), table.len());
        // Denied is its own status: the request was understood and
        // refused, and it is the one device status worth telling apart.
        let denied = Error::Device {
            key: key(),
            status: HandlerError::Denied,
        };
        assert_eq!(denied.exit_status(), 4);
        // An upload's context does not hide the cause's status.
        let wrapped = Error::Upload {
            step: 2,
            steps: 3,
            key: key(),
            cause: Box::new(denied),
        };
        assert_eq!((wrapped.code(), wrapped.exit_status()), ("upload_step", 4));
    }
}
