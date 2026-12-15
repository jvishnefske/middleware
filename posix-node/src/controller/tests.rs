//! The controller with the real interpreter, on the in-memory flash and a
//! clock the test moves: start and autostart, served keys, publications,
//! ticks and timers, traps, stop and upload, and what each link
//! ([`Via`]) has to prove for a deploy.

use std::cell::Cell;
use std::rc::Rc;

use super::*;
use crate::flash::SectorFlash;
use crate::flash::mem::{Disk, MemSectors};
use crate::layout::SECTORS;
use crate::service::tests::{NODE, facts, test_seed};
use middleware::loader::trust::{ControlCounter, Version};
use middleware::loader::{Caps, DeviceInfo};
use mwctl::plan::upload_plan;
use mwctl::sign::{Seed, sign_control};

/// A clock the test moves. The controller and the payload's device each
/// hold a handle (the device must be `'static`), so it is shared; tests
/// only.
#[derive(Debug, Clone, Default)]
struct Manual(Rc<Cell<u64>>);

impl Manual {
    fn advance_ms(&self, ms: u64) {
        self.0.set(self.0.get() + ms * 1000);
    }
}

impl Clock for Manual {
    fn now_ms(&self) -> u64 {
        self.0.get() / 1000
    }

    async fn sleep_until_ms(&self, deadline_ms: u64) {
        self.0
            .set(self.0.get().max(deadline_ms.saturating_mul(1000)));
    }

    fn now_us(&self) -> u64 {
        self.0.get()
    }
}

type Ctl<'d> = Controller<SectorFlash<MemSectors<'d>>, Manual>;

fn demo() -> Vec<u8> {
    wat::parse_str(include_str!("../../tests/fixtures/pi_demo.wat")).expect("WAT")
}

fn open(disk: &mut Disk, clock: Manual) -> (Ctl<'_>, Boot) {
    let flash = SectorFlash::open(MemSectors::new(disk), SECTORS).expect("flash");
    Controller::open(flash, facts(), crate::limits(1024 * 1024), clock)
}

fn req(c: &mut Ctl<'_>, key: &str, body: &[u8]) -> Result<Vec<u8>, HandlerError> {
    c.request(Key::new(key).expect("key"), body, &RequestMeta::NONE)
}

fn install(c: &mut Ctl<'_>, image: &[u8]) {
    for step in upload_plan(image, None, None).expect("plan") {
        let r = c.request(step.key, &step.body, &RequestMeta::NONE);
        assert!(r.is_ok(), "{}: {r:?}", step.key.as_str());
    }
}

/// The publications on `key` in `outs`.
fn on<'o>(outs: &'o [Out], key: &str) -> Vec<&'o [u8]> {
    outs.iter()
        .filter(|o| o.key == key)
        .map(|o| o.payload.as_slice())
        .collect()
}

fn logs(outs: &[Out]) -> Vec<String> {
    on(outs, "sys/log")
        .iter()
        .map(|b| String::from_utf8_lossy(b).into_owned())
        .collect()
}

/// One request on the link `v`.
fn via(c: &mut Ctl<'_>, v: Via, key: Key<'_>, body: &[u8]) -> Result<Vec<u8>, HandlerError> {
    c.request_via(key, body, &RequestMeta::NONE, v)
}

/// Pins the test key over the serial port, as the local claim path and
/// the machine's own accept do ([`crate::provision`]).
fn claim(c: &mut Ctl<'_>) {
    via(
        c,
        Via::Serial,
        keys::TRUST_CLAIM,
        test_seed().public_key().as_bytes(),
    )
    .expect("claim");
}

/// A control request body for `op` at `counter`, signed by `by` for this
/// node's control target, as `mwctl start --key --counter` sends it.
fn control(by: &dyn mwctl::sign::Signer, op: ControlOp, counter: u64) -> Vec<u8> {
    sign_control(
        by,
        op,
        &crate::os::control_target(NODE),
        ControlCounter(counter),
    )
    .expect("sign")
    .encode()
    .to_vec()
}

/// An unsigned binding record for the demo image at `version` (one key
/// target), as `mwctl bind` sends it.
fn bind_record(version: u32) -> Vec<u8> {
    use middleware::loader::binding::{BINDING_MAX, Binding, Target};
    let mut b = Binding::new(mwctl::sign::image_sha256(&demo()), Version(version));
    b.bind("cmd", Target::Key(Key::from_static("app/pi/in")))
        .expect("target");
    let mut out = [0u8; BINDING_MAX];
    let n = b.encode(&mut out).expect("encode");
    out[..n].to_vec()
}

#[test]
fn pn7_a_started_payload_serves_publishes_ticks_and_fires_timers() {
    let mut disk = Disk::default();
    let clock = Manual::default();
    let (mut c, boot) = open(&mut disk, clock.clone());
    c.boot(&boot);
    let outs = c.drain();
    assert_eq!(
        on(&outs, "sys/payload/status"),
        [&[PayloadStatus::Empty as u8][..]]
    );
    assert!(
        logs(&outs)[0].starts_with("mw-posix-node "),
        "{:?}",
        logs(&outs)
    );
    install(&mut c, &demo());
    assert_eq!(req(&mut c, "sys/payload/start", &[]), Ok(Vec::new()));
    assert!(c.running());
    let outs = c.drain();
    let lines = logs(&outs);
    assert!(
        lines.iter().any(|l| l == "pi: gpio unsupported"),
        "{lines:?}"
    );
    assert!(lines.iter().any(|l| l == "pi: started"), "{lines:?}");
    assert_eq!(
        on(&outs, "sys/payload/status").last(),
        Some(&&[PayloadStatus::Running as u8][..])
    );
    // sys/info says requests on served keys reach the payload.
    let info = req(&mut c, "sys/info", &[]).expect("info");
    assert_eq!(DeviceInfo::decode(&info).expect("decode").caps, Caps::SERVE);
    // A served key answers through on_request, with the node id.
    let reply = req(&mut c, "app/pi/echo", b"ping").expect("echo");
    assert_eq!(&reply[..8], &NODE.0);
    assert_eq!(&reply[8..], b"ping");
    assert_eq!(
        req(&mut c, "app/pi/other", b""),
        Err(HandlerError::NotFound)
    );
    // A publication on a subscribed key reaches on_message.
    c.publication(Key::from_static("app/pi/in"), b"hello");
    c.publication(Key::from_static("app/pi/nobody"), b"x");
    assert_eq!(on(&c.drain(), "app/pi/out"), [&b"hello"[..]]);
    // The tick (20 ms) and timer 0 (30 ms) run when due, and the
    // controller says when that is.
    assert_eq!(c.next_wake_us(), Some(20_000));
    c.poll();
    assert!(on(&c.drain(), "app/pi/count").is_empty());
    clock.advance_ms(20);
    c.poll();
    assert_eq!(on(&c.drain(), "app/pi/count"), [&1u32.to_le_bytes()[..]]);
    assert_eq!(c.next_wake_us(), Some(30_000));
    clock.advance_ms(10);
    c.poll();
    let outs = c.drain();
    let irq = on(&outs, "app/pi/irq");
    assert_eq!(irq.len(), 1);
    assert_eq!(&irq[0][..4], &0u32.to_le_bytes(), "timer 0");
    assert_eq!(&irq[0][4..], &1u32.to_le_bytes(), "one period");
}

#[test]
fn pn7_traps_stop_and_uploads_end_the_run_and_settle_the_served_keys() {
    let mut disk = Disk::default();
    let (mut c, boot) = open(&mut disk, Manual::default());
    c.boot(&boot);
    install(&mut c, &demo());
    req(&mut c, "sys/payload/start", &[]).expect("start");
    // A trap in on_request answers Internal and ends the run; its keys are
    // then Unavailable, not NotFound.
    assert_eq!(req(&mut c, "app/pi/trap", b""), Err(HandlerError::Internal));
    assert!(!c.running());
    assert_eq!(c.status(), PayloadStatus::Trapped);
    assert!(
        logs(&c.drain())
            .iter()
            .any(|l| l.starts_with("payload trapped on request app/pi/trap"))
    );
    assert_eq!(
        req(&mut c, "app/pi/echo", b""),
        Err(HandlerError::Unavailable)
    );
    // Started again, then stopped: Unavailable again.
    req(&mut c, "sys/payload/start", &[]).expect("restart");
    assert!(req(&mut c, "app/pi/echo", b"").is_ok());
    req(&mut c, "sys/payload/stop", &[]).expect("stop");
    assert!(!c.running());
    assert_eq!(c.status(), PayloadStatus::Stopped);
    assert_eq!(
        req(&mut c, "app/pi/echo", b""),
        Err(HandlerError::Unavailable)
    );
    // A new upload clears them: NotFound, as for any key nothing serves.
    install(&mut c, &demo());
    assert_eq!(req(&mut c, "app/pi/echo", b""), Err(HandlerError::NotFound));
    // A begin while running stops the payload first.
    req(&mut c, "sys/payload/start", &[]).expect("start");
    let steps = upload_plan(&demo(), None, None).expect("plan");
    c.request(steps[0].key, &steps[0].body, &RequestMeta::NONE)
        .expect("begin");
    assert!(!c.running());
    assert_eq!(c.status(), PayloadStatus::Loading);
}

#[test]
fn pn7_an_installed_payload_starts_at_boot_and_bad_images_fail_to_start() {
    let mut disk = Disk::default();
    {
        let (mut c, boot) = open(&mut disk, Manual::default());
        c.boot(&boot);
        install(&mut c, &demo());
        c.shutdown().expect("sync");
    }
    {
        let (mut c, boot) = open(&mut disk, Manual::default());
        c.boot(&boot);
        assert!(c.running(), "autostart");
        assert!(logs(&c.drain()).iter().any(|l| l == "pi: started"));
        assert!(req(&mut c, "app/pi/echo", b"x").is_ok());
        c.shutdown().expect("sync");
        assert!(!c.running());
        // An image that is not WASM installs (the store does not look
        // inside) but fails to start: Internal, Trapped, logged.
        install(&mut c, b"not a wasm module");
        assert_eq!(
            req(&mut c, "sys/payload/start", &[]),
            Err(HandlerError::Internal)
        );
        assert_eq!(c.status(), PayloadStatus::Trapped);
        assert!(
            logs(&c.drain())
                .iter()
                .any(|l| l.starts_with("payload start failed"))
        );
    }
    // A payload over the memory cap is refused at load.
    let big = wat::parse_str(r#"(module (memory (export "memory") 32))"#).expect("WAT");
    let flash = SectorFlash::open(MemSectors::new(&mut disk), SECTORS).expect("flash");
    let (mut c, boot) =
        Controller::open(flash, facts(), crate::limits(64 * 1024), Manual::default());
    c.boot(&boot);
    install(&mut c, &big);
    assert_eq!(
        req(&mut c, "sys/payload/start", &[]),
        Err(HandlerError::Internal)
    );
}

#[test]
fn pn23_each_link_proves_a_different_amount() {
    // The serial port is physical access; the gateway has checked the
    // caller and the signature itself; the mesh has checked nothing.
    assert_eq!(
        [Via::Serial, Via::Gateway, Via::Mesh].map(|v| (v.network(), v.staging())),
        [(false, false), (true, false), (true, true)]
    );
}

/// PN23 A deploy off the mesh on a claimed node: `sys/payload/start` and
/// `sys/payload/stop` need a control request signed by the pinned key for
/// this node and this command, with a counter above the last accepted.
/// Unsigned, signed by another key, signed for the other command and
/// replayed are all refused, and the accepted counter is persisted, so a
/// captured request is refused after a restart too.
#[test]
fn pn23_a_start_off_the_mesh_needs_a_signature_by_the_pinned_key() {
    let mut disk = Disk::default();
    {
        let (mut c, boot) = open(&mut disk, Manual::default());
        c.boot(&boot);
        install(&mut c, &demo());
        // Unclaimed: nothing to check a signature against, so the mesh is
        // taken on trust, as the serial port is.
        via(&mut c, Via::Mesh, keys::START, &[]).expect("unclaimed start");
        assert!(c.running());
        via(&mut c, Via::Mesh, keys::STOP, &[]).expect("unclaimed stop");
        claim(&mut c);
        let _ = c.drain();

        // Claimed: an empty body, another key's signature and the other
        // command's message are all refused, and nothing runs.
        assert_eq!(
            via(&mut c, Via::Mesh, keys::START, &[]),
            Err(HandlerError::Denied),
            "unsigned"
        );
        assert!(
            logs(&c.drain())
                .iter()
                .any(|l| l
                    == "trust: sys/payload/start over the mesh must be signed by the pinned key"),
            "the refusal is logged"
        );
        let stranger = Seed::new([9; 32]);
        assert_eq!(
            via(
                &mut c,
                Via::Mesh,
                keys::START,
                &control(&stranger, ControlOp::Start, 5)
            ),
            Err(HandlerError::Denied),
            "another key"
        );
        assert_eq!(
            via(
                &mut c,
                Via::Mesh,
                keys::START,
                &control(&test_seed(), ControlOp::Stop, 5)
            ),
            Err(HandlerError::Denied),
            "the other command's message"
        );
        assert!(!c.running(), "nothing started");
        assert!(
            logs(&c.drain()).iter().any(|l| l.starts_with(
                "trust: sys/payload/start refused (signature for this node and command"
            )),
            "the refusal names what it checked"
        );

        // The signed one runs the payload, once.
        via(
            &mut c,
            Via::Mesh,
            keys::START,
            &control(&test_seed(), ControlOp::Start, 5),
        )
        .expect("signed start");
        assert!(c.running());
        assert!(
            logs(&c.drain())
                .iter()
                .any(|l| l == "trust: signed sys/payload/start accepted, counter 5"),
            "the accepted counter is logged"
        );
        for n in [1, 5] {
            assert_eq!(
                via(
                    &mut c,
                    Via::Mesh,
                    keys::STOP,
                    &control(&test_seed(), ControlOp::Stop, n)
                ),
                Err(HandlerError::Denied),
                "counter {n} is not above the last accepted"
            );
        }
        assert!(c.running(), "a replay stops nothing");
        via(
            &mut c,
            Via::Mesh,
            keys::STOP,
            &control(&test_seed(), ControlOp::Stop, 6),
        )
        .expect("signed stop");
        assert!(!c.running());
        c.shutdown().expect("sync");
    }
    // A restart reads the counter back from flash, so the request captured
    // before it is still refused.
    let (mut c, boot) = open(&mut disk, Manual::default());
    c.boot(&boot);
    assert!(c.running(), "autostart");
    assert_eq!(
        via(
            &mut c,
            Via::Mesh,
            keys::STOP,
            &control(&test_seed(), ControlOp::Stop, 6)
        ),
        Err(HandlerError::Denied),
        "replayed across a restart"
    );
    assert!(c.running());
    via(
        &mut c,
        Via::Mesh,
        keys::STOP,
        &control(&test_seed(), ControlOp::Stop, 7),
    )
    .expect("above the last accepted");
    assert!(!c.running());
}

/// PN23 A node that cannot read its trust record does not know whether it
/// is claimed: a control request off the mesh is `Unavailable` rather
/// than guessed at (as an install is, `Service::handle`).
#[test]
fn pn23_a_node_without_a_trust_record_refuses_a_control_request_off_the_mesh() {
    let mut disk = Disk::default();
    let sectors = MemSectors::new(&mut disk).cut_after(0);
    let mut flash = SectorFlash::open(sectors, SECTORS).expect("flash");
    NorFlash::write(&mut flash, 0, &[0; 4]).expect("buffered");
    assert!(flash.sync().is_err(), "the flash is poisoned");
    let (mut c, boot) = Controller::open(
        flash,
        facts(),
        crate::limits(1024 * 1024),
        Manual::default(),
    );
    assert_eq!(boot.trust, None);
    assert_eq!(
        via(&mut c, Via::Mesh, keys::STOP, &[]),
        Err(HandlerError::Unavailable)
    );
}

/// PN23 A `sys/payload/bind` off the mesh on a claimed node must be signed
/// by the pinned key (BD2, `Context::staging`); the same record over the
/// serial port is accepted, because physical access is the authority
/// there.
#[test]
fn pn23_an_unsigned_bind_off_the_mesh_is_refused_and_over_the_serial_port_accepted() {
    let mut disk = Disk::default();
    let (mut c, boot) = open(&mut disk, Manual::default());
    c.boot(&boot);
    install(&mut c, &demo());
    // Unclaimed: trust on first use, so the mesh may bind.
    via(&mut c, Via::Mesh, keys::BIND, &bind_record(3)).expect("unclaimed bind");
    claim(&mut c);
    assert_eq!(
        via(&mut c, Via::Mesh, keys::BIND, &bind_record(4)),
        Err(HandlerError::Denied),
        "unsigned, off the mesh, claimed"
    );
    via(&mut c, Via::Serial, keys::BIND, &bind_record(4)).expect("over the serial port");
    assert_eq!(
        via(&mut c, Via::Gateway, keys::BIND, &bind_record(5)),
        Ok(Vec::new()),
        "the gateway has checked the caller itself"
    );
}

/// PN23 Where a `sys/loader/begin` arrives from decides what happens to
/// the payload that is running: off the mesh the transfer is staged beside
/// it (`Context::staging`, the firmwares' over-the-air behaviour), and
/// over the serial port and the gateway's link the payload stops first and
/// the status is `Loading`, exactly as before this.
#[test]
fn pn23_a_begin_stages_off_the_mesh_and_stops_the_payload_on_the_other_links() {
    let mut disk = Disk::default();
    let (mut c, boot) = open(&mut disk, Manual::default());
    c.boot(&boot);
    install(&mut c, &demo());
    let plan = upload_plan(&demo(), None, None).expect("plan");
    let begin = plan.first().expect("a begin");
    for v in [Via::Serial, Via::Gateway] {
        via(&mut c, Via::Serial, keys::START, &[]).expect("start");
        assert!(c.running());
        via(&mut c, v, begin.key, &begin.body).expect("begin");
        assert!(!c.running(), "{v:?} stops the payload first");
        assert_eq!(c.status(), PayloadStatus::Loading, "{v:?}");
        install(&mut c, &demo()); // finish the transfer
    }
    via(&mut c, Via::Serial, keys::START, &[]).expect("start");
    via(&mut c, Via::Mesh, begin.key, &begin.body).expect("begin off the mesh");
    assert!(c.running(), "staged beside the running payload");
    assert_eq!(c.status(), PayloadStatus::Running);
}

/// PN23 The gateway's link keeps its behaviour on a claimed node: `gw/sys`
/// matches the caller against MW_GATEWAY_UPDATERS, verifies the control
/// signature itself and then strips the body before forwarding
/// (`gateway::update::UpdateGate::admit`), so an empty `sys/payload/start`
/// there must still be taken — and must leave the control counter alone,
/// since the gateway keeps its own floor.
#[test]
fn pn23_a_claimed_node_still_takes_an_empty_start_from_the_gateway_and_the_serial_port() {
    let mut disk = Disk::default();
    let (mut c, boot) = open(&mut disk, Manual::default());
    c.boot(&boot);
    install(&mut c, &demo());
    claim(&mut c);
    assert_eq!(c.service().state().control(), ControlCounter(0));
    via(&mut c, Via::Gateway, keys::START, &[]).expect("the gateway's start");
    assert!(c.running());
    via(&mut c, Via::Serial, keys::STOP, &[]).expect("the serial port's stop");
    assert!(!c.running());
    assert_eq!(
        c.service().state().control(),
        ControlCounter(0),
        "neither link touched the counter"
    );
    via(
        &mut c,
        Via::Mesh,
        keys::START,
        &control(&test_seed(), ControlOp::Start, 1),
    )
    .expect("the mesh's first counter is still 1");
}

/// A native payload host on a directory of this test's own.
fn native_host(name: &str) -> (std::path::PathBuf, crate::native::NativeHost) {
    let dir = std::env::temp_dir().join(format!("mw-ctl-native-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let config = crate::native::NativeConfig {
        env: crate::native::passed_env(&[], |k| std::env::var_os(k)),
        stop_grace: std::time::Duration::from_millis(500),
        request_timeout: std::time::Duration::from_millis(500),
        ..crate::native::NativeConfig::default()
    };
    let host = crate::native::NativeHost::open(&dir, config, crate::service::CHIP, NODE)
        .expect("native store");
    (dir, host)
}

/// The requests of `mwctl native install` for `image` as `version`, signed
/// by the test key.
fn native_install(c: &mut Ctl<'_>, v: Via, image: &[u8], version: u32) {
    use middleware::native::{Command, keys as native};
    let release =
        mwctl::native::sign_release(&test_seed(), crate::service::CHIP, image, Version(version))
            .expect("release");
    let mut body = [0u8; 600];
    let begin = Command::Begin {
        len: image.len() as u32,
        version: Version(version),
        sha256: mwctl::sign::image_sha256(image),
    };
    let n = begin.encode_body(&mut body).unwrap();
    via(c, v, native::BEGIN, &body[..n]).expect("begin");
    let n = Command::Chunk {
        offset: 0,
        data: image,
    }
    .encode_body(&mut body)
    .unwrap();
    via(c, v, native::CHUNK, &body[..n]).expect("chunk");
    via(c, v, native::COMMIT, &release).expect("commit");
}

/// NP9: the controller routes `sys/native/*` to the host with the trust
/// the flash holds, forwards a payload key nobody else serves, sends on
/// what the native payload publishes and logs, and stops it at shutdown.
#[test]
fn np9_the_controller_gates_routes_and_carries_a_native_payload() {
    use middleware::native::{NativeInfo, StateCode, keys as native};
    use middleware::serial::frame::{Frame, MAX_RAW_FRAME, MAX_WIRE_FRAME, encode};
    let mut disk = Disk::default();
    let clock = Manual::default();
    let (mut c, boot) = open(&mut disk, clock.clone());
    // A node that takes no native payloads does not know the keys.
    assert_eq!(
        via(&mut c, Via::Serial, native::INFO, &[]),
        Err(HandlerError::NotFound)
    );
    assert!(c.native().is_none());
    let (dir, host) = native_host("np9");
    c.set_native(host);
    c.boot(&boot);
    assert!(
        logs(&c.drain())
            .iter()
            .any(|l| l == "native: none installed")
    );
    assert_eq!(c.next_wake_us(), None);
    // Unclaimed: info, and nothing else, on the serial port too.
    let info = |c: &mut Ctl<'_>| {
        NativeInfo::decode(&via(c, Via::Mesh, native::INFO, &[]).expect("info")).expect("decodes")
    };
    assert_eq!(info(&mut c).state, StateCode::Empty);
    for v in [Via::Serial, Via::Gateway, Via::Mesh] {
        assert_eq!(
            via(&mut c, v, native::START, &[]),
            Err(HandlerError::Denied),
            "{v:?}"
        );
    }
    assert!(logs(&c.drain()).iter().any(|l| l.contains("unclaimed")));
    claim(&mut c);
    // A script that publishes once, has the answer to the node's first
    // request ready, and stays.
    let wire = |f: &Frame<'_>| {
        let (mut scratch, mut out) = ([0u8; MAX_RAW_FRAME], [0u8; MAX_WIRE_FRAME]);
        let n = encode(f, &mut scratch, &mut out).unwrap();
        out[..n].to_vec()
    };
    let frames = [
        wire(&Frame::Publish {
            key: Key::from_static("app/rec/status"),
            payload: b"recording",
        }),
        wire(&Frame::Response {
            id: 1,
            result: Ok(b"healthy"),
        }),
    ]
    .concat();
    let escaped: String = frames.iter().map(|b| format!("\\{b:03o}")).collect();
    let image = format!("#!/bin/sh\necho hello >&2\nprintf '{escaped}'\nexec sleep 30\n");
    native_install(&mut c, Via::Mesh, image.as_bytes(), 1);
    assert_eq!(info(&mut c).state, StateCode::Stopped);
    // Off the mesh a start is the pinned key's signed control request.
    assert_eq!(
        via(&mut c, Via::Mesh, native::START, &[]),
        Err(HandlerError::Denied)
    );
    let start = control(&test_seed(), ControlOp::NativeStart, 5);
    via(&mut c, Via::Mesh, native::START, &start).expect("signed start");
    assert_eq!(
        via(&mut c, Via::Mesh, native::START, &start),
        Err(HandlerError::Denied),
        "a replay"
    );
    assert!(c.native().is_some_and(crate::native::NativeHost::running));
    assert!(c.next_wake_us().is_some(), "the child is looked at");
    // A key that is not the node's own and that no WASM payload serves is
    // the native payload's; its answer comes back, and what it published
    // and logged before leaves through the outbox.
    assert_eq!(
        via(&mut c, Via::Serial, Key::from_static("app/rec/health"), b""),
        Ok(b"healthy".to_vec())
    );
    let mut outs = c.drain();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !logs(&outs).iter().any(|l| l == "native: | hello") {
        assert!(std::time::Instant::now() < deadline, "{:?}", logs(&outs));
        std::thread::sleep(crate::native::POLL);
        c.poll();
        outs.extend(c.drain());
    }
    assert_eq!(on(&outs, "app/rec/status"), [b"recording"]);
    assert!(
        logs(&outs)
            .iter()
            .any(|l| l.starts_with("native: started version 1"))
    );
    // The node's own keys stay the node's.
    let reply = req(&mut c, "sys/info", &[]).expect("info");
    let i = DeviceInfo::decode(&reply).expect("decodes");
    assert!(i.caps.contains(Caps::SERVE));
    // A publication from a link is handed on (and never a `sys/` one).
    c.publication(Key::from_static("app/rec/cmd"), b"x");
    c.publication(Key::from_static("sys/log"), b"x");
    assert_eq!(c.dropped(), 0);
    // The end of the node ends the child.
    c.shutdown().expect("shutdown");
    assert!(!c.native().is_some_and(crate::native::NativeHost::running));
    assert!(
        logs(&c.drain())
            .iter()
            .any(|l| l.contains("stopped (node shutting down)"))
    );
    // With no native payload running the key is nobody's again.
    assert_eq!(
        via(&mut c, Via::Serial, Key::from_static("app/rec/health"), b""),
        Err(HandlerError::NotFound)
    );
    drop(c);
    let _ = std::fs::remove_dir_all(&dir);
}
