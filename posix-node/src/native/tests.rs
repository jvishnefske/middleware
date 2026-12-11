//! The native payload host on a real directory, with real child processes
//! (`/bin/sh` scripts: the node runs whatever executable the pinned key
//! released).

use super::*;
use middleware::loader::release::{RELEASE_MESSAGE_MAX, SoftwareCert, release_message};
use middleware::loader::trust::{PublicKey, Signature, control_message};
use middleware::native::keys;

const CHIP: &str = "linux-test";
const NODE: SenderId = SenderId([9, 8, 7, 6, 5, 4, 3, 2]);
const SEED: [u8; 32] = [7; 32];
const OTHER: [u8; 32] = [8; 32];

/// A state directory of this test's own, removed when it is dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new(name: &str) -> Self {
        let d = std::env::temp_dir().join(format!("mw-native-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        Scratch(d)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn quick() -> NativeConfig {
    NativeConfig {
        capacity: MIN_CAPACITY,
        env: passed_env(&["EXTRA".to_owned(), "ABSENT".to_owned()], |k| match k {
            "PATH" => std::env::var_os("PATH"),
            "EXTRA" => Some("from the node".into()),
            _ => None,
        }),
        stop_grace: Duration::from_millis(400),
        request_timeout: Duration::from_millis(300),
        restart_wait: (Duration::from_millis(40), Duration::from_millis(160)),
    }
}

fn open(s: &Scratch) -> NativeHost {
    NativeHost::open(&s.0, quick(), CHIP, NODE).expect("open")
}

fn claimed_by(seed: &[u8; 32]) -> TrustState {
    TrustState::Claimed {
        key: PublicKey::Ed25519(
            ed25519_dalek::SigningKey::from_bytes(seed)
                .verifying_key()
                .to_bytes(),
        ),
        min_version: Version(0),
    }
}

fn claimed() -> TrustState {
    claimed_by(&SEED)
}

fn sha(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

fn cert(image: &[u8], version: u32) -> SoftwareCert<'static> {
    SoftwareCert {
        kind: CertKind::Native,
        target: CHIP,
        channel: "push",
        version: Version(version),
        len: image.len() as u32,
        sha256: sha(image),
    }
}

/// `[cert][sig]` for `cert`, signed by `seed`.
fn signed(seed: &[u8; 32], cert: &SoftwareCert<'_>) -> Vec<u8> {
    use ed25519_dalek::Signer;
    let mut buf = [0u8; RELEASE_MESSAGE_MAX];
    let msg = release_message(cert, &mut buf).unwrap();
    let sig = ed25519_dalek::SigningKey::from_bytes(seed)
        .sign(msg)
        .to_bytes();
    let sc = SignedCert {
        cert: *cert,
        signature: Signature(sig),
    };
    let mut out = vec![0u8; COMMIT_BODY_MAX];
    let n = sc.encode(&mut out).unwrap();
    out.truncate(n);
    out
}

fn control(seed: &[u8; 32], op: ControlOp, counter: u64) -> Vec<u8> {
    use ed25519_dalek::Signer;
    let msg = control_message(
        op,
        &crate::os::control_target(NODE),
        ControlCounter(counter),
    );
    let sig = ed25519_dalek::SigningKey::from_bytes(seed)
        .sign(&msg)
        .to_bytes();
    SignedControl {
        counter: ControlCounter(counter),
        signature: Signature(sig),
    }
    .encode()
    .to_vec()
}

/// One request over the local serial port.
fn call(
    h: &mut NativeHost,
    key: Key<'static>,
    body: &[u8],
    trust: Option<&TrustState>,
) -> Result<Vec<u8>, HandlerError> {
    call_on(h, key, body, trust, false)
}

fn call_on(
    h: &mut NativeHost,
    key: Key<'static>,
    body: &[u8],
    trust: Option<&TrustState>,
    network: bool,
) -> Result<Vec<u8>, HandlerError> {
    let mut out = [0u8; 64];
    h.handle(key, body, trust, network, &mut out)
        .map(|n| out[..n].to_vec())
}

fn info(h: &mut NativeHost) -> NativeInfo {
    NativeInfo::decode(&call(h, keys::INFO, &[], None).expect("info")).expect("decodes")
}

fn begin_body(image: &[u8], version: u32) -> Vec<u8> {
    let mut b = vec![0u8; 40];
    let n = Command::Begin {
        len: image.len() as u32,
        version: Version(version),
        sha256: sha(image),
    }
    .encode_body(&mut b)
    .unwrap();
    b.truncate(n);
    b
}

fn chunk_body(offset: u32, data: &[u8]) -> Vec<u8> {
    let mut b = offset.to_le_bytes().to_vec();
    b.extend_from_slice(data);
    b
}

/// Sends `image` in 512-byte chunks (the serial frame's).
fn send(h: &mut NativeHost, image: &[u8], version: u32, trust: &TrustState) {
    call(h, keys::BEGIN, &begin_body(image, version), Some(trust)).expect("begin");
    for (i, data) in image.chunks(512).enumerate() {
        call(
            h,
            keys::CHUNK,
            &chunk_body((i * 512) as u32, data),
            Some(trust),
        )
        .expect("chunk");
    }
}

/// Installs `image` as `version`, signed by the pinned key.
fn install(h: &mut NativeHost, image: &[u8], version: u32) {
    let trust = claimed();
    send(h, image, version, &trust);
    let body = signed(&SEED, &cert(image, version));
    call(h, keys::COMMIT, &body, Some(&trust)).expect("commit");
}

/// A shell script as an executable image.
fn script(body: &str) -> Vec<u8> {
    format!("#!/bin/sh\n{body}\n").into_bytes()
}

/// `printf` arguments that write `bytes`.
fn printf(bytes: &[u8]) -> String {
    let escaped: String = bytes.iter().map(|b| format!("\\{b:03o}")).collect();
    format!("printf '{escaped}'")
}

/// Polls `h` until `done` or five seconds have passed.
fn until(h: &mut NativeHost, trust: &TrustState, mut done: impl FnMut(&mut NativeHost) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        h.poll(Some(trust));
        if done(h) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out; state {:?}",
            h.state()
        );
        std::thread::sleep(h.wake_in().unwrap_or(POLL).min(POLL));
    }
}

/// Polls until a log line contains `what`; every line seen so far.
fn until_logged(h: &mut NativeHost, trust: &TrustState, what: &str) -> Vec<String> {
    let mut seen = Vec::new();
    until(h, trust, |h| {
        seen.extend(h.take_logs());
        seen.iter().any(|l| l.contains(what))
    });
    seen
}

#[test]
fn np3_an_unclaimed_node_refuses_everything_but_info_on_every_link() {
    let s = Scratch::new("np3-unclaimed");
    let mut h = open(&s);
    let image = script("exit 0");
    assert_eq!(
        info(&mut h),
        NativeInfo {
            state: StateCode::Empty,
            receiving: false,
            version: 0,
            floor: 0,
            len: 0,
            capacity: MIN_CAPACITY,
            restarts: 0,
        }
    );
    let begin = begin_body(&image, 1);
    let commit = signed(&SEED, &cert(&image, 1));
    let unclaimed = TrustState::Unclaimed;
    for network in [false, true] {
        for (key, body) in [
            (keys::BEGIN, &begin[..]),
            (keys::CHUNK, &chunk_body(0, &image)[..]),
            (keys::COMMIT, &commit[..]),
            (keys::COMMIT, &[][..]),
            (keys::START, &[][..]),
            (keys::STOP, &[][..]),
        ] {
            assert_eq!(
                call_on(&mut h, key, body, Some(&unclaimed), network),
                Err(HandlerError::Denied),
                "{} network {network}",
                key.as_str()
            );
            // A node that cannot read its trust record does not guess.
            assert_eq!(
                call_on(&mut h, key, body, None, network),
                Err(HandlerError::Unavailable),
                "{}",
                key.as_str()
            );
        }
        // Info is answered whatever the trust.
        assert!(call_on(&mut h, keys::INFO, &[], Some(&unclaimed), network).is_ok());
        assert!(call_on(&mut h, keys::INFO, &[], None, network).is_ok());
    }
    assert!(h.take_logs().iter().any(|l| l.contains("unclaimed")));
    assert_eq!(h.state(), StateCode::Empty);
    assert!(!s.0.join(SUBDIR).join("incoming").exists());
    // Unknown keys and bad bodies are the codec's to refuse.
    assert_eq!(
        call(&mut h, Key::from_static("sys/native/remove"), &[], None),
        Err(HandlerError::NotFound)
    );
    assert_eq!(
        call(&mut h, Key::from_static("sys/info"), &[], None),
        Err(HandlerError::NotFound)
    );
    assert_eq!(
        call(&mut h, keys::INFO, &[1], None),
        Err(HandlerError::InvalidRequest)
    );
    let mut small = [0u8; 4];
    assert_eq!(
        h.handle(keys::INFO, &[], None, false, &mut small),
        Err(HandlerError::BufferTooSmall)
    );
}

#[test]
fn np4_a_commit_needs_the_pinned_keys_native_release_of_exactly_this_image() {
    let s = Scratch::new("np4-commit");
    let mut h = open(&s);
    let trust = claimed();
    let image = script("exec sleep 30");
    let good = cert(&image, 5);
    // No transfer yet.
    assert_eq!(
        call(&mut h, keys::CHUNK, &chunk_body(0, &image), Some(&trust)),
        Err(HandlerError::Unavailable)
    );
    assert_eq!(
        call(&mut h, keys::COMMIT, &signed(&SEED, &good), Some(&trust)),
        Err(HandlerError::Unavailable)
    );
    // Before every byte arrived.
    call(&mut h, keys::BEGIN, &begin_body(&image, 5), Some(&trust)).unwrap();
    assert!(info(&mut h).receiving);
    assert_eq!(
        call(&mut h, keys::COMMIT, &signed(&SEED, &good), Some(&trust)),
        Err(HandlerError::InvalidRequest)
    );
    send(&mut h, &image, 5, &trust);
    let denied = [
        ("unsigned", Vec::new()),
        ("another key", signed(&OTHER, &good)),
        (
            "a payload cert",
            signed(
                &SEED,
                &SoftwareCert {
                    kind: CertKind::Payload,
                    ..good
                },
            ),
        ),
        (
            "an os cert",
            signed(
                &SEED,
                &SoftwareCert {
                    kind: CertKind::Os,
                    ..good
                },
            ),
        ),
        (
            "any target",
            signed(
                &SEED,
                &SoftwareCert {
                    target: middleware::loader::release::ANY_TARGET,
                    ..good
                },
            ),
        ),
        (
            "another chip",
            signed(
                &SEED,
                &SoftwareCert {
                    target: "linux-other",
                    ..good
                },
            ),
        ),
        (
            "another version",
            signed(
                &SEED,
                &SoftwareCert {
                    version: Version(6),
                    ..good
                },
            ),
        ),
        (
            "another length",
            signed(
                &SEED,
                &SoftwareCert {
                    len: good.len + 1,
                    ..good
                },
            ),
        ),
        (
            "another hash",
            signed(
                &SEED,
                &SoftwareCert {
                    sha256: [1; 32],
                    ..good
                },
            ),
        ),
    ];
    for (what, body) in &denied {
        assert_eq!(
            call(&mut h, keys::COMMIT, body, Some(&trust)),
            Err(HandlerError::Denied),
            "{what}"
        );
        assert_eq!(info(&mut h).state, StateCode::Empty, "{what}");
    }
    assert!(h.take_logs().iter().any(|l| l.contains("commit denied")));
    // A signature that is not one, and a cert that does not parse.
    let mut forged = signed(&SEED, &good);
    let last = forged.len() - 1;
    forged[last] ^= 1;
    assert_eq!(
        call(&mut h, keys::COMMIT, &forged, Some(&trust)),
        Err(HandlerError::Denied)
    );
    assert_eq!(
        call(&mut h, keys::COMMIT, &[1, 2, 3], Some(&trust)),
        Err(HandlerError::InvalidRequest)
    );
    // The transfer is still there: the right cert installs it.
    call(&mut h, keys::COMMIT, &signed(&SEED, &good), Some(&trust)).expect("commit");
    let i = info(&mut h);
    assert_eq!(
        (i.state, i.receiving, i.version, i.floor, i.len),
        (StateCode::Stopped, false, 5, 5, image.len() as u32)
    );
    let exe = s.0.join(SUBDIR).join("exe-a");
    assert_eq!(std::fs::read(&exe).unwrap(), image);
    assert_eq!(
        std::fs::metadata(&exe).unwrap().permissions().mode() & 0o777,
        0o700
    );
    assert!(
        h.take_logs()
            .iter()
            .any(|l| l.contains("installed version 5"))
    );
    // The same commit sent again (its reply was lost) is done already;
    // another cert without a transfer is not.
    call(&mut h, keys::COMMIT, &signed(&SEED, &good), Some(&trust)).expect("resent commit");
    assert_eq!(
        call(&mut h, keys::COMMIT, &signed(&OTHER, &good), Some(&trust)),
        Err(HandlerError::Unavailable)
    );
    assert_eq!(
        call(&mut h, keys::COMMIT, &[], Some(&trust)),
        Err(HandlerError::Unavailable)
    );
    // Replay and rollback: the floor is the installed version.
    for version in [5, 4, 0] {
        assert_eq!(
            call(
                &mut h,
                keys::BEGIN,
                &begin_body(&image, version),
                Some(&trust)
            ),
            Err(HandlerError::Denied),
            "version {version}"
        );
    }
}

#[test]
fn np4_chunks_arrive_in_order_within_the_declared_length_and_capacity() {
    let s = Scratch::new("np4-chunks");
    let mut h = open(&s);
    let trust = claimed();
    let image: Vec<u8> = (0..2000u32).map(|i| (i % 251) as u8).collect();
    let empty = Command::Begin {
        len: 0,
        version: Version(1),
        sha256: [0; 32],
    };
    let big = Command::Begin {
        len: MIN_CAPACITY + 1,
        version: Version(1),
        sha256: [0; 32],
    };
    let mut b = [0u8; 40];
    empty.encode_body(&mut b).unwrap();
    assert_eq!(
        call(&mut h, keys::BEGIN, &b, Some(&trust)),
        Err(HandlerError::InvalidRequest)
    );
    big.encode_body(&mut b).unwrap();
    assert_eq!(
        call(&mut h, keys::BEGIN, &b, Some(&trust)),
        Err(HandlerError::BufferTooSmall)
    );
    let begin = begin_body(&image, 1);
    call(&mut h, keys::BEGIN, &begin, Some(&trust)).unwrap();
    // A resent begin (its reply was lost) changes nothing.
    call(&mut h, keys::BEGIN, &begin, Some(&trust)).unwrap();
    let chunk = |h: &mut NativeHost, offset: u32, data: &[u8]| {
        call(h, keys::CHUNK, &chunk_body(offset, data), Some(&trust))
    };
    assert_eq!(
        chunk(&mut h, 512, &image[512..1024]),
        Err(HandlerError::InvalidRequest),
        "a gap"
    );
    chunk(&mut h, 0, &image[..512]).unwrap();
    chunk(&mut h, 0, &image[..512]).expect("the chunk just taken, resent");
    assert_eq!(
        chunk(&mut h, 0, &image[..100]),
        Err(HandlerError::InvalidRequest),
        "an older chunk of another length"
    );
    chunk(&mut h, 512, &image[512..1024]).unwrap();
    assert_eq!(
        chunk(&mut h, 1024, &[0u8; 977]),
        Err(HandlerError::InvalidRequest),
        "past the declared length"
    );
    chunk(&mut h, 1024, &image[1024..]).unwrap();
    assert_eq!(
        chunk(&mut h, 2000, &[1]),
        Err(HandlerError::InvalidRequest),
        "after the last byte"
    );
    // Over the network another image does not replace a transfer that
    // moves; over the serial port it does.
    let other = script("exit 0");
    assert_eq!(
        call_on(
            &mut h,
            keys::BEGIN,
            &begin_body(&other, 2),
            Some(&trust),
            true
        ),
        Err(HandlerError::Unavailable)
    );
    call(&mut h, keys::BEGIN, &begin_body(&other, 2), Some(&trust)).unwrap();
    // Bytes that do not have the declared hash are refused at the commit,
    // and the transfer is gone.
    call(
        &mut h,
        keys::CHUNK,
        &chunk_body(0, &vec![b'x'; other.len()]),
        Some(&trust),
    )
    .unwrap();
    assert_eq!(
        call(
            &mut h,
            keys::COMMIT,
            &signed(&SEED, &cert(&other, 2)),
            Some(&trust)
        ),
        Err(HandlerError::InvalidRequest)
    );
    assert!(!info(&mut h).receiving);
    assert_eq!(info(&mut h).state, StateCode::Empty);
}

#[test]
fn np5_the_store_keeps_two_slots_and_survives_a_restart() {
    let s = Scratch::new("np5-store");
    let dir = s.0.join(SUBDIR);
    let trust = claimed();
    let (one, two) = (script("exec sleep 31"), script("exec sleep 32"));
    {
        let mut h = open(&s);
        install(&mut h, &one, 1);
        assert_eq!(h.record().active, Some(0));
        install(&mut h, &two, 2);
        assert_eq!(h.record().active, Some(1));
        // The old executable is still in its slot: the commit never wrote it.
        assert_eq!(std::fs::read(dir.join("exe-a")).unwrap(), one);
        assert_eq!(std::fs::read(dir.join("exe-b")).unwrap(), two);
        // A transfer left behind does not outlive the node.
        call(&mut h, keys::BEGIN, &begin_body(&one, 3), Some(&trust)).unwrap();
        assert!(dir.join("incoming").exists());
    }
    let mut h = open(&s);
    assert!(!dir.join("incoming").exists());
    let i = info(&mut h);
    assert_eq!((i.state, i.version, i.floor), (StateCode::Stopped, 2, 2));
    assert_eq!(h.record().sha256, sha(&two));
    install(&mut h, &one, 3);
    assert_eq!(h.record().active, Some(0), "the slots alternate");
    assert_eq!(std::fs::read(dir.join("exe-a")).unwrap(), one);
    drop(h);
    // A record that cannot be read is an error, not an empty store.
    let record = dir.join(RECORD_FILE);
    let good = std::fs::read(&record).unwrap();
    assert_eq!(good.len(), RECORD_LEN);
    assert_eq!(Record::decode(&good).unwrap().version, 3);
    let mut bad = good.clone();
    bad[9] ^= 1;
    std::fs::write(&record, &bad).unwrap();
    let e = NativeHost::open(&s.0, quick(), CHIP, NODE).unwrap_err();
    assert!(e.to_string().contains("bad CRC"), "{e}");
    assert_eq!(Record::decode(&good[1..]), Err("length"));
    let mut magic = good.clone();
    magic[0] = b'X';
    assert_eq!(Record::decode(&magic), Err("magic or format"));
    // A record over a directory is an I/O error, reported as such.
    std::fs::remove_file(&record).unwrap();
    std::fs::create_dir(&record).unwrap();
    assert!(NativeHost::open(&s.0, quick(), CHIP, NODE).is_err());
}

#[test]
fn np5_the_record_codec_refuses_what_it_did_not_write() {
    let r = Record {
        active: Some(1),
        run: true,
        floor: 7,
        version: 7,
        len: 123,
        control: u64::MAX - 1,
        sha256: [5; 32],
        cert: vec![9; COMMIT_BODY_MAX],
    };
    let b = r.encode().unwrap();
    assert_eq!(Record::decode(&b), Ok(r.clone()));
    assert_eq!(
        Record::decode(&Record::default().encode().unwrap()),
        Ok(Record::default())
    );
    assert!(
        Record {
            cert: vec![0; COMMIT_BODY_MAX + 1],
            ..r.clone()
        }
        .encode()
        .is_none()
    );
    assert!(
        Record {
            cert: vec![0; 300],
            ..r
        }
        .encode()
        .is_none()
    );
    // Fields out of range, with a CRC that matches.
    let recrc = |mut b: [u8; RECORD_LEN]| {
        let crc = crc32(&b[..RECORD_LEN - 4]);
        b[RECORD_LEN - 4..].copy_from_slice(&crc.to_le_bytes());
        b
    };
    let mut slot = b;
    slot[5] = 2;
    assert_eq!(Record::decode(&recrc(slot)), Err("slot"));
    let mut run = b;
    run[6] = 2;
    assert_eq!(Record::decode(&recrc(run)), Err("cert length or run flag"));
    let mut long = b;
    long[7] = COMMIT_BODY_MAX as u8 + 1;
    assert_eq!(Record::decode(&recrc(long)), Err("cert length or run flag"));
}

#[test]
fn np6_a_started_payload_runs_with_the_nodes_environment_and_its_lines_are_logged() {
    let s = Scratch::new("np6-run");
    let mut h = open(&s);
    let trust = claimed();
    assert_eq!(
        call(&mut h, keys::START, &[], Some(&trust)),
        Err(HandlerError::Unavailable),
        "nothing installed"
    );
    call(&mut h, keys::STOP, &[], Some(&trust)).expect("stopping nothing is done");
    let image = script(
        "echo \"id=$MW_NODE_ID v=$MW_PAYLOAD_VERSION extra=$EXTRA home=${HOME:-unset} absent=${ABSENT:-unset}\" >&2\n\
         [ \"$MW_PAYLOAD_DATA\" = \"$(pwd)\" ] && echo \"cwd is data=${MW_PAYLOAD_DATA##*/native/}\" >&2\n\
         exec sleep 30",
    );
    install(&mut h, &image, 4);
    assert_eq!(h.wake_in(), None);
    call(&mut h, keys::START, &[], Some(&trust)).expect("start");
    assert!(h.running());
    assert_eq!(h.wake_in(), Some(POLL));
    assert!(format!("{h:?}").contains("running: true"));
    call(&mut h, keys::START, &[], Some(&trust)).expect("a second start is done already");
    let lines = until_logged(&mut h, &trust, "data=");
    assert!(
        lines.iter().any(|l| l.contains("started version 4")),
        "{lines:?}"
    );
    assert!(
        lines
            .iter()
            .any(|l| l
                .contains("| id=0908070605040302 v=4 extra=from the node home=unset absent=unset")),
        "{lines:?}"
    );
    assert!(
        lines.iter().any(|l| l.contains("| cwd is data=data")),
        "{lines:?}"
    );
    assert_eq!(info(&mut h).state, StateCode::Running);
    assert!(h.record().run);
    call(&mut h, keys::STOP, &[], Some(&trust)).expect("stop");
    assert!(!h.running());
    assert!(!h.record().run);
    assert_eq!(info(&mut h).state, StateCode::Stopped);
    let lines = h.take_logs();
    assert!(lines.iter().any(|l| l == "native: stopped"), "{lines:?}");
}

#[test]
fn np6_what_the_payload_publishes_leaves_and_requests_and_publications_reach_it() {
    let s = Scratch::new("np6-link");
    let mut h = open(&s);
    let trust = claimed();
    let key = Key::from_static("app/demo/status");
    let frames = [
        wire(&Frame::Publish {
            key,
            payload: b"up",
        }),
        // Not a payload's keys: dropped and counted.
        wire(&Frame::Publish {
            key: Key::from_static("sys/log"),
            payload: b"forged",
        }),
        wire(&Frame::Publish {
            key: Key::from_static("drv/x"),
            payload: b"1",
        }),
        // A payload asks nothing of the node.
        wire(&Frame::Request {
            id: 9,
            key,
            payload: b"",
        }),
        // The answers to the node's first two requests, sent ahead.
        wire(&Frame::Response {
            id: 1,
            result: Ok(b"pong"),
        }),
        wire(&Frame::Response {
            id: 2,
            result: Err(HandlerError::NotFound),
        }),
    ]
    .map(Option::unwrap)
    .concat();
    // Then: wait for one byte from the node, say so, and stay.
    let image = script(&format!(
        "{}\nprintf 'noise\\000'\nhead -c 1 >/dev/null\necho delivered >&2\nexec sleep 30",
        printf(&frames)
    ));
    assert!(image.len() < 4096);
    assert_eq!(h.request(key, b"ping"), Err(HandlerError::Unavailable));
    h.deliver(key, b"nobody runs");
    assert_eq!(h.dropped(), 0);
    install(&mut h, &image, 1);
    call(&mut h, keys::START, &[], Some(&trust)).unwrap();
    // The first request finds its answer; what was published before it is
    // kept, in order.
    assert_eq!(h.request(key, b"ping"), Ok(b"pong".to_vec()));
    let outs = h.take_outs();
    assert_eq!(outs.len(), 1, "{outs:?}");
    assert_eq!(
        (outs[0].key.as_str(), &outs[0].payload[..]),
        ("app/demo/status", &b"up"[..])
    );
    assert_eq!(h.dropped(), 2);
    assert_eq!(h.request(key, b"ping"), Err(HandlerError::NotFound));
    // The script has had its first byte (the requests): it said so.
    until_logged(&mut h, &trust, "| delivered");
    // Nothing answers the third request.
    assert_eq!(h.request(key, b"ping"), Err(HandlerError::DeadlineExceeded));
    // A request that does not fit one frame is not sent.
    assert_eq!(
        h.request(key, &[0u8; MAX_RAW_FRAME]),
        Err(HandlerError::BufferTooSmall)
    );
    // Publications are forwarded while there is room, then dropped.
    for _ in 0..(TO_CHILD * 4) {
        h.deliver(key, &[b'x'; 900]);
    }
    assert!(h.dropped() > 2, "{}", h.dropped());
    assert_eq!(
        h.request(key, b"ping"),
        Err(HandlerError::Unavailable),
        "its queue is full"
    );
    h.shutdown();
    assert!(!h.running());
    assert!(h.record().run, "it runs again when the node starts");
    assert!(
        h.take_logs()
            .iter()
            .any(|l| l.contains("stopped (node shutting down)"))
    );
}

#[test]
fn np6_a_payload_that_ends_is_started_again_after_a_doubling_wait() {
    let (first, most) = (Duration::from_secs(1), Duration::from_secs(60));
    let quick = Duration::from_millis(10);
    assert_eq!(restart_backoff(None, quick, (first, most)), first);
    assert_eq!(
        restart_backoff(Some(first), quick, (first, most)),
        first * 2
    );
    assert_eq!(restart_backoff(Some(most), quick, (first, most)), most);
    assert_eq!(restart_backoff(Some(most), most, (first, most)), first);
    assert_eq!(RESTART_WAIT, (first, most));

    let s = Scratch::new("np6-restart");
    let mut h = open(&s);
    let trust = claimed();
    install(&mut h, &script("echo once >&2; exit 3"), 1);
    call(&mut h, keys::START, &[], Some(&trust)).unwrap();
    let lines = until_logged(&mut h, &trust, "ended by itself");
    assert!(lines.iter().any(|l| l.contains("| once")), "{lines:?}");
    assert!(
        lines
            .iter()
            .any(|l| l.contains("exit status: 3") && l.contains("again in 40ms")),
        "{lines:?}"
    );
    assert_eq!(info(&mut h).state, StateCode::Restarting);
    assert!(h.wake_in().is_some_and(|d| d <= Duration::from_millis(40)));
    // It is started again, ends again, and the wait doubles up to the most.
    let lines = until_logged(&mut h, &trust, "again in 160ms");
    assert!(
        lines.iter().any(|l| l.contains("again in 80ms")),
        "{lines:?}"
    );
    assert!(info(&mut h).restarts >= 2);
    // A stop ends the cycle, and it stays stopped.
    call(&mut h, keys::STOP, &[], Some(&trust)).unwrap();
    assert_eq!(info(&mut h).state, StateCode::Stopped);
    assert_eq!(h.wake_in(), None);
    std::thread::sleep(Duration::from_millis(200));
    h.poll(Some(&trust));
    assert!(!h.running());
}

#[test]
fn np6_a_payload_that_ignores_the_stop_is_killed_with_what_it_started() {
    let s = Scratch::new("np6-kill");
    let mut h = open(&s);
    let trust = claimed();
    // It ignores SIGTERM and the closed link, and leaves a child of its own.
    let image = script(
        "trap '' TERM\nsleep 600 &\necho $! > child.pid\necho armed >&2\nwhile :; do sleep 1; done",
    );
    install(&mut h, &image, 1);
    call(&mut h, keys::START, &[], Some(&trust)).unwrap();
    until_logged(&mut h, &trust, "| armed");
    let pid = std::fs::read_to_string(s.0.join(SUBDIR).join("data/child.pid")).unwrap();
    let child = PathBuf::from(format!("/proc/{}", pid.trim()));
    assert!(child.exists());
    let began = Instant::now();
    drop(h); // a host dropped without a shutdown stops its child too
    assert!(
        began.elapsed() >= Duration::from_millis(400),
        "the grace was given"
    );
    // The whole group is gone (a zombie's /proc entry goes when init reaps it).
    let gone = (0..200).any(|_| {
        std::thread::sleep(Duration::from_millis(10));
        std::fs::read_to_string(child.join("stat")).map_or(true, |s| s.contains(") Z "))
    });
    assert!(gone, "the payload's own child was left running");
    let mut h = open(&s);
    assert!(h.record().run);
    call(&mut h, keys::START, &[], Some(&trust)).unwrap();
    until_logged(&mut h, &trust, "| armed");
    call(&mut h, keys::STOP, &[], Some(&trust)).unwrap();
    let lines = h.take_logs();
    assert!(
        lines
            .iter()
            .any(|l| l.contains("stopped: killed after 400ms")),
        "{lines:?}"
    );
}

#[test]
fn np7_what_runs_is_verified_against_the_pinned_key_before_every_start() {
    let s = Scratch::new("np7-verify");
    let trust = claimed();
    let image = script("echo honest >&2; exec sleep 30");
    {
        let mut h = open(&s);
        install(&mut h, &image, 1);
        call(&mut h, keys::START, &[], Some(&trust)).unwrap();
        h.shutdown();
    }
    // The node starts: it was running, so it runs again.
    let mut h = open(&s);
    h.boot(Some(&trust));
    assert!(h.running());
    let lines = until_logged(&mut h, &trust, "| honest");
    assert!(
        lines
            .iter()
            .any(|l| l.contains("version 1 installed") && l.contains("to run")),
        "{lines:?}"
    );
    h.shutdown();
    drop(h);
    // Unclaimed (the trust sectors were deleted), re-keyed, or unreadable:
    // what the old key released does not run.
    for (trust, why) in [
        (Some(TrustState::Unclaimed), "unclaimed"),
        (Some(claimed_by(&OTHER)), "not the pinned key's release"),
        (None, "trust record is unreadable"),
    ] {
        let mut h = open(&s);
        h.boot(trust.as_ref());
        assert!(!h.running(), "{why}");
        assert_eq!(h.state(), StateCode::Refused, "{why}");
        let lines = h.take_logs();
        assert!(lines.iter().any(|l| l.contains(why)), "{why}: {lines:?}");
    }
    let mut h = open(&s);
    assert_eq!(
        call(&mut h, keys::START, &[], Some(&claimed_by(&OTHER))),
        Err(HandlerError::Denied)
    );
    drop(h);
    // The executable changed on disk: same length, other bytes.
    let exe = s.0.join(SUBDIR).join("exe-a");
    let evil = String::from_utf8(image.clone())
        .unwrap()
        .replace("honest", "wicked");
    std::fs::write(&exe, &evil).unwrap();
    let mut h = open(&s);
    h.boot(Some(&trust));
    assert!(!h.running());
    assert_eq!(info(&mut h).state, StateCode::Refused);
    assert_eq!(
        call(&mut h, keys::START, &[], Some(&trust)),
        Err(HandlerError::Denied)
    );
    let lines = h.take_logs();
    assert!(
        lines
            .iter()
            .any(|l| l.contains("not the image its cert names")),
        "{lines:?}"
    );
    assert!(!lines.iter().any(|l| l.contains("wicked")), "{lines:?}");
    // Missing altogether.
    std::fs::remove_file(&exe).unwrap();
    assert_eq!(
        call(&mut h, keys::START, &[], Some(&trust)),
        Err(HandlerError::Denied)
    );
    // The image put back, but not executable: reported, not run.
    std::fs::write(&exe, &image).unwrap();
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(
        call(&mut h, keys::START, &[], Some(&trust)),
        Err(HandlerError::Internal)
    );
    std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o700)).unwrap();
    call(&mut h, keys::START, &[], Some(&trust)).unwrap();
    until_logged(&mut h, &trust, "| honest");
    // It ends by itself after the file changed: the restart is refused and
    // not tried again.
    std::fs::write(&exe, &evil).unwrap();
    let pid = h.running.as_ref().unwrap().child.id();
    let _ = nix::sys::signal::kill(
        nix::unistd::Pid::from_raw(pid as i32),
        nix::sys::signal::Signal::SIGKILL,
    );
    until_logged(&mut h, &trust, "not started: the stored executable");
    assert_eq!(h.state(), StateCode::Refused);
    assert_eq!(h.wake_in(), None);
    assert!(h.record().run);
    // A stored cert that no longer parses.
    drop(h);
    let mut h = open(&s);
    h.record.cert.truncate(10);
    h.boot(Some(&trust));
    assert!(
        h.take_logs()
            .iter()
            .any(|l| l.contains("stored cert is unreadable"))
    );
    // Nothing installed: a boot says so and starts nothing.
    let empty = Scratch::new("np7-empty");
    let mut h = open(&empty);
    h.boot(Some(&trust));
    assert_eq!(h.take_logs(), ["native: none installed"]);
    assert_eq!(h.state(), StateCode::Empty);
}

#[test]
fn np7_an_image_that_cannot_be_executed_is_reported_not_run() {
    let s = Scratch::new("np7-exec");
    let mut h = open(&s);
    let trust = claimed();
    // Signed by the pinned key, and not a program.
    install(&mut h, b"\x7fELF and then nothing an exec could use", 1);
    assert_eq!(
        call(&mut h, keys::START, &[], Some(&trust)),
        Err(HandlerError::Internal)
    );
    assert!(!h.running());
    assert!(!h.record().run);
    let lines = h.take_logs();
    assert!(
        lines.iter().any(|l| l.contains("not started:")),
        "{lines:?}"
    );
}

#[test]
fn np8_over_the_network_start_and_stop_are_signed_control_requests() {
    let s = Scratch::new("np8-control");
    let mut h = open(&s);
    let trust = claimed();
    install(&mut h, &script("exec sleep 30"), 1);
    let net = |h: &mut NativeHost, key, body: &[u8]| call_on(h, key, body, Some(&trust), true);
    // Unsigned, signed by another key, for the other command, malformed.
    assert_eq!(net(&mut h, keys::START, &[]), Err(HandlerError::Denied));
    assert_eq!(
        net(
            &mut h,
            keys::START,
            &control(&OTHER, ControlOp::NativeStart, 10)
        ),
        Err(HandlerError::Denied)
    );
    assert_eq!(
        net(
            &mut h,
            keys::START,
            &control(&SEED, ControlOp::NativeStop, 10)
        ),
        Err(HandlerError::Denied)
    );
    assert_eq!(
        net(&mut h, keys::START, &control(&SEED, ControlOp::Start, 10)),
        Err(HandlerError::Denied),
        "a WASM payload's start is not a native start"
    );
    assert_eq!(
        net(&mut h, keys::START, &[0; 7]),
        Err(HandlerError::InvalidRequest)
    );
    assert!(!h.running());
    assert_eq!(h.record().control, 0);
    // Signed: it runs, and the counter is kept.
    net(
        &mut h,
        keys::START,
        &control(&SEED, ControlOp::NativeStart, 10),
    )
    .expect("start");
    assert!(h.running());
    assert_eq!(h.record().control, 10);
    // A replay, and an older counter.
    assert_eq!(
        net(
            &mut h,
            keys::STOP,
            &control(&SEED, ControlOp::NativeStop, 10)
        ),
        Err(HandlerError::Denied)
    );
    assert_eq!(
        net(
            &mut h,
            keys::STOP,
            &control(&SEED, ControlOp::NativeStop, 9)
        ),
        Err(HandlerError::Denied)
    );
    assert_eq!(net(&mut h, keys::STOP, &[]), Err(HandlerError::Denied));
    assert!(h.running());
    net(
        &mut h,
        keys::STOP,
        &control(&SEED, ControlOp::NativeStop, 11),
    )
    .expect("stop");
    assert!(!h.running());
    // The counter survives a restart of the node, and an install.
    drop(h);
    let mut h = open(&s);
    assert_eq!(h.record().control, 11);
    assert_eq!(
        net(
            &mut h,
            keys::START,
            &control(&SEED, ControlOp::NativeStart, 11)
        ),
        Err(HandlerError::Denied)
    );
    install(&mut h, &script("exec sleep 31"), 2);
    assert_eq!(h.record().control, 11);
    // A commit over the network needs no control request: the cert is the
    // authority. A new image ends the run of the old one.
    net(
        &mut h,
        keys::START,
        &control(&SEED, ControlOp::NativeStart, 12),
    )
    .unwrap();
    let next = script("exec sleep 32");
    let begin = begin_body(&next, 3);
    net(&mut h, keys::BEGIN, &begin).unwrap();
    net(&mut h, keys::CHUNK, &chunk_body(0, &next)).unwrap();
    assert!(h.running(), "staged beside the one that runs");
    net(&mut h, keys::COMMIT, &signed(&SEED, &cert(&next, 3))).unwrap();
    assert!(!h.running());
    assert!(!h.record().run);
    assert!(
        h.take_logs()
            .iter()
            .any(|l| l.contains("replaced by a new image"))
    );
    assert!(h.take_logs().is_empty());
}

#[test]
fn np2_the_payload_is_handed_path_and_the_named_variables_that_exist() {
    let env = passed_env(&["A".to_owned(), "B".to_owned()], |k| match k {
        "PATH" => Some("/bin".into()),
        "A" => Some("1".into()),
        _ => None,
    });
    assert_eq!(
        env,
        [("PATH".into(), "/bin".into()), ("A".into(), "1".into())]
    );
    assert!(passed_env(&[], |_| None).is_empty());
    let d = NativeConfig::default();
    assert_eq!(d.capacity, DEFAULT_CAPACITY);
    assert_eq!(d.stop_grace, Duration::from_secs(3));
    assert_eq!(d.request_timeout, Duration::from_secs(2));
    assert_eq!(cut("short"), "short");
    let long = "é".repeat(LOG_LINE_MAX);
    assert_eq!(cut(&long).len(), LOG_LINE_MAX);
    assert_eq!(cut(&format!("x{long}")).len(), LOG_LINE_MAX - 1);
}
