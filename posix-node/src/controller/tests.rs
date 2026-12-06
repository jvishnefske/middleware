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
