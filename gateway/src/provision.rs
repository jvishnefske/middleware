//! Claiming a node over the network: a key proposed or flashed, accepted on
//! the machine; and the node's own record on [`STATUS`].
//!
//! A node is claimed (its key pinned, `sys/trust/claim`) only over its local
//! serial port: physical access. A host without one (a PC on the LAN, an SBC
//! that boots from a card) is claimed in two steps instead:
//!
//! 1. **Propose**, over the network: `sys/trust/propose` with the public key
//!    as hex text (what `mwctl key pub` prints), e.g.
//!    `mwctl --zenoh <endpoint> --node <id> request sys/trust/propose <hex>`.
//!    An unclaimed node keeps it as the *pending* key ([`PENDING_FILE`] in
//!    its state directory) and answers its [`fingerprint`]. A pending key
//!    pins nothing and authorises nothing. A claimed node refuses
//!    (`Denied`).
//!
//!    A pending key records where it came from ([`Origin`]) and when it
//!    arrived ([`Pending`]). A proposal over the network never replaces a
//!    pending key, whatever its origin: the same key is answered again and
//!    any other is refused (`Unavailable`), so the pending key cannot be
//!    swapped under the operator; root drops it with `trust clear`. A key
//!    read from the boot medium ([`Provision::flashed`], [`Origin::Flash`])
//!    does replace a proposal, because whoever wrote the medium held the
//!    node in their hands: the operator's own anchor wins over whatever the
//!    LAN proposed first.
//! 2. **Accept**, on the machine, as root (over SSH):
//!    `mw-posix-node trust accept <fingerprint>` ([`cli`]). The fingerprint
//!    is for the operator's eyes; the accept file ([`ACCEPT_FILE`]) carries
//!    the whole key the operator confirmed. The running node, which looks
//!    for it once a second while a key is pending, pins the pending key
//!    through its local claim path only when it is that same key, byte for
//!    byte, and removes the provisioning files. Anything else claims
//!    nothing (the accept file is removed and the pending key kept).
//!
//! Root on the machine stands for physical access here, as the serial port
//! does: only someone who can write the node's state directory turns a
//! proposed key into the pinned one, and only the key they confirmed.
//!
//! The state directory belongs to the node's service user, so the root CLI
//! never follows a link there: it reads the pending key with `O_NOFOLLOW`
//! (a regular file of a key's size, nothing else) and writes the accept
//! file through a new, exclusively created temporary file (`O_EXCL`), renamed
//! into place.
//!
//! # The node record
//!
//! [`NodeRecord`] is what a node says about itself: `key=value` lines with
//! its id, its host name, its claim state and the keys it pinned or holds
//! pending. One builder fills the read-only [`STATUS`] key
//! (`sys/node/status`, which adds `up`, the seconds since boot), and the
//! announcements still to come (the DNS-SD TXT record and the Zenoh
//! liveliness token) reuse it, so every announcement says the same thing.
//! Fields are only ever appended, in the order [`NodeRecord::lines`] lists
//! them, because the readers are separate implementations of this format
//! that ignore what they do not know.
//!
//! Only the node itself can read its pinned key: that record is in its
//! sector flash, which it holds under an exclusive lock while it runs. The
//! root CLI therefore builds no record of its own.
//!
//! A standalone gateway claims a serial-attached MCU the same way, so the
//! store, the root CLI and the record live here; the node's own half is in
//! `mw-posix-node`, which re-exports this module as
//! `mw_posix_node::provision`.

use std::fmt;
use std::io::{self, Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use middleware::loader::trust::PublicKey;
use middleware::transport::HandlerError;

pub use middleware::loader::trust::FINGERPRINT_LEN;

/// The key a public key is proposed on.
pub const PROPOSE: &str = "sys/trust/propose";
/// The read-only key a node answers its [`NodeRecord`] on.
pub const STATUS: &str = "sys/node/status";
/// The pending key's file in the state directory: the key's wire bytes.
pub const PENDING_FILE: &str = "trust-pending";
/// What is known about the pending key besides its bytes ([`Pending`]):
/// `key=value` lines beside [`PENDING_FILE`].
pub const PENDING_META_FILE: &str = "trust-pending-meta";
/// The accept file: the confirmed key's wire bytes.
pub const ACCEPT_FILE: &str = "trust-accept";
/// How often a node with a pending key looks for an accept.
pub const ACCEPT_POLL: Duration = Duration::from_secs(1);
/// The most a key file may hold (a P-256 key, 33 bytes).
const KEY_FILE_MAX: u64 = 33;
/// The most [`PENDING_META_FILE`] may hold (two short lines).
const META_FILE_MAX: u64 = 128;
/// Where the node reads its host name, as the DNS-SD announcement does.
const HOSTNAME_FILE: &str = "/etc/hostname";
/// The host name of a node whose own is not readable.
const HOSTNAME_FALLBACK: &str = "mw-node";
/// Where the node reads the seconds since boot.
const UPTIME_FILE: &str = "/proc/uptime";

/// The key's fingerprint, for the operator to compare: the first 8 bytes of
/// SHA-256 over its wire bytes, as [`FINGERPRINT_LEN`] lowercase hex digits
/// ([`PublicKey::fingerprint`], which the firmware uses as well). The accept
/// binds the whole key, not this.
pub fn fingerprint(key: &PublicKey) -> String {
    // Hex digits: always valid UTF-8, so nothing is ever replaced.
    String::from_utf8_lossy(&key.fingerprint()).into_owned()
}

/// Where a pending key came from. There is no third way onto a node: a key
/// either arrived over the network or was put on the boot medium.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// Written on the boot medium and read from there.
    Flash,
    /// Proposed over the network on [`PROPOSE`].
    Network,
}

impl Origin {
    /// Lower-case name, as the record and the CLI print it.
    pub const fn name(self) -> &'static str {
        match self {
            Origin::Flash => "flash",
            Origin::Network => "network",
        }
    }

    /// Parses [`Origin::name`]; anything else is `None`.
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "flash" => Some(Origin::Flash),
            "network" => Some(Origin::Network),
            _ => None,
        }
    }
}

/// A key waiting for an accept: what it is, where it came from and when it
/// arrived.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pending {
    /// The key itself (what an accept must name, byte for byte).
    pub key: PublicKey,
    /// Where it came from.
    pub origin: Origin,
    /// When it became pending, in seconds since the Unix epoch; 0 when the
    /// node's clock was not set or the record predates this field.
    pub created: u64,
}

/// A node's claim state, as its record reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Claim {
    /// Nothing pinned and nothing pending.
    Unclaimed,
    /// A key is pending; nothing is pinned yet.
    Pending,
    /// A key is pinned.
    Claimed,
}

impl Claim {
    /// Lower-case name, as the record prints it.
    pub const fn name(self) -> &'static str {
        match self {
            Claim::Unclaimed => "unclaimed",
            Claim::Pending => "pending",
            Claim::Claimed => "claimed",
        }
    }
}

/// What a node says about itself: `key=value` lines, one per field, in a
/// fixed order (module docs). Build it with [`NodeRecord::new`] and the
/// `with_*` steps; a field nothing is known about is an empty value, which a
/// reader treats as absent.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NodeRecord {
    /// The node id as `sys/info` reports it (hex). The one unique field:
    /// the images of one kind all share a host name.
    pub id: String,
    /// The machine's host name ([`host_name`]).
    pub host: String,
    /// The pinned key's fingerprint; empty when none is pinned.
    pub pinned: String,
    /// The pending keys' fingerprints, in order; empty when none.
    pub pending: Vec<String>,
    /// Where the pending key came from; `None` when none is pending.
    pub origin: Option<Origin>,
    /// Seconds since boot ([`uptime_seconds`]); the [`STATUS`] answer alone
    /// carries it, so a caller can time a node's boot without a relay.
    pub up: Option<u64>,
}

impl NodeRecord {
    /// The record of the node `id` on the host `host`, with nothing pinned
    /// and nothing pending.
    pub fn new(id: impl Into<String>, host: impl Into<String>) -> Self {
        NodeRecord {
            id: id.into(),
            host: host.into(),
            ..Default::default()
        }
    }

    /// The node's root of trust: the key its flash pinned (which only the
    /// node itself can read) and the key its store holds pending.
    pub fn with_trust(mut self, pinned: Option<&PublicKey>, pending: Option<&Pending>) -> Self {
        self.pinned = pinned.map(fingerprint).unwrap_or_default();
        self.pending = pending.map(|p| fingerprint(&p.key)).into_iter().collect();
        self.origin = pending.map(|p| p.origin);
        self
    }

    /// The seconds since boot, for the [`STATUS`] answer.
    pub fn with_up(mut self, seconds: Option<u64>) -> Self {
        self.up = seconds;
        self
    }

    /// The claim state the `claim` line reports: `Claimed` as soon as a key
    /// is pinned, else `Pending` while one waits for an accept.
    pub fn claim(&self) -> Claim {
        if !self.pinned.is_empty() {
            Claim::Claimed
        } else if self.pending.is_empty() {
            Claim::Unclaimed
        } else {
            Claim::Pending
        }
    }

    /// The record's lines, `key=value`, without newlines.
    pub fn lines(&self) -> Vec<String> {
        let mut lines = vec![
            format!("id={}", self.id),
            format!("host={}", self.host),
            format!("claim={}", self.claim().name()),
            format!("pinned={}", self.pinned),
            format!("pending={}", self.pending.join(",")),
            format!(
                "origin={}",
                self.origin.map(Origin::name).unwrap_or_default()
            ),
        ];
        // Appended, never reordered: every reader of this format is its own
        // implementation and ignores the fields it does not know.
        if let Some(up) = self.up {
            lines.push(format!("up={up}"));
        }
        lines
    }
}

impl fmt::Display for NodeRecord {
    /// The record as a body: one line per field, each ending in a newline.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for line in self.lines() {
            writeln!(f, "{line}")?;
        }
        Ok(())
    }
}

/// The machine's host name ([`HOSTNAME_FILE`]), or `mw-node` when it cannot
/// be read or is empty. Not a unique name: every image of one kind carries
/// the same one, so a record is keyed by its node id.
pub fn host_name() -> String {
    std::fs::read_to_string(HOSTNAME_FILE)
        .ok()
        .map(|h| h.trim().to_owned())
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| HOSTNAME_FALLBACK.to_owned())
}

/// Whole seconds since boot ([`UPTIME_FILE`]), or `None` where there is no
/// such file.
pub fn uptime_seconds() -> Option<u64> {
    let text = std::fs::read_to_string(UPTIME_FILE).ok()?;
    let secs = text.split_whitespace().next()?;
    secs.split('.').next()?.parse().ok()
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Bytes from hex text (surrounding whitespace ignored).
fn unhex(text: &[u8]) -> Option<Vec<u8>> {
    let t = std::str::from_utf8(text).ok()?.trim();
    if t.len() % 2 != 0 {
        return None;
    }
    (0..t.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(t.get(i..i + 2)?, 16).ok())
        .collect()
}

/// Equal bytes, compared in time that depends only on the lengths.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |d, (x, y)| d | (x ^ y)) == 0
}

/// Seconds since the Unix epoch, 0 before it (an unset clock).
fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Writes `data` to `path` with `mode`: into a new temporary file beside it,
/// created exclusively (`O_EXCL`: an existing name or a link there fails,
/// nothing is followed), set to exactly `mode`, fsynced, then renamed over
/// `path` (a link at `path` is replaced, not followed).
fn write_atomic(path: &Path, data: &[u8], mode: u32) -> io::Result<()> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    let name = path
        .file_name()
        .map_or_else(Default::default, |n| n.to_string_lossy());
    let tmp = path.with_file_name(format!(".{name}.{}.{nanos}.tmp", std::process::id()));
    let written = (|| {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&tmp)?;
        f.write_all(data)?;
        // On the open file (never on the name): nothing can be put in its
        // place between the write and the mode.
        f.set_permissions(std::fs::Permissions::from_mode(mode))?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

/// A small file's bytes: a regular file (never through a link) of at most
/// `max` bytes. Anything longer, or anything that is not a regular file, is
/// `None` rather than a truncated read.
fn read_bounded(path: &Path, max: u64) -> Option<Vec<u8>> {
    let mut f = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .ok()?;
    let meta = f.metadata().ok()?;
    if !meta.is_file() || meta.len() > max {
        return None;
    }
    let mut b = Vec::new();
    Read::take(&mut f, max + 1).read_to_end(&mut b).ok()?;
    Some(b)
}

/// A key file's bytes (see [`read_bounded`]).
fn read_key_file(path: &Path) -> Option<Vec<u8>> {
    read_bounded(path, KEY_FILE_MAX)
}

fn read_pending(dir: &Path) -> Option<PublicKey> {
    PublicKey::parse_claim(&read_key_file(&dir.join(PENDING_FILE))?).ok()
}

/// The pending key with its origin and arrival time. A key whose meta file
/// is missing or unreadable came over the network (that was the only way in
/// before the file existed) and has no known arrival time.
fn read_pending_record(dir: &Path) -> Option<Pending> {
    let key = read_pending(dir)?;
    let meta = read_bounded(&dir.join(PENDING_META_FILE), META_FILE_MAX).unwrap_or_default();
    let mut pending = Pending {
        key,
        origin: Origin::Network,
        created: 0,
    };
    for line in String::from_utf8_lossy(&meta).lines() {
        match line.split_once('=') {
            Some(("origin", v)) => pending.origin = Origin::parse(v).unwrap_or(Origin::Network),
            Some(("created", v)) => pending.created = v.parse().unwrap_or(0),
            _ => {}
        }
    }
    Some(pending)
}

/// The node's side: the pending key and the accept, in `dir`.
#[derive(Debug)]
pub struct Provision {
    dir: PathBuf,
    next_look: Option<Instant>,
}

impl Provision {
    /// The provisioning files in the state directory `dir`.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Provision {
            dir: dir.into(),
            next_look: None,
        }
    }

    fn pending_path(&self) -> PathBuf {
        self.dir.join(PENDING_FILE)
    }

    fn accept_path(&self) -> PathBuf {
        self.dir.join(ACCEPT_FILE)
    }

    /// The pending key, if one was proposed or flashed (and is a valid key).
    pub fn pending(&self) -> Option<PublicKey> {
        read_pending(&self.dir)
    }

    /// The pending key with its [`Origin`] and arrival time.
    pub fn pending_record(&self) -> Option<Pending> {
        read_pending_record(&self.dir)
    }

    /// `sys/trust/propose`: keeps `body` (the key as hex) as the pending key
    /// unless the node is `claimed` (`Denied`) or a key is already pending
    /// (`Unavailable`, whatever its origin; the same key is answered again);
    /// answers the fingerprint (ASCII) in `out`.
    pub fn propose(
        &mut self,
        body: &[u8],
        claimed: bool,
        out: &mut [u8],
    ) -> Result<usize, HandlerError> {
        if claimed {
            return Err(HandlerError::Denied);
        }
        let bytes = unhex(body).ok_or(HandlerError::InvalidRequest)?;
        let key = PublicKey::parse_claim(&bytes)?;
        match self.pending() {
            Some(p) if same(p.as_bytes(), key.as_bytes()) => {} // proposed again
            Some(_) => return Err(HandlerError::Unavailable),
            None => self
                .write_pending(&key, Origin::Network)
                .map_err(|_| HandlerError::Internal)?,
        }
        self.next_look = Some(Instant::now());
        let fp = fingerprint(&key);
        let dst = out
            .get_mut(..fp.len())
            .ok_or(HandlerError::BufferTooSmall)?;
        dst.copy_from_slice(fp.as_bytes());
        Ok(fp.len())
    }

    /// Records `key`, read from the boot medium, as the pending key with
    /// [`Origin::Flash`]: it replaces a key proposed over the network
    /// (module docs) and is itself never replaced by a proposal. Nothing is
    /// written when it is already the pending flash key; the answer says
    /// whether the store changed.
    ///
    /// The caller checks first that nothing is pinned: only the node itself
    /// can read its trust record.
    pub fn flashed(&mut self, key: &PublicKey) -> io::Result<bool> {
        if self
            .pending_record()
            .is_some_and(|p| p.origin == Origin::Flash && same(p.key.as_bytes(), key.as_bytes()))
        {
            return Ok(false);
        }
        self.write_pending(key, Origin::Flash)?;
        self.next_look = Some(Instant::now());
        Ok(true)
    }

    /// Writes the pending key and what is known about it. The meta file
    /// first: a key without one reads back as a network proposal, which is
    /// the weaker claim of the two.
    fn write_pending(&self, key: &PublicKey, origin: Origin) -> io::Result<()> {
        let meta = format!("origin={}\ncreated={}\n", origin.name(), now_secs());
        write_atomic(&self.dir.join(PENDING_META_FILE), meta.as_bytes(), 0o600)?;
        write_atomic(&self.pending_path(), key.as_bytes(), 0o600)
    }

    /// Removes the pending key and its meta file.
    fn clear_pending(&self) {
        for f in [PENDING_FILE, PENDING_META_FILE] {
            let _ = std::fs::remove_file(self.dir.join(f));
        }
    }

    /// When the node should look for an accept next: while a key is pending
    /// (or one may have been proposed before this start), every
    /// [`ACCEPT_POLL`]; `None` otherwise.
    pub fn next_look(&mut self) -> Option<Instant> {
        if self.next_look.is_none() && self.pending_path().exists() {
            self.next_look = Some(Instant::now());
        }
        self.next_look
    }

    /// Looks for an accept when one is due: the pending key to pin when the
    /// accept names exactly that key (the provisioning files are then
    /// removed), or `None`. Any other accept is removed and logged through
    /// `log`.
    ///
    /// Every line `log` is given names the key's fingerprint and never a
    /// caller: a Zenoh request carries no authenticated principal.
    pub fn take_accepted(&mut self, log: &mut dyn FnMut(&str)) -> Option<PublicKey> {
        let due = self.next_look?;
        let now = Instant::now();
        if now < due {
            return None;
        }
        let Some(key) = self.pending() else {
            self.next_look = None; // nothing pending (any more)
            let _ = std::fs::remove_file(self.accept_path());
            return None;
        };
        self.next_look = Some(now + ACCEPT_POLL);
        if !self.accept_path().exists() {
            return None; // not accepted yet
        }
        let accept = read_key_file(&self.accept_path());
        let _ = std::fs::remove_file(self.accept_path());
        if !accept.is_some_and(|a| same(&a, key.as_bytes())) {
            log(&format!(
                "trust accept refused: it is not the pending key {}",
                fingerprint(&key)
            ));
            return None;
        }
        self.clear_pending();
        self.next_look = None;
        Some(key)
    }
}

/// The `trust` subcommand's usage: to stdout on `trust -h`/`--help` (exit
/// 0), to stderr with any other malformed `trust` line (exit 2).
pub const TRUST_USAGE: &str =
    "usage: mw-posix-node trust pending | trust accept <fingerprint> | trust clear";

/// `mw-posix-node trust pending | accept <fingerprint> | clear`, run as root
/// on the machine (over SSH), against the state directory `dir`. Returns the
/// exit code and prints to stdout/stderr.
pub fn cli(dir: &Path, args: &[String]) -> std::process::ExitCode {
    use std::process::ExitCode;
    let usage = TRUST_USAGE;
    match args {
        // Help first: it reads nothing, so it works without the state dir.
        [h, ..] if h == "-h" || h == "--help" => {
            println!("{usage}");
            ExitCode::SUCCESS
        }
        [cmd] if cmd == "pending" => match read_pending_record(dir) {
            Some(p) => {
                println!("pending key {}", hex(p.key.as_bytes()));
                println!("fingerprint {}", fingerprint(&p.key));
                println!("origin {}", p.origin.name());
                ExitCode::SUCCESS
            }
            None => {
                eprintln!("no key pending in {}", dir.display());
                ExitCode::FAILURE
            }
        },
        [cmd] if cmd == "clear" => {
            for f in [PENDING_FILE, PENDING_META_FILE, ACCEPT_FILE] {
                match std::fs::remove_file(dir.join(f)) {
                    Ok(()) => println!("removed {f}"),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => {
                        eprintln!("{}: {e}", dir.join(f).display());
                        return ExitCode::FAILURE;
                    }
                }
            }
            ExitCode::SUCCESS
        }
        [cmd, fp] if cmd == "accept" => {
            let Some(k) = read_pending(dir) else {
                eprintln!(
                    "no key pending in {}: propose one first (sys/trust/propose)",
                    dir.display()
                );
                return ExitCode::FAILURE;
            };
            let want = fingerprint(&k);
            if fp.trim().to_ascii_lowercase() != want {
                eprintln!("the pending key's fingerprint is {want}, not {fp}: nothing accepted");
                return ExitCode::FAILURE;
            }
            // The whole key the operator confirmed: the node pins only that.
            if let Err(e) = write_atomic(&dir.join(ACCEPT_FILE), k.as_bytes(), 0o644) {
                eprintln!("{}: {e}", dir.join(ACCEPT_FILE).display());
                return ExitCode::FAILURE;
            }
            // The node takes it within a poll and removes the files.
            let deadline = Instant::now() + 10 * ACCEPT_POLL;
            while Instant::now() < deadline {
                if !dir.join(PENDING_FILE).exists() && !dir.join(ACCEPT_FILE).exists() {
                    println!(
                        "claimed: key {} (fingerprint {want}) pinned",
                        hex(k.as_bytes())
                    );
                    return ExitCode::SUCCESS;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            eprintln!(
                "accepted {want}, but the node has not taken it (is mw-posix-node running?); see its log"
            );
            ExitCode::FAILURE
        }
        _ => {
            eprintln!("{usage}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The test key, shared with `middleware`'s
    /// `fingerprint_matches_the_old_provision_output`.
    const KEY_HEX: &str = "a8866ea55f0b88cf59331422fd253e91db379e3089647af8a20c73c64d48b050";
    /// Another valid key (Ed25519 length), for the replacement rules.
    const OTHER_HEX: &str = "1111111111111111111111111111111111111111111111111111111111111111";

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mw-provision-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn key() -> PublicKey {
        PublicKey::parse_claim(&unhex(KEY_HEX.as_bytes()).unwrap()).unwrap()
    }

    fn other_key() -> PublicKey {
        PublicKey::parse_claim(&unhex(OTHER_HEX.as_bytes()).unwrap()).unwrap()
    }

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn a_proposed_key_is_pending_and_answers_its_fingerprint() {
        let dir = scratch("propose");
        let mut p = Provision::new(&dir);
        let mut out = [0u8; 32];
        let n = p
            .propose(format!(" {KEY_HEX}\n").as_bytes(), false, &mut out)
            .unwrap();
        assert_eq!(std::str::from_utf8(&out[..n]).unwrap(), fingerprint(&key()));
        assert_eq!(p.pending(), Some(key()));
        assert!(p.next_look().is_some());
        // Nothing pinned yet: no accept.
        assert_eq!(p.take_accepted(&mut |_| {}), None);
        assert_eq!(p.pending(), Some(key()), "still pending");
    }

    #[test]
    fn a_claimed_node_or_a_bad_key_takes_no_proposal() {
        let dir = scratch("refuse");
        let mut p = Provision::new(&dir);
        let mut out = [0u8; 32];
        assert_eq!(
            p.propose(KEY_HEX.as_bytes(), true, &mut out),
            Err(HandlerError::Denied)
        );
        for bad in ["", "zz", "a886", &KEY_HEX[..63]] {
            assert_eq!(
                p.propose(bad.as_bytes(), false, &mut out),
                Err(HandlerError::InvalidRequest),
                "{bad:?}"
            );
        }
        assert_eq!(p.pending(), None);
        assert_eq!(p.next_look(), None);
    }

    #[test]
    fn the_matching_accept_hands_over_the_key_and_clears_both_files() {
        let dir = scratch("accept");
        let mut p = Provision::new(&dir);
        p.propose(KEY_HEX.as_bytes(), false, &mut [0u8; 32])
            .unwrap();
        // Another key (or a fingerprint, the old format): refused, logged,
        // the key still pending.
        std::fs::write(dir.join(ACCEPT_FILE), [7u8; 32]).unwrap();
        let mut logged = Vec::new();
        assert_eq!(p.take_accepted(&mut |m| logged.push(m.to_owned())), None);
        assert_eq!(logged.len(), 1);
        assert!(!dir.join(ACCEPT_FILE).exists());
        assert_eq!(p.pending(), Some(key()));
        std::fs::write(dir.join(ACCEPT_FILE), fingerprint(&key())).unwrap();
        p.next_look = Some(Instant::now());
        assert_eq!(p.take_accepted(&mut |m| logged.push(m.to_owned())), None);
        assert_eq!(logged.len(), 2);
        // The whole key, once the next look is due.
        std::fs::write(dir.join(ACCEPT_FILE), key().as_bytes()).unwrap();
        p.next_look = Some(Instant::now());
        assert_eq!(p.take_accepted(&mut |_| {}), Some(key()));
        assert!(!dir.join(ACCEPT_FILE).exists() && !dir.join(PENDING_FILE).exists());
        assert!(!dir.join(PENDING_META_FILE).exists(), "nothing left over");
        assert_eq!(p.next_look(), None);
    }

    #[test]
    fn a_key_proposed_before_a_restart_is_still_looked_for() {
        let dir = scratch("restart");
        Provision::new(&dir)
            .propose(KEY_HEX.as_bytes(), false, &mut [0u8; 32])
            .unwrap();
        let mut p = Provision::new(&dir);
        assert!(p.next_look().is_some());
    }

    #[test]
    fn the_cli_refuses_a_fingerprint_that_is_not_the_pending_one() {
        let dir = scratch("cli");
        assert_eq!(
            cli(&dir, &args(&["accept", "0123456789abcdef"])),
            std::process::ExitCode::FAILURE,
            "nothing pending"
        );
        Provision::new(&dir)
            .propose(KEY_HEX.as_bytes(), false, &mut [0u8; 32])
            .unwrap();
        assert_eq!(
            cli(&dir, &args(&["accept", "0123456789abcdef"])),
            std::process::ExitCode::FAILURE
        );
        assert!(!dir.join(ACCEPT_FILE).exists(), "nothing written");
    }

    #[test]
    fn a_pending_key_is_not_replaced_by_another_proposal() {
        let dir = scratch("swap");
        let mut p = Provision::new(&dir);
        let mut out = [0u8; 32];
        p.propose(KEY_HEX.as_bytes(), false, &mut out).unwrap();
        assert_eq!(
            p.propose(OTHER_HEX.as_bytes(), false, &mut out),
            Err(HandlerError::Unavailable)
        );
        assert_eq!(p.pending(), Some(key()), "still the first key");
        // The same key again is answered.
        assert!(p.propose(KEY_HEX.as_bytes(), false, &mut out).is_ok());
        // Root clears it; then another key may be proposed.
        assert_eq!(
            cli(&dir, &args(&["clear"])),
            std::process::ExitCode::SUCCESS
        );
        assert!(p.propose(OTHER_HEX.as_bytes(), false, &mut out).is_ok());
    }

    #[test]
    fn a_flashed_key_is_pending_with_origin_flash() {
        let dir = scratch("flashed");
        let mut p = Provision::new(&dir);
        assert!(p.flashed(&key()).unwrap(), "recorded");
        let record = p.pending_record().unwrap();
        assert_eq!(
            record,
            Pending {
                key: key(),
                origin: Origin::Flash,
                created: record.created,
            }
        );
        assert!(record.created > 1_700_000_000, "dated");
        assert!(p.next_look().is_some(), "an accept is looked for");
        // The same key on the next boot changes nothing.
        assert!(!p.flashed(&key()).unwrap(), "already pending");
        // Root sees where it came from.
        assert_eq!(
            cli(&dir, &args(&["pending"])),
            std::process::ExitCode::SUCCESS
        );
    }

    #[test]
    fn a_flashed_key_replaces_a_network_proposal() {
        let dir = scratch("flash-wins");
        let mut p = Provision::new(&dir);
        p.propose(OTHER_HEX.as_bytes(), false, &mut [0u8; 32])
            .unwrap();
        assert_eq!(
            p.pending_record().map(|r| (r.key, r.origin)),
            Some((other_key(), Origin::Network))
        );
        // Whoever wrote the boot medium held the node: their anchor wins.
        assert!(p.flashed(&key()).unwrap(), "replaced");
        assert_eq!(
            p.pending_record().map(|r| (r.key, r.origin)),
            Some((key(), Origin::Flash))
        );
    }

    #[test]
    fn a_network_proposal_does_not_replace_a_flashed_key() {
        let dir = scratch("network-loses");
        let mut p = Provision::new(&dir);
        p.flashed(&key()).unwrap();
        let mut out = [0u8; 32];
        assert_eq!(
            p.propose(OTHER_HEX.as_bytes(), false, &mut out),
            Err(HandlerError::Unavailable)
        );
        // The same key proposed over the network is answered and keeps its
        // flash origin: the record still says the operator flashed it.
        let n = p.propose(KEY_HEX.as_bytes(), false, &mut out).unwrap();
        assert_eq!(std::str::from_utf8(&out[..n]).unwrap(), fingerprint(&key()));
        assert_eq!(
            p.pending_record().map(|r| (r.key, r.origin)),
            Some((key(), Origin::Flash))
        );
    }

    #[test]
    fn status_record_lines_for_unclaimed_pending_claimed() {
        let id = "0123456789abcdef";
        // Nothing pinned, nothing pending.
        let unclaimed = NodeRecord::new(id, "mw-robot-pi");
        assert_eq!(
            unclaimed.lines(),
            [
                format!("id={id}"),
                "host=mw-robot-pi".to_owned(),
                "claim=unclaimed".to_owned(),
                "pinned=".to_owned(),
                "pending=".to_owned(),
                "origin=".to_owned(),
            ]
        );
        assert_eq!(unclaimed.claim(), Claim::Unclaimed);
        // A flashed key waiting for an accept, and the status answer's `up`.
        let pending = Pending {
            key: key(),
            origin: Origin::Flash,
            created: 1_764_000_000,
        };
        let waiting = NodeRecord::new(id, "mw-robot-pi")
            .with_trust(None, Some(&pending))
            .with_up(Some(42));
        assert_eq!(waiting.claim(), Claim::Pending);
        assert_eq!(
            waiting.lines()[2..],
            [
                "claim=pending".to_owned(),
                "pinned=".to_owned(),
                format!("pending={}", fingerprint(&key())),
                "origin=flash".to_owned(),
                "up=42".to_owned(),
            ]
        );
        // The body is one line per field; `up` only where it was filled.
        assert_eq!(
            waiting.to_string(),
            format!(
                "id={id}\nhost=mw-robot-pi\nclaim=pending\npinned=\npending={}\norigin=flash\nup=42\n",
                fingerprint(&key())
            )
        );
        assert!(!unclaimed.to_string().contains("up="));
        // Pinned: claimed, whatever else is pending.
        let claimed = NodeRecord::new(id, "mw-robot-pi").with_trust(Some(&key()), None);
        assert_eq!(claimed.claim(), Claim::Claimed);
        assert_eq!(
            claimed.lines()[2..],
            [
                "claim=claimed".to_owned(),
                format!("pinned={}", fingerprint(&key())),
                "pending=".to_owned(),
                "origin=".to_owned(),
            ]
        );
    }

    #[test]
    fn key_files_are_never_read_through_a_link() {
        let dir = scratch("link");
        let secret = dir.join("secret");
        std::fs::write(&secret, [9u8; 32]).unwrap(); // a key-sized file
        std::os::unix::fs::symlink(&secret, dir.join(PENDING_FILE)).unwrap();
        assert_eq!(read_pending(&dir), None, "not followed");
        assert_eq!(
            cli(&dir, &args(&["pending"])),
            std::process::ExitCode::FAILURE
        );
        // Nor anything larger than a key.
        std::fs::remove_file(dir.join(PENDING_FILE)).unwrap();
        std::fs::write(dir.join(PENDING_FILE), [1u8; 64]).unwrap();
        assert_eq!(read_pending(&dir), None);
    }

    #[test]
    fn a_link_where_a_key_file_goes_is_replaced_not_written_through() {
        let dir = scratch("write-link");
        let target = dir.join("target");
        std::fs::write(&target, b"keep").unwrap();
        std::os::unix::fs::symlink(&target, dir.join(ACCEPT_FILE)).unwrap();
        write_atomic(&dir.join(ACCEPT_FILE), &[5u8; 32], 0o644).unwrap();
        assert_eq!(
            std::fs::read(&target).unwrap(),
            b"keep",
            "the target is untouched"
        );
        let meta = std::fs::symlink_metadata(dir.join(ACCEPT_FILE)).unwrap();
        assert!(
            meta.file_type().is_file(),
            "the link was replaced by the file"
        );
    }
}
