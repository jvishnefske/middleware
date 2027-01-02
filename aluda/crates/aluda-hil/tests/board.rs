//! `aluda deploy --port`: a board on a USB serial cable (`aluda_hil::board`).
//!
//! Three layers, none of which needs a board:
//!
//! * the pure decisions — what to do about the board's trust record, which
//!   version to sign, what each progress line and each failure says;
//! * the `mwctl` verb sequence of steps 1–3, pinned against a stand-in
//!   `mwctl` (a shell script that records its argv and keeps a trust
//!   record in a file), for an unclaimed board, a board already pinned to
//!   this key, and a board pinned to another;
//! * the whole command end to end against the C5 rig's node, with the
//!   rig's PTY standing in for the cable. A PTY has no baud rate, so this
//!   proves the sequence and the plant loop over `open_tty`, **not** the
//!   timing over a real 115200-baud line (module docs of `board`).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};

use aluda_hil::board::{
    self, BOARD_BAUD, BOARD_TRANSPORT, SerialDeploy, TrustStep, abi_mismatch, chip_of,
    deploy_steps, last_version, next_version, step_line, trust_step,
};
use aluda_hil::component::{ComponentDeploy, Target, deploy_component, deploy_over_cable};
use aluda_hil::ctl::{self, Ctl, Signer, parse_trust};
use aluda_hil::link::CtlLink;
use aluda_hil::serial::PlantLink;
use aluda_hil::{HilError, MiddlewareTools, PlantTransport as _, Rig};

#[path = "support/host.rs"]
mod host;

/// What `mwctl trust info` prints (`mwctl::report::format_trust`).
const UNCLAIMED: &str =
    "trust:            unclaimed (any upload is accepted; the first claim pins a key)\n";
const OURS: &str = "5f0c2a6d9d3b1e4477aa00112233445566778899aabbccddeeff001122334455";
const THEIRS: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";

fn claimed(public: &str, last: u64) -> String {
    format!(
        "trust:            claimed\nlast version:     {last}\npinned key:       {public} (ed25519)\n"
    )
}

/// AL-BRD-03. Step 2 is decided by what the board says and what the key
/// file is: claim an unclaimed board (making the key only when there is no
/// file), go on when it has pinned this key, and stop — never claim, never
/// overwrite — when it has pinned another.
#[test]
fn board_trust_step_is_decided_by_the_boards_own_record() {
    let unclaimed = parse_trust(UNCLAIMED).unwrap();
    assert_eq!(
        trust_step(&unclaimed, None),
        TrustStep::Claim { create_key: true }
    );
    assert_eq!(
        trust_step(&unclaimed, Some(OURS)),
        TrustStep::Claim { create_key: false }
    );

    let ours = parse_trust(&claimed(OURS, 7)).unwrap();
    // `mwctl key pub` ends its line; hex case is not significant.
    assert_eq!(
        trust_step(&ours, Some(&format!("{OURS}\n"))),
        TrustStep::AlreadyOurs
    );
    assert_eq!(
        trust_step(&ours, Some(&OURS.to_ascii_uppercase())),
        TrustStep::AlreadyOurs
    );

    let pinned = format!("{OURS} (ed25519)");
    // Another key, a missing key file, and a key that is only a prefix of
    // the pinned one are all "not ours".
    assert_eq!(
        trust_step(&ours, Some(THEIRS)),
        TrustStep::Elsewhere {
            pinned: pinned.clone()
        }
    );
    assert_eq!(
        trust_step(&ours, None),
        TrustStep::Elsewhere {
            pinned: pinned.clone()
        }
    );
    assert_eq!(
        trust_step(&ours, Some(&OURS[..16])),
        TrustStep::Elsewhere {
            pinned: pinned.clone()
        }
    );
    assert_eq!(trust_step(&ours, Some("")), TrustStep::Elsewhere { pinned });

    // The signed version always exceeds the board's last one.
    assert_eq!(last_version(&claimed(OURS, 41)), Some(41));
    assert_eq!(last_version(UNCLAIMED), None);
    assert_eq!(next_version(100, None), 100);
    assert_eq!(next_version(100, Some(41)), 100);
    assert_eq!(next_version(100, Some(100)), 101);
    assert_eq!(next_version(100, Some(5000)), 5001);
}

/// AL-BRD-04. Every failure a board deploy can stop on names the next
/// command, and the progress lines are numbered out of five.
#[test]
fn board_messages_name_the_next_command() {
    assert_eq!(step_line(1, "board: x"), "[1/5] board: x");
    assert_eq!(step_line(5, "verdict: PASS"), "[5/5] verdict: PASS");

    let silent = HilError::BoardSilent {
        port: PathBuf::from("/dev/ttyUSB9"),
        detail: "no such device".to_owned(),
    }
    .to_string();
    for part in [
        "/dev/ttyUSB9",
        "no such device",
        "just discover usb",
        "still be",
    ] {
        assert!(silent.contains(part), "no {part:?} in: {silent}");
    }

    let elsewhere = HilError::PinnedElsewhere {
        port: PathBuf::from("/dev/ttyUSB1"),
        pinned: format!("{THEIRS} (ed25519)"),
        signer: "/home/op/payload.key".to_owned(),
    }
    .to_string();
    for part in [
        "/dev/ttyUSB1",
        THEIRS,
        "/home/op/payload.key",
        "--key",
        "--pkcs11",
        "MW_SIGNER",
        "mwctl key pub",
        "mwctl signer",
        "just provision erase",
    ] {
        assert!(elsewhere.contains(part), "no {part:?} in: {elsewhere}");
    }

    // What step 1 reads out of `mwctl info`.
    let info = "chip:             linux-aarch64\nABI:              v10\n";
    assert_eq!(chip_of(info), "linux-aarch64");
    assert_eq!(chip_of("node: x\n"), "unknown chip");
    assert_eq!(abi_mismatch(info), None);
    assert_eq!(
        abi_mismatch("ABI:              v9 (mwctl expects v10)\n"),
        Some("v9 (mwctl expects v10)")
    );

    // The line settings the plant loop puts on the port, and the rate.
    assert_eq!(BOARD_BAUD, 115_200);
    assert_eq!(
        aluda_hil::serial::stty_args(Path::new("/dev/ttyUSB1"), BOARD_BAUD),
        vec!["-F", "/dev/ttyUSB1", "115200", "raw", "-echo", "clocal"]
    );
}

/// See `tests/deploy.rs` `exec_stub_lock`: `ETXTBSY` between a thread
/// writing a stand-in and a thread forking.
fn exec_stub_lock() -> MutexGuard<'static, ()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

const NODE: &str = "3d7c6d3c1795cd3f";
const IMAGE_SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

/// A stand-in board: `<dir>/mwctl` records its argv in `<dir>/argv`, keeps
/// the trust record in `<dir>/trust` (what `trust info` prints; `trust
/// claim` rewrites it as pinned to [`OURS`]), makes the key file on `key
/// new`, and answers `key pub` with [`OURS`]. `signer` prints
/// `<dir>/signer.out` when there is one (a configured default signer),
/// answers as an `mwctl` that predates the command when there is a
/// `<dir>/signer.old`, as one whose named key file is missing when there
/// is a `<dir>/signer.bad`, and otherwise fails as `mwctl` does with no signer
/// configured. Also a `<dir>/images` root with a `default` set and a
/// `<dir>/port` to stand for the device node.
fn fake_board(what: &str, trust: &str) -> (PathBuf, Ctl, SerialDeploy) {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    let dir = std::env::temp_dir().join(format!(
        "aluda-board-{what}-{}-{nanos:09}",
        std::process::id()
    ));
    std::fs::create_dir_all(dir.join("images/default")).unwrap();
    std::fs::write(dir.join("images/default/payload.wasm"), b"\0asm").unwrap();
    std::fs::write(dir.join("trust"), trust).unwrap();
    std::fs::write(dir.join("port"), b"").unwrap();
    let d = dir.display();
    let script = format!(
        "#!/bin/sh\n\
         printf '%s\\n' \"$*\" >> {d}/argv\n\
         case \"$*\" in\n\
         \x20 signer) if [ -f {d}/signer.out ]; then cat {d}/signer.out; exit 0; fi\n\
         \x20   if [ -f {d}/signer.old ]; then echo \"mwctl: unknown command 'signer'\" >&2; exit 2; fi\n\
         \x20   if [ -f {d}/signer.bad ]; then echo 'mwctl: /k/gone.key: No such file or directory (os error 2)' >&2; exit 5; fi\n\
         \x20   echo 'mwctl: no signer is named: set MW_SIGNER (pkcs11:<LABEL> or a key file), or put signer = pkcs11:<LABEL> in {d}/config.toml; --key/--pkcs11 name one for one command' >&2; exit 1 ;;\n\
         \x20 'key new '*) : > \"$3\"; echo {OURS} ;;\n\
         \x20 'key pub '*) echo {OURS} ;;\n\
         \x20 *' trust info') cat {d}/trust ;;\n\
         \x20 *' trust claim'*) printf 'trust:            claimed\\nlast version:     0\\n\
         pinned key:       {OURS} (ed25519)\\n' > {d}/trust ;;\n\
         \x20 *' binding') printf 'image:   {IMAGE_SHA}\\nversion: 1\\n' ;;\n\
         \x20 *' info') printf 'chip:             linux-aarch64\\nfirmware:         26.11.21\\n\
         node:             {NODE}\\nABI:              v10\\npayload status:   running\\n' ;;\n\
         esac\n\
         exit 0\n"
    );
    let mwctl = dir.join("mwctl");
    std::fs::write(&mwctl, script).unwrap();
    use std::os::unix::fs::PermissionsExt as _;
    let mut perms = std::fs::metadata(&mwctl).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&mwctl, perms).unwrap();

    let port = dir.join("port");
    let ctl = Ctl::new(mwctl, CtlLink::serial(&port), None);
    let opts = SerialDeploy {
        port,
        signer: Signer::KeyFile(dir.join("keys/payload.key")),
        scenario: "tc1_nominal".to_owned(),
        images: Some(dir.join("images")),
        evidence_out: None,
    };
    (dir, ctl, opts)
}

/// The key file a stand-in deploy signs with.
fn key_of(opts: &SerialDeploy) -> PathBuf {
    match &opts.signer {
        Signer::KeyFile(path) => path.clone(),
        other => panic!("not a key file: {other:?}"),
    }
}

fn recorded(dir: &Path) -> Vec<String> {
    std::fs::read_to_string(dir.join("argv"))
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect()
}

/// The signed version in a recorded `bind`/`upload` line.
fn version_in(line: &str) -> u64 {
    let mut words = line.split_whitespace();
    words.find(|w| *w == "--version");
    words
        .next()
        .and_then(|v| v.parse().ok())
        .expect("--version N")
}

/// AL-BRD-05. Steps 1–3 on an unclaimed board with no key file: `info`,
/// `trust info`, `key new`, `trust claim`, `trust info`, then exactly the
/// C5 `bind` and `upload --start`, each on `--port <tty> --timeout 2000`,
/// with three progress lines.
#[test]
fn board_deploy_claims_an_unclaimed_board_then_uploads() {
    let _exec = exec_stub_lock();
    let (dir, ctl, opts) = fake_board("fresh", UNCLAIMED);
    let mut lines = Vec::new();
    let mut say = |l: &str| lines.push(l.to_owned());
    let d = deploy_steps(&ctl, &opts, &mut say).expect("steps 1-3");

    let port = format!("--port {} --timeout 2000", opts.port.display());
    let key = ctl::path_str(&key_of(&opts));
    let wasm = ctl::path_str(&dir.join("images/default/payload.wasm"));
    let got = recorded(&dir);
    let v = d.version;
    assert_eq!(
        got,
        vec![
            format!("{port} info"),
            format!("{port} trust info"),
            format!("key new {key}"),
            format!("{port} trust claim --key {key}"),
            format!("{port} trust info"),
            format!("{port} info"),
            format!(
                "{port} bind {wasm} pose=key:robot/pose goal=key:robot/goal \
                 wheels=key:robot/wheels --key {key} --version {v}"
            ),
            format!("{port} upload {wasm} --key {key} --version {v} --start"),
            format!("{port} info"),
            format!("{port} binding"),
        ]
    );
    // The key's directory was made for it, and the file exists.
    assert!(key_of(&opts).is_file());
    assert!(d.trust.claimed);
    assert_eq!(d.info.node_id, NODE);
    assert_eq!(d.confirmed_sha256.as_deref(), Some(IMAGE_SHA));
    // The stand-in's record says last version 0, so the clock decides.
    assert!(v > 1_700_000_000, "version {v} is not the Unix time");

    assert_eq!(lines.len(), 3, "{lines:?}");
    assert_eq!(
        lines[0],
        format!(
            "[1/5] board: linux-aarch64 node {NODE} ABI v10 on {}",
            opts.port.display()
        )
    );
    assert_eq!(
        lines[1],
        format!("[2/5] trust: was unclaimed; made a new key and pinned it ({key})")
    );
    assert!(
        lines[2].starts_with("[3/5] payload: image set default (sha256 "),
        "{}",
        lines[2]
    );
    assert!(
        lines[2].ends_with(&format!("bound, uploaded and running, signed version {v}")),
        "{}",
        lines[2]
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// AL-BRD-06. A board that has already pinned this key is not claimed
/// again and the key file is not touched, and the signed version exceeds
/// the board's last one even when that is ahead of the clock; a board
/// pinned to another key stops before anything is bound or uploaded; a
/// port that is not there stops before `mwctl` is run at all.
#[test]
fn board_deploy_never_reclaims_and_stops_on_a_foreign_key() {
    let _exec = exec_stub_lock();

    // ---- already ours, and last deployed "in the future".
    let far = 9_000_000_000_u64;
    let (dir, ctl, opts) = fake_board("ours", &claimed(OURS, far));
    let key = key_of(&opts);
    std::fs::create_dir_all(key.parent().unwrap()).unwrap();
    std::fs::write(&key, b"seed").unwrap();
    let mut lines = Vec::new();
    let mut say = |l: &str| lines.push(l.to_owned());
    let d = deploy_steps(&ctl, &opts, &mut say).expect("steps 1-3");
    let got = recorded(&dir);
    assert!(
        !got.iter()
            .any(|l| l.contains("trust claim") || l.starts_with("key new")),
        "{got:?}"
    );
    assert_eq!(std::fs::read(&key).unwrap(), b"seed");
    assert_eq!(d.version, far + 1);
    let upload = got.iter().find(|l| l.contains(" upload ")).expect("upload");
    assert_eq!(version_in(upload), far + 1);
    assert!(
        lines[1].starts_with("[2/5] trust: already pinned to this key"),
        "{}",
        lines[1]
    );
    let _ = std::fs::remove_dir_all(&dir);

    // ---- pinned to another key.
    let (dir, ctl, opts) = fake_board("theirs", &claimed(THEIRS, 3));
    let mut lines = Vec::new();
    let mut say = |l: &str| lines.push(l.to_owned());
    let err = deploy_steps(&ctl, &opts, &mut say).expect_err("a foreign key");
    assert!(
        matches!(&err, HilError::PinnedElsewhere { pinned, .. } if pinned.starts_with(THEIRS)),
        "{err:?}"
    );
    let got = recorded(&dir);
    assert!(
        !got.iter().any(|l| l.contains("trust claim")
            || l.starts_with("key new")
            || l.contains(" bind ")
            || l.contains(" upload ")),
        "{got:?}"
    );
    // No key was made to sign with a board that would refuse it.
    assert!(!key_of(&opts).exists());
    assert_eq!(lines.len(), 1, "only step 1 completed: {lines:?}");
    let _ = std::fs::remove_dir_all(&dir);

    // ---- no such port.
    let (dir, ctl, mut opts) = fake_board("absent", UNCLAIMED);
    opts.port = dir.join("no-such-port");
    let mut none = |_: &str| {};
    let err = deploy_steps(&ctl, &opts, &mut none).expect_err("an absent port");
    assert!(matches!(err, HilError::BoardSilent { .. }), "{err:?}");
    assert!(recorded(&dir).is_empty(), "mwctl ran for an absent port");
    let _ = std::fs::remove_dir_all(&dir);
}

/// What a configured `mwctl signer` prints: the signer in effect, where
/// it came from, and its public key.
fn configured_signer(public: &str) -> String {
    format!(
        "signer:     pkcs11:ops-signer\nfrom:       MW_SIGNER\nkind:       ed25519\n\
         public key: {public}\n"
    )
}

/// AL-SGN-02. With no `--key` and no `--pkcs11`, the deploy asks
/// `mwctl signer` first and, when there is none — or the `mwctl` is too
/// old to say — refuses before it reaches the board, naming the remedy.
/// The mesh form shares the check (`ctl::signer_facts`), which runs
/// there before the node is queried.
#[test]
fn deploy_without_a_signer_refuses_before_reaching_the_node() {
    let _exec = exec_stub_lock();

    // ---- none configured.
    let (dir, ctl, mut opts) = fake_board("nosigner", UNCLAIMED);
    opts.signer = Signer::MwctlDefault;
    let mut lines = Vec::new();
    let mut say = |l: &str| lines.push(l.to_owned());
    let err = deploy_steps(&ctl, &opts, &mut say).expect_err("no signer");
    assert!(matches!(err, HilError::NoSigner(_)), "{err:?}");
    let text = err.to_string();
    assert!(
        text.starts_with(
            "no payload signer: set MW_SIGNER=pkcs11:<LABEL> (or a key file), or pass \
             --key/--pkcs11"
        ),
        "{text}"
    );
    // mwctl's own words ride along.
    assert!(text.contains("mwctl: no signer is named"), "{text}");
    assert_eq!(recorded(&dir), vec!["signer".to_owned()]);
    assert!(lines.is_empty(), "{lines:?}");

    // ---- an mwctl that predates `signer`.
    std::fs::remove_file(dir.join("argv")).unwrap();
    std::fs::write(dir.join("signer.old"), b"").unwrap();
    let err = deploy_steps(&ctl, &opts, &mut |_: &str| {}).expect_err("an old mwctl");
    assert!(matches!(err, HilError::SignerUnsupported(_)), "{err:?}");
    let text = err.to_string();
    for part in [
        "too old",
        "no `signer` command",
        "--key <KEYFILE>",
        "--pkcs11 <LABEL>",
        "cargo build -p mwctl",
    ] {
        assert!(text.contains(part), "no {part:?} in: {text}");
    }
    assert_eq!(recorded(&dir), vec!["signer".to_owned()]);

    // ---- a signer that is named but cannot be opened is not "no signer":
    // mwctl's own failure (status 5, the missing file) is reported as is.
    std::fs::remove_file(dir.join("argv")).unwrap();
    std::fs::remove_file(dir.join("signer.old")).unwrap();
    std::fs::write(dir.join("signer.bad"), b"").unwrap();
    let err = deploy_steps(&ctl, &opts, &mut |_: &str| {}).expect_err("a broken signer");
    assert!(matches!(err, HilError::Mwctl { .. }), "{err:?}");
    let text = err.to_string();
    assert!(text.contains("/k/gone.key: No such file"), "{text}");
    assert!(!text.contains("no payload signer"), "{text}");
    assert_eq!(recorded(&dir), vec!["signer".to_owned()]);
    std::fs::remove_file(dir.join("signer.bad")).unwrap();
    std::fs::write(dir.join("signer.old"), b"").unwrap();

    // ---- the same check on the mesh link: `signer` is a local command, so
    // no link prefix, and nothing is asked of the node.
    std::fs::remove_file(dir.join("argv")).unwrap();
    std::fs::remove_file(dir.join("signer.old")).unwrap();
    let mwctl = dir.join("mwctl");
    let mesh = Ctl::new(
        mwctl,
        CtlLink::mesh("tls/router.example.com:7447", &dir, "0a1b2c3d4e5f6071"),
        None,
    );
    let err = ctl::signer_facts(&mesh, &Signer::MwctlDefault).expect_err("no signer");
    assert!(matches!(err, HilError::NoSigner(_)), "{err:?}");
    assert_eq!(recorded(&dir), vec!["signer".to_owned()]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// AL-SGN-03. With the default signer, no key flag reaches any `mwctl`
/// verb — the claim, the bind and the upload are signed by whatever
/// `mwctl` resolves — and the trust step compares the board's pinned key
/// with the public key `mwctl signer` reported. Nothing is made: a key
/// is only ever created for a `--key` file that does not exist.
#[test]
fn board_deploy_with_the_default_signer_passes_no_key_flag() {
    let _exec = exec_stub_lock();

    // ---- unclaimed: claimed with the default signer.
    let (dir, ctl, mut opts) = fake_board("default", UNCLAIMED);
    opts.signer = Signer::MwctlDefault;
    std::fs::write(dir.join("signer.out"), configured_signer(OURS)).unwrap();
    let mut lines = Vec::new();
    let mut say = |l: &str| lines.push(l.to_owned());
    let d = deploy_steps(&ctl, &opts, &mut say).expect("steps 1-3");

    let port = format!("--port {} --timeout 2000", opts.port.display());
    let wasm = ctl::path_str(&dir.join("images/default/payload.wasm"));
    let v = d.version;
    assert_eq!(
        recorded(&dir),
        vec![
            "signer".to_owned(),
            format!("{port} info"),
            format!("{port} trust info"),
            format!("{port} trust claim"),
            format!("{port} trust info"),
            format!("{port} info"),
            format!(
                "{port} bind {wasm} pose=key:robot/pose goal=key:robot/goal \
                 wheels=key:robot/wheels --version {v}"
            ),
            format!("{port} upload {wasm} --version {v} --start"),
            format!("{port} info"),
            format!("{port} binding"),
        ]
    );
    assert_eq!(d.signer.source, "mwctl default signer");
    assert_eq!(d.signer.named, "pkcs11:ops-signer");
    assert_eq!(d.signer.public_key.as_deref(), Some(OURS));
    assert_eq!(
        lines[1],
        "[2/5] trust: was unclaimed; pinned this key (mwctl default signer: \
         pkcs11:ops-signer)"
    );
    let _ = std::fs::remove_dir_all(&dir);

    // ---- claimed by the default signer's key: nothing to do.
    let (dir, ctl, mut opts) = fake_board("default-ours", &claimed(OURS, 3));
    opts.signer = Signer::MwctlDefault;
    std::fs::write(dir.join("signer.out"), configured_signer(OURS)).unwrap();
    let mut lines = Vec::new();
    let mut say = |l: &str| lines.push(l.to_owned());
    deploy_steps(&ctl, &opts, &mut say).expect("steps 1-3");
    assert!(
        lines[1].starts_with("[2/5] trust: already pinned to this key"),
        "{}",
        lines[1]
    );
    assert!(
        !recorded(&dir).iter().any(|l| l.contains("trust claim")),
        "re-claimed"
    );
    let _ = std::fs::remove_dir_all(&dir);

    // ---- claimed by another key: stop, and say which signer was tried.
    let (dir, ctl, mut opts) = fake_board("default-theirs", &claimed(THEIRS, 3));
    opts.signer = Signer::MwctlDefault;
    std::fs::write(dir.join("signer.out"), configured_signer(OURS)).unwrap();
    let err = deploy_steps(&ctl, &opts, &mut |_: &str| {}).expect_err("a foreign key");
    let text = err.to_string();
    assert!(text.contains("mwctl default signer"), "{text}");
    assert!(text.contains(THEIRS), "{text}");
    let _ = std::fs::remove_dir_all(&dir);

    // ---- `mwctl signer`'s output, as parsed.
    let report = ctl::parse_signer(&configured_signer(OURS));
    assert_eq!(report.named.as_deref(), Some("pkcs11:ops-signer"));
    assert_eq!(report.public_key.as_deref(), Some(OURS));
    // A bare hex line is still a public key; prose is not.
    let bare = ctl::parse_signer(&format!("/home/op/payload.key\n{OURS}\n"));
    assert_eq!(bare.named.as_deref(), Some("/home/op/payload.key"));
    assert_eq!(bare.public_key.as_deref(), Some(OURS));
    assert_eq!(ctl::parse_signer("signer: none\n").public_key, None);
}

/// AL-BRD-07. The whole command against a real `mw-posix-node`: the C5
/// rig's node, already claimed by the rig's key, reached through the rig's
/// PTY as if it were a cable. The board path redeploys, runs TC-1 through
/// `open_tty`, and writes a record that says it was a board run — under
/// its own name, beside the rig's and not over it.
#[test]
fn board_deploy_runs_tc1_over_a_serial_port() {
    // This test forks (socat, the node, mwctl, stty) while the stand-in
    // tests above write executables: the `ETXTBSY` overlap the lock is for.
    let _exec = exec_stub_lock();
    let tools = MiddlewareTools::resolve().expect("middleware checkout");
    tools.ensure_built().expect("middleware binaries");
    let root = aluda_hil::workspace_root();
    let images =
        aluda_sil::ensure_images(&root.join("target/aluda-hil/images")).expect("payload images");
    let scenario = aluda_sim::robot::reference_scenarios()
        .into_iter()
        .find(|s| s.name == "tc1_nominal")
        .expect("TC-1");
    let image_dir = aluda_sil::image_dir_for(&images, &scenario).expect("TC-1's image");

    // keep = true only so the rig's key outlives nothing: the directory is
    // removed below, after the board deploy has used the key.
    let mut rig = Rig::deploy(&image_dir, true).expect("the C5 rig");
    let opts = SerialDeploy {
        port: rig.host_pty.clone(),
        // The rig's throwaway key, named explicitly: a test owns its key
        // and never reaches for the operator's default signer.
        signer: Signer::KeyFile(rig.run_dir.join("dev.key")),
        scenario: "tc1_nominal".to_owned(),
        images: Some(images),
        evidence_out: Some(rig.run_dir.join("copy/evidence.json")),
    };
    let mut lines = Vec::new();
    let mut say = |l: &str| {
        eprintln!("{l}");
        lines.push(l.to_owned());
    };
    let outcome = board::deploy_serial(&opts, &mut say).expect("the board deploy");

    assert_eq!(lines.len(), 5, "{lines:?}");
    for (n, line) in lines.iter().enumerate() {
        assert!(line.starts_with(&format!("[{}/5] ", n + 1)), "{line}");
    }
    assert!(
        lines[1].contains("already pinned to this key"),
        "{}",
        lines[1]
    );
    let load = host::load_note();
    let hint = host::TIMING_HINT;
    assert!(lines[4].contains("verdict: PASS"), "{}; {load}", lines[4]);
    assert!(
        outcome.verdict.pass,
        "TC-1 over the PTY, C5 tolerances; {load}; {hint}"
    );
    assert_eq!(
        outcome.run.stats.wheels_received, 1500,
        "one wheels message per pose; {load}; {hint}"
    );
    assert_eq!(outcome.rung, "C5");

    let evidence = &outcome.evidence_paths[1];
    assert_eq!(
        evidence.file_name().and_then(|n| n.to_str()),
        Some("evidence-c5-board-tc1_nominal.json")
    );
    let v: serde_json::Value = std::fs::read_to_string(evidence)
        .expect("evidence file")
        .parse()
        .expect("evidence JSON");
    assert_eq!(v["transport"], BOARD_TRANSPORT);
    assert_eq!(v["rung"], "C5");
    assert_eq!(v["node_id"], rig.info.node_id.as_str());
    assert_eq!(v["trust"]["claimed"], true);
    assert_eq!(
        v["node"]["payload_sha256_confirmed"],
        v["image"]["payload_wasm_sha256"]
    );
    assert!(v.get("tolerances_c5").is_some());
    assert!(opts.evidence_out.as_ref().unwrap().is_file());

    rig.keep = false;
}

/// A stand-in `mwctl` in `dir` that runs the real one at `mwctl` with a
/// clean signer environment: no `MW_SIGNER` (nor the HIL's deprecated
/// aliases), an empty config directory, and `MW_SIGNER=<signer>` when one
/// is given. Each argv is appended to `<dir>/<name>.argv`.
fn real_mwctl_with(dir: &Path, name: &str, mwctl: &Path, signer: Option<&str>) -> PathBuf {
    let config = dir.join(format!("{name}.config"));
    std::fs::create_dir_all(&config).unwrap();
    let export = signer.map_or(String::new(), |s| format!("export MW_SIGNER='{s}'\n"));
    let script = format!(
        "#!/bin/sh\n\
         unset MW_SIGNER MW_HIL_KEY MW_HIL_PKCS11\n\
         export XDG_CONFIG_HOME='{}'\n\
         {export}\
         printf '%s\\n' \"$*\" >> '{}'\n\
         exec '{}' \"$@\"\n",
        config.display(),
        dir.join(format!("{name}.argv")).display(),
        mwctl.display(),
    );
    let path = dir.join(name);
    std::fs::write(&path, script).unwrap();
    use std::os::unix::fs::PermissionsExt as _;
    let mut perms = std::fs::metadata(&path).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&path, perms).unwrap();
    path
}

/// AL-SGN-06. The default signer against the **real** `mwctl` and a real
/// `mw-posix-node` (the C5 rig's, claimed with the rig's key): with
/// `MW_SIGNER=file:<that key>` and no flag, `mwctl signer` is parsed for
/// the key's public half, the board is found already pinned to it, and
/// the bind and upload carry no key flag yet are accepted, so `mwctl`
/// signed them with the signer it resolved itself. With nothing set, the
/// real `mwctl signer` refuses and the deploy stops before the node.
#[test]
fn board_deploy_signs_with_the_real_mwctl_default_signer() {
    let _exec = exec_stub_lock();
    let tools = MiddlewareTools::resolve().expect("middleware checkout");
    tools.ensure_built().expect("middleware binaries");
    let root = aluda_hil::workspace_root();
    let images =
        aluda_sil::ensure_images(&root.join("target/aluda-hil/images")).expect("payload images");
    let scenario = aluda_sim::robot::reference_scenarios()
        .into_iter()
        .find(|s| s.name == "tc1_nominal")
        .expect("TC-1");
    let image_dir = aluda_sil::image_dir_for(&images, &scenario).expect("TC-1's image");
    let mut rig = Rig::deploy(&image_dir, true).expect("the C5 rig");
    let key = rig.run_dir.join("dev.key");
    let opts = SerialDeploy {
        port: rig.host_pty.clone(),
        signer: Signer::MwctlDefault,
        scenario: "tc1_nominal".to_owned(),
        images: Some(images),
        evidence_out: None,
    };

    // ---- MW_SIGNER names the rig's key: no flag anywhere, and accepted.
    let named = format!("file:{}", key.display());
    let mwctl = real_mwctl_with(&rig.run_dir, "mwctl-env", &rig.tools.mwctl, Some(&named));
    let ctl = Ctl::new(mwctl, CtlLink::serial(&rig.host_pty), None);
    let mut lines = Vec::new();
    let mut say = |l: &str| lines.push(l.to_owned());
    let d = deploy_steps(&ctl, &opts, &mut say).expect("steps 1-3 with MW_SIGNER");
    let argv = std::fs::read_to_string(rig.run_dir.join("mwctl-env.argv")).unwrap();
    let argv: Vec<&str> = argv.lines().collect();
    assert_eq!(argv.first(), Some(&"signer"), "{argv:?}");
    assert!(argv.iter().any(|l| l.contains(" bind ")), "{argv:?}");
    assert!(argv.iter().any(|l| l.contains(" upload ")), "{argv:?}");
    assert!(
        argv.iter()
            .all(|l| !l.contains("--key") && !l.contains("--pkcs11")),
        "a key flag reached mwctl: {argv:?}"
    );
    assert_eq!(d.signer.source, "mwctl default signer");
    assert_eq!(d.signer.named, named);
    let public = d
        .signer
        .public_key
        .clone()
        .expect("mwctl signer's public key");
    let pinned = d
        .trust
        .pinned_key
        .clone()
        .expect("the rig claimed the node");
    assert!(
        pinned.contains(&public) || public.contains(&pinned),
        "pinned {pinned} vs signer {public}"
    );
    assert!(
        lines[1].contains("already pinned to this key"),
        "{}",
        lines[1]
    );
    assert!(
        d.confirmed_sha256.is_some(),
        "the board confirmed the image"
    );

    // ---- nothing set: the real mwctl says so and the node is not asked.
    let mwctl = real_mwctl_with(&rig.run_dir, "mwctl-none", &rig.tools.mwctl, None);
    let ctl = Ctl::new(mwctl, CtlLink::serial(&rig.host_pty), None);
    let err = deploy_steps(&ctl, &opts, &mut |_: &str| {}).expect_err("no signer");
    assert!(matches!(err, HilError::NoSigner(_)), "{err:?}");
    let text = err.to_string();
    assert!(
        text.starts_with(
            "no payload signer: set MW_SIGNER=pkcs11:<LABEL> (or a key file), or pass \
             --key/--pkcs11"
        ),
        "{text}"
    );
    assert!(text.contains("mwctl: no signer is named"), "{text}");
    assert_eq!(
        std::fs::read_to_string(rig.run_dir.join("mwctl-none.argv")).unwrap(),
        "signer\n"
    );

    rig.keep = false;
}

/// A component deploy against the stand-in board.
fn component_of(dir: &Path, opts: &SerialDeploy) -> ComponentDeploy {
    ComponentDeploy {
        target: Target::Port(opts.port.clone()),
        signer: opts.signer.clone(),
        wasm: dir.join("images/default/payload.wasm"),
        sha256: IMAGE_SHA.to_owned(),
        keys: vec![
            ("motor".to_owned(), "app/rig/motor".to_owned()),
            ("out".to_owned(), "app/rig/controller".to_owned()),
        ],
    }
}

/// AL-MDL-04. A component goes to a board by the same signed steps as the
/// reference robot: claim once, bind its own channels, upload, start, and
/// the board's answer is checked against the image that was sent.
#[test]
fn a_component_deploys_by_the_signed_steps() {
    let _exec = exec_stub_lock();
    let (dir, ctl, opts) = fake_board("component", UNCLAIMED);
    let component = component_of(&dir, &opts);
    let mut lines = Vec::new();
    let d = deploy_over_cable(&ctl, &opts.port, &component, &mut |l| {
        lines.push(l.to_owned());
    })
    .expect("the component deploy");

    let port = format!("--port {} --timeout 2000", opts.port.display());
    let key = ctl::path_str(&key_of(&opts));
    let wasm = ctl::path_str(&component.wasm);
    let v = d.version;
    assert_eq!(
        recorded(&dir),
        vec![
            format!("{port} info"),
            format!("{port} trust info"),
            format!("key new {key}"),
            format!("{port} trust claim --key {key}"),
            format!("{port} trust info"),
            format!(
                "{port} bind {wasm} motor=key:app/rig/motor out=key:app/rig/controller \
                 --key {key} --version {v}"
            ),
            format!("{port} upload {wasm} --key {key} --version {v} --start"),
            format!("{port} info"),
            format!("{port} binding"),
        ]
    );
    assert!(d.trust.claimed);
    assert_eq!(lines.len(), 3, "{lines:?}");
    for (n, line) in lines.iter().enumerate() {
        assert!(line.starts_with(&format!("[{}/3] ", n + 1)), "{line}");
    }

    // A board that reports another image is not a deploy.
    let other = ComponentDeploy {
        sha256: "bb".repeat(32),
        ..component
    };
    let err = deploy_over_cable(&ctl, &opts.port, &other, &mut |_| {}).unwrap_err();
    assert!(err.to_string().contains(IMAGE_SHA), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// AL-MDL-04. Nothing is asked of a board without a signer, and nothing is
/// sent to one that another key has claimed.
#[test]
fn a_component_deploy_stops_where_the_robots_does() {
    let _exec = exec_stub_lock();
    let (dir, ctl, opts) = fake_board("component-stop", &claimed(THEIRS, 7));
    let mut component = component_of(&dir, &opts);
    let stop = |c: &ComponentDeploy| deploy_over_cable(&ctl, &opts.port, c, &mut |_| {});
    component.signer = Signer::MwctlDefault;
    assert!(matches!(stop(&component), Err(HilError::NoSigner { .. })));
    assert_eq!(recorded(&dir), vec!["signer"]);
    std::fs::create_dir_all(dir.join("keys")).unwrap();
    std::fs::write(key_of(&opts), b"").unwrap();
    component.signer = opts.signer.clone();
    assert!(matches!(
        stop(&component),
        Err(HilError::PinnedElsewhere { .. })
    ));
    assert!(!recorded(&dir).iter().any(|l| l.contains(" upload ")));
    let _ = std::fs::remove_dir_all(&dir);
}

const COUNTER: &str = r#"
schema_version = 1
name = "rig"
[[components]]
name = "world"
kind = "plant"
outputs = [{ name = "x" }, { name = "y" }]
equations = """
x = 1
y = 2
"""
[[components]]
name = "node"
kind = "controller"
sample_ms = 10
inputs = [{ name = "y" }, { name = "x" }]
outputs = [{ name = "n" }, { name = "s" }]
equations = """
state k = 0
state sum = 0
next k = k + 1
next sum = 0.9 * sum + sin(x) / y
n = k
s = sum
"""
[[connections]]
from = "world.x"
to = "node.x"
[[connections]]
from = "world.y"
to = "node.y"
[[scenarios]]
name = "ten_seconds"
t_end_s = 10.0
"#;

/// AL-MDL-05. The whole way on a real `mw-posix-node`: a component written
/// in equations is compiled, signed, uploaded and started, takes its
/// inputs over the link, and answers with the numbers of its simulation,
/// bit for bit.
#[test]
fn a_component_runs_on_a_node_and_computes_its_equations() {
    let _exec = exec_stub_lock();
    let images =
        aluda_sil::ensure_images(&aluda_hil::workspace_root().join("target/aluda-hil/images"))
            .expect("payload images");
    let scenario = aluda_sim::robot::reference_scenarios().remove(0);
    let image_dir = aluda_sil::image_dir_for(&images, &scenario).expect("an image");
    let mut rig = Rig::deploy(&image_dir, true).expect("the C5 rig");

    let model = aluda_model::parse(COUNTER).expect("the model");
    let system = aluda_ir::system::build(&model).0.expect("the system");
    let image = aluda_lower::lower(&system, "node", &[]).expect("the image");
    let wasm = rig.run_dir.join("component.wasm");
    std::fs::write(&wasm, &image.wasm).unwrap();
    let opts = ComponentDeploy {
        target: Target::Port(rig.host_pty.clone()),
        signer: Signer::KeyFile(rig.run_dir.join("dev.key")),
        wasm,
        sha256: image.sha256_hex(),
        keys: image
            .keys()
            .iter()
            .map(|(c, k)| ((*c).to_owned(), (*k).to_owned()))
            .collect(),
    };
    deploy_component(&opts, &mut |l| eprintln!("{l}")).expect("the component deploy");

    let mut link = PlantLink::open(&rig.host_pty, "app/rig/node").unwrap();
    link.publish_f64s("app/rig/world", &[1.0, 2.0]).unwrap();
    let until = std::time::Instant::now() + std::time::Duration::from_secs(1);
    let got = link.wheels_until(until).unwrap();
    assert!(got.len() > 20, "{} messages in a second", got.len());
    let mut expected = Vec::new();
    let run = aluda_sim::system::run_watched(&system, &system.cases[0], &mut |s| {
        if system.units[s.unit].name == "node" {
            expected.push([s.outputs[s.unit][0], s.outputs[s.unit][1]]);
        }
    });
    assert!(run.passed());
    for m in &got {
        let simulated = expected[m.wheels[0] as usize];
        assert_eq!(m.wheels.map(f64::to_bits), simulated.map(f64::to_bits));
    }
    assert!(got.windows(2).all(|w| w[1].wheels[0] > w[0].wheels[0]));
    rig.keep = false;
}
