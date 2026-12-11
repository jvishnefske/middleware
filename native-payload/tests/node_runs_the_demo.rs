//! NP9, end to end across the process boundary: the node's native payload
//! host (`mw_posix_node::native`) installs the demo payload built from this
//! crate, runs it as a real child, and the two speak over its stdin and
//! stdout.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use middleware::loader::release::{
    COMMIT_BODY_MAX, CertKind, RELEASE_MESSAGE_MAX, SignedCert, SoftwareCert, release_message,
};
use middleware::loader::trust::{PublicKey, Signature, TrustState, Version};
use middleware::native::{CHUNK_LEN, Command, NativeInfo, StateCode, keys};
use middleware::transport::HandlerError;
use middleware::{Key, SenderId};
use mw_posix_node::native::{NativeConfig, NativeHost, POLL};
use sha2::{Digest, Sha256};

const CHIP: &str = "linux-test";
const NODE: SenderId = SenderId([0x31, 0x04, 0x41, 0xd2, 0x65, 0xf8, 0x24, 0x84]);
const SEED: [u8; 32] = [11; 32];

fn trust() -> TrustState {
    TrustState::Claimed {
        key: PublicKey::Ed25519(
            ed25519_dalek::SigningKey::from_bytes(&SEED)
                .verifying_key()
                .to_bytes(),
        ),
        min_version: Version(0),
    }
}

/// The pinned key's native release of `image` as version 1.
fn release(image: &[u8]) -> Vec<u8> {
    use ed25519_dalek::Signer;
    let cert = SoftwareCert {
        kind: CertKind::Native,
        target: CHIP,
        channel: "push",
        version: Version(1),
        len: image.len() as u32,
        sha256: Sha256::digest(image).into(),
    };
    let mut buf = [0u8; RELEASE_MESSAGE_MAX];
    let message = release_message(&cert, &mut buf).unwrap();
    let signature = Signature(
        ed25519_dalek::SigningKey::from_bytes(&SEED)
            .sign(message)
            .to_bytes(),
    );
    let mut out = vec![0u8; COMMIT_BODY_MAX];
    let n = SignedCert { cert, signature }.encode(&mut out).unwrap();
    out.truncate(n);
    out
}

fn call(h: &mut NativeHost, cmd: &Command<'_>) -> Result<Vec<u8>, HandlerError> {
    let mut body = vec![0u8; 4 + CHUNK_LEN];
    let n = cmd.encode_body(&mut body).unwrap();
    let mut out = [0u8; 64];
    // Over the local serial port: the node is in reach.
    h.handle(cmd.key(), &body[..n], Some(&trust()), false, &mut out)
        .map(|n| out[..n].to_vec())
}

/// Polls until `done` says so, collecting publications and log lines.
fn until(
    h: &mut NativeHost,
    seen: &mut Vec<(String, Vec<u8>)>,
    logs: &mut Vec<String>,
    mut done: impl FnMut(&[(String, Vec<u8>)], &[String]) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        h.poll(Some(&trust()));
        seen.extend(h.take_outs().into_iter().map(|o| (o.key, o.payload)));
        logs.extend(h.take_logs());
        if done(seen, logs) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out: {seen:?} {logs:?}");
        std::thread::sleep(POLL);
    }
}

#[test]
fn np9_the_node_runs_the_demo_payload_and_they_speak_over_its_stdio() {
    let state: PathBuf =
        std::env::temp_dir().join(format!("mw-native-demo-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&state);
    let image = std::fs::read(env!("CARGO_BIN_EXE_mw-native-demo")).expect("the demo binary");
    let config = NativeConfig {
        // A debug or instrumented build is large; a release one is not.
        capacity: mw_posix_node::native::MAX_CAPACITY,
        request_timeout: Duration::from_secs(5),
        ..NativeConfig::default()
    };
    assert!(image.len() < config.capacity as usize);
    let mut h = NativeHost::open(&state, config, CHIP, NODE).expect("open");

    call(
        &mut h,
        &Command::Begin {
            len: image.len() as u32,
            version: Version(1),
            sha256: Sha256::digest(&image).into(),
        },
    )
    .expect("begin");
    for (i, data) in image.chunks(CHUNK_LEN).enumerate() {
        let offset = (i * CHUNK_LEN) as u32;
        call(&mut h, &Command::Chunk { offset, data }).expect("chunk");
    }
    let body = release(&image);
    let cert = SignedCert::decode(&body);
    call(&mut h, &Command::Commit { cert }).expect("commit");
    call(&mut h, &Command::Start { control: None }).expect("start");

    // It publishes by itself, and says on stderr which node runs it.
    let (mut seen, mut logs) = (Vec::new(), Vec::new());
    until(&mut h, &mut seen, &mut logs, |seen, logs| {
        seen.iter()
            .any(|(k, b)| k == "app/native-demo/count" && b == b"1")
            && logs.iter().any(|l| l.contains("up on node"))
    });
    assert!(
        logs.iter()
            .any(|l| l.contains("| mw-native-demo up on node 310441d265f82484")),
        "{logs:?}"
    );
    // Requests are answered by the payload's handler.
    let echo = Key::from_static("app/native-demo/echo");
    assert_eq!(h.request(echo, b"hello"), Ok(b"hello".to_vec()));
    assert_eq!(
        h.request(Key::from_static("app/native-demo/node"), b""),
        Ok(b"310441d265f82484".to_vec())
    );
    assert_eq!(
        h.request(Key::from_static("app/other/key"), b""),
        Err(HandlerError::NotFound)
    );
    // A publication from a link reaches it, and it republishes.
    h.deliver(Key::from_static("app/native-demo/in"), b"through");
    until(&mut h, &mut seen, &mut logs, |seen, _| {
        seen.iter()
            .any(|(k, b)| k == "app/native-demo/out" && b == b"through")
    });
    let info = {
        let mut out = [0u8; 24];
        let n = h
            .handle(keys::INFO, &[], None, true, &mut out)
            .expect("info");
        NativeInfo::decode(&out[..n]).expect("decodes")
    };
    assert_eq!(
        (info.state, info.version, info.restarts),
        (StateCode::Running, 1, 0)
    );
    // A stop closes the link: the demo ends by itself, within the grace.
    call(&mut h, &Command::Stop { control: None }).expect("stop");
    logs.extend(h.take_logs());
    assert!(
        logs.iter()
            .any(|l| l.contains("| mw-native-demo: link closed, ending") || l == "native: stopped"),
        "{logs:?}"
    );
    assert!(!logs.iter().any(|l| l.contains("killed")), "{logs:?}");
    assert!(!h.running());
    drop(h);
    let _ = std::fs::remove_dir_all(&state);
}
