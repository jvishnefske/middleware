//! egui_kittest UI tests for M9: a remote deploy target, live telemetry in
//! the Scope pane, and what that telemetry is worth against the simulation.
//!
//! Driven through accesskit queries like `ui.rs` and `deploy.rs`, and
//! **natively**. That is the point of the two seams
//! ([`DeployBackend`](aluda_app::deploy::DeployBackend) and
//! [`LiveSource`](aluda_app::live::LiveSource)): every branch — the
//! endpoint session, an expired sign-in, a node whose allowlist is short,
//! a live trace beside a simulated one — is driven on a test runner with
//! no browser, no socket and no node. Everything inside
//! `#[cfg(target_arch = "wasm32")]` is never instrumented, so the logic
//! worth testing deliberately lives outside it.
//!
//! What these tests do **not** claim: that a real endpoint answers. The
//! endpoint is middleware's subsystem with its own tests
//! (`middleware/wsgw/`, `middleware/web/test/wsgw.test.ts`), the figures
//! it was measured at are pinned from its own document
//! (`aluda_app::remote::ROUND_TRIP`), and no rung is claimed by any of it:
//! no closed-loop run against the goldens has been made through it.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use aluda_app::AludaApp;
use aluda_app::deploy::{
    Capabilities, DeployEvent, DeployOutcome, DeployState, DeployTarget, FakeBackend, FakeRequests,
    SignIn, Template,
};
use aluda_app::live::{FakeLive, LiveEvent, LiveState, LiveStatus, Session};
use aluda_app::remote;
use aluda_app::state::RunResult;
use aluda_payload_image::{TEMPLATE_PARAMS, param_block, patch};
use aluda_robot_core::CtrlParams;
use aluda_sim::robot::{reference_scenarios, run_scenario};
use eframe::egui;
use egui_kittest::Harness;
use egui_kittest::kittest::{NodeT as _, Queryable as _};

/// A test endpoint and node. The address is https and the node is 16
/// lowercase hex digits, which is what the page requires before it will
/// offer to reach anything (`aluda_app::remote`).
const ENDPOINT: &str = "https://wsgw.example.com";
const NODE: &str = "00000000000000a1";

/// What the endpoint says it authenticated the page as: the verified
/// address its token introspection reported, which is the identifier
/// `MW_WSGW_ALLOW` is written in (middleware `web/src/mesh/wsgw.ts`
/// `WsgwReady`). Transport-asserted, and the page says so.
const OPERATOR: &str = "operator@example.com";

/// The same synthetic template the M8 deploy tests patch: the 56 sentinel
/// bytes surrounded by filler, which is all `locate` looks for. That a
/// patched *real* template equals a baked build is proven where the
/// toolchain runs, not here.
const FAKE_OFFSET: usize = 64;

fn fake_template() -> Vec<u8> {
    let mut bytes = vec![0xAAu8; FAKE_OFFSET];
    bytes.extend_from_slice(&param_block(&TEMPLATE_PARAMS));
    bytes.extend_from_slice(&[0xBBu8; 32]);
    bytes
}

/// The harness `deploy.rs` uses: the full production UI, at a window large
/// enough that the Deploy pane's lower sections are inside its scroll
/// clip rect (kittest does not scroll).
fn harness(app: AludaApp) -> Harness<'static, AludaApp> {
    Harness::builder()
        .with_size(egui::Vec2::new(2000.0, 1400.0))
        .with_accessibility_check(false)
        .build_ui_state(|ui, app: &mut AludaApp| app.show(ui), app)
}

/// An app with a remote target configured, a scripted deploy backend and a
/// scripted live source, with the Deploy tab up.
fn remote_harness(
    backend: FakeBackend,
    live: FakeLive,
    signed_in: bool,
) -> (Harness<'static, AludaApp>, FakeRequests) {
    let requests = backend.requests();
    let mut app = AludaApp::default();
    app.state.deploy = DeployState::with(
        Box::new(backend),
        Template::from_bytes("fixture bytes", fake_template()),
    );
    app.state
        .deploy
        .select_target(DeployTarget::remote(ENDPOINT, NODE));
    app.state.deploy.issuer = "https://idp.example.com/realms/mw".to_owned();
    if signed_in {
        app.state.deploy.sign_in = SignIn::In;
    }
    app.state.live = LiveState::with(Box::new(live));
    let mut h = harness(app);
    h.run_ok();
    h.get_by_label("Deploy").click();
    h.run_ok();
    (h, requests)
}

/// Every rendered label, joined — for the assertions that are about what
/// the UI must *not* say anywhere.
///
/// `Role::Label` nodes keep their text in accesskit's `value` rather than
/// its `label` (kittest's own filter does the same check), so both are
/// read: a text sweep that quietly found nothing would make every negative
/// assertion over it vacuous.
fn all_labels(h: &Harness<'static, AludaApp>) -> String {
    let text = h
        .query_all_by_label_contains("")
        .filter_map(|node| {
            let node = node.accesskit_node();
            node.label().or_else(|| node.value())
        })
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        text.contains("Live telemetry"),
        "the text sweep must actually see the pane, or every assertion over it is vacuous"
    );
    text
}

fn pose_bytes(x: f64, y: f64, theta: f64) -> Vec<u8> {
    let mut out = Vec::with_capacity(24);
    for v in [x, y, theta] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

fn wheels_bytes(r: f64, l: f64) -> Vec<u8> {
    let mut out = Vec::with_capacity(16);
    for v in [r, l] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out
}

fn publication(key: &str, payload: Vec<u8>, at_ms: f64) -> LiveEvent {
    LiveEvent::Publication {
        key: key.to_owned(),
        payload,
        at_ms,
    }
}

/// The `ready` envelope of a node whose endpoint session carries
/// everything a deploy needs.
fn full_session() -> Session {
    let mut keys: Vec<String> = remote::DEPLOY_KEYS
        .iter()
        .map(|k| (*k).to_owned())
        .collect();
    keys.extend(remote::READ_KEYS.iter().map(|k| (*k).to_owned()));
    Session {
        node: NODE.to_owned(),
        abi: 10,
        operator: OPERATOR.to_owned(),
        keys,
        telemetry: vec!["app/robot/".to_owned()],
    }
}

/// AL-WEB-12. A remote node answers through the endpoint, and the pane
/// reports which node it reached and what ABI it speaks — transport,
/// node, ABI, allowlist size, telemetry expressions.
///
/// The negative path is the one that matters most here: a mistyped node id
/// or a plain-http endpoint must be refused **in the page**, before a
/// sign-in is spent on it.
#[test]
fn web_remote_node_answers_through_the_endpoint() {
    let live = FakeLive::scripted(vec![
        LiveEvent::Ready(full_session()),
        publication("app/robot/pose", pose_bytes(0.0, 0.0, 1.5), 1_000.0),
    ]);
    let starts = live.starts();
    let (mut h, _requests) = remote_harness(FakeBackend::new(Capabilities::ALL), live, true);

    // The Destination section says where this goes, by transport name.
    h.get_by_label_contains("transport: wsgw-mesh");
    h.get_by_label_contains("this browser can deploy to a remote node through the endpoint");

    h.get_by_label("Watch telemetry").click();
    h.run_ok();

    // The session was opened to exactly the configured target.
    assert_eq!(starts.borrow().len(), 1, "one click, one session");
    assert_eq!(
        starts.borrow()[0],
        DeployTarget::remote(ENDPOINT, NODE),
        "the endpoint and node the page was pointed at"
    );

    // And the Scope pane reports what answered.
    h.get_by_label_contains("Live telemetry");
    h.get_by_label_contains(&format!(
        "transport: wsgw-mesh · node {NODE} through {ENDPOINT}"
    ));
    h.get_by_label_contains(&format!("node {NODE} · ABI 10"));
    h.get_by_label_contains("10 keys allowed · 1 telemetry expressions");
    h.get_by_label("watching");
    assert_eq!(
        h.state().state.live.session.as_ref().map(|s| s.abi),
        Some(10)
    );
    assert_eq!(h.state().state.live.samples, 3, "one pose, three signals");

    // Negative: a mistyped node id is refused in the page, and no action
    // is offered that could only fail.
    let mut app = AludaApp::default();
    app.state.deploy = DeployState::with(
        Box::new(FakeBackend::new(Capabilities::ALL)),
        Template::from_bytes("fixture bytes", fake_template()),
    );
    app.state.deploy.sign_in = SignIn::In;
    app.state
        .deploy
        .select_target(DeployTarget::remote(ENDPOINT, "00000000000000A1"));
    let mut h = harness(app);
    h.run_ok();
    h.get_by_label("Deploy").click();
    h.run_ok();
    // Reported in both places it matters: the capability line for the
    // selected target, and the Destination fields themselves.
    assert!(
        h.query_all_by_label_contains("is not a node id: 16 lowercase hex digits")
            .count()
            >= 1,
        "a mistyped node id must be named on the pane"
    );
    assert!(
        h.query_by_label("Watch telemetry").is_none(),
        "an unusable target must not be offered a session"
    );
    assert!(
        h.query_by_label("Sign and upload").is_none(),
        "nor a deploy"
    );
    h.get_by_label_contains("deploying needs a reachable endpoint");

    // And a plain-http endpoint, for the same reason the bearer is sent
    // as a header: it must not cross an unencrypted hop.
    let mut app = AludaApp::default();
    app.state
        .deploy
        .select_target(DeployTarget::remote("http://wsgw.example.com", NODE));
    let mut h = harness(app);
    h.run_ok();
    h.get_by_label("Deploy").click();
    h.run_ok();
    assert!(
        h.query_all_by_label_contains("plain http is allowed only to localhost")
            .count()
            >= 1,
        "a plain-http endpoint must be named on the pane"
    );
}

/// AL-WEB-13. A payload signed in the page uploads to a remote node
/// through the endpoint: the same bytes as the Web Serial path, with the
/// target carried on the request, and the outcome reported from the one
/// event stream.
///
/// The negative path: without a sign-in there is no deploy action at all,
/// and calling `deploy()` anyway refuses in words that read as a sign-in
/// to redo rather than as a node that is not answering.
#[test]
fn web_signed_upload_starts_remotely() {
    let outcome = DeployOutcome {
        version: Some(9),
        fingerprint: Some("0123456789abcdef".to_owned()),
        node_id: Some(NODE.to_owned()),
    };
    let (mut h, requests) = remote_harness(
        FakeBackend::scripted(
            Capabilities::ALL,
            vec![
                DeployEvent::Note(format!("endpoint session open to node {NODE}")),
                DeployEvent::Progress {
                    done: 96,
                    total: 96,
                },
                DeployEvent::Done(outcome.clone()),
            ],
        ),
        FakeLive::scripted(vec![]),
        true,
    );

    h.get_by_label("Generate payload").click();
    h.run_ok();
    h.get_by_label("Sign and upload").click();
    h.run_ok();

    let started = requests.borrow();
    assert_eq!(started.len(), 1, "one deploy, one request");
    // The bytes are the Web Serial path's bytes: the image is
    // target-independent (the binding record is what differs between
    // rungs), so a remote deploy is the same `patch` output.
    assert_eq!(
        started[0].image,
        patch(&fake_template(), &CtrlParams::DEFAULT).unwrap(),
        "a remote deploy uploads exactly the in-page image"
    );
    assert_eq!(
        started[0].target,
        DeployTarget::remote(ENDPOINT, NODE),
        "and it carries where it is going"
    );
    assert_eq!(started[0].target.transport(), "wsgw-mesh");
    drop(started);

    h.get_by_label("deployed");
    h.get_by_label_contains(&format!(
        "signed version 9 · key 0123456789abcdef · node {NODE}"
    ));
    h.get_by_label_contains(&format!("endpoint session open to node {NODE}"));
    assert_eq!(h.state().state.deploy.result, Some(Ok(outcome)));

    // Negative: no sign-in, no action.
    let (mut h, requests) = remote_harness(
        FakeBackend::new(Capabilities::ALL),
        FakeLive::scripted(vec![]),
        false,
    );
    h.get_by_label("Generate payload").click();
    h.run_ok();
    assert!(
        h.query_by_label("Sign and upload").is_none(),
        "a remote deploy without a sign-in must not be offered"
    );
    h.get_by_label_contains("deploying to a remote node needs a sign-in");
    assert!(requests.borrow().is_empty());

    // And the state's own refusal, for the callers the pane does not
    // gate: it reads as a sign-in to redo (AL-WEB-16's rule).
    h.state_mut().state.deploy.deploy();
    let refusal = h
        .state()
        .state
        .deploy
        .refusal()
        .expect("deploying without a sign-in must refuse");
    assert!(refusal.needs_sign_in(), "{:?}", refusal);
    assert!(
        refusal.text().contains("sign in first"),
        "{}",
        refusal.text()
    );
    assert!(requests.borrow().is_empty(), "and nothing was uploaded");
}

/// AL-WEB-15. The browser-to-endpoint round trip is measured and reported,
/// with the clock's own coarseness and the endpoint's measured figures
/// beside it — and **no rung is claimed** anywhere on the pane.
#[test]
fn web_endpoint_latency_is_measured() {
    // The endpoint's own figures, from `middleware/docs/wsgw.md` §7 and
    // pinned by `the_measured_endpoint_figures_are_the_pinned_ones`.
    assert_eq!(remote::ROUND_TRIP.mean_ms, 1.014);
    assert_eq!(remote::ROUND_TRIP.p95_ms, 1.847);
    assert_eq!(remote::ROUND_TRIP.p99_ms, 2.304);
    assert_eq!(remote::MEASURED_PROFILE, "release");

    let live = FakeLive::scripted(vec![
        LiveEvent::Ready(full_session()),
        LiveEvent::Probe(1.5),
        LiveEvent::Probe(0.9),
        LiveEvent::Probe(2.4),
    ]);
    let probes = live.probes();
    let (mut h, _requests) = remote_harness(FakeBackend::new(Capabilities::ALL), live, true);

    h.get_by_label("Watch telemetry").click();
    h.run_ok();

    // Before any probe lands the pane says it is not measured rather than
    // showing a zero.
    let summary = aluda_sim::stats::Summary::of(&[1.5, 0.9, 2.4]);
    assert_eq!(summary.n, 3);
    assert_eq!(summary.min_ms, 0.9);
    assert_eq!(summary.max_ms, 2.4);
    assert_eq!(summary.p95_ms, 2.4, "nearest rank on three samples");
    h.get_by_label_contains(&format!(
        "round trip: n = 3 · min {:.3} · mean {:.3} · p95 {:.3} · max {:.3} ms",
        summary.min_ms, summary.mean_ms, summary.p95_ms, summary.max_ms
    ));
    assert_eq!(h.state().state.live.latency, summary);

    // The probe action asks for exactly one measurement per click, and
    // never a retry: a resend would be measured inside the same round
    // trip and the figure would be a fiction.
    h.get_by_label("Probe").click();
    h.run_ok();
    assert_eq!(probes.get(), 1, "one click, one probe");

    // The honest reading is on screen beside the figures.
    h.get_by_label_contains("performance.now()");
    h.get_by_label_contains("1.014");
    h.get_by_label_contains("release");
    h.get_by_label_contains("read-only telemetry");
    let labels = all_labels(&h);
    assert!(
        !labels.contains("C7"),
        "no rung may be named, claimed or reserved on the pane:\n{labels}"
    );
    assert!(
        labels.contains("no rung is claimed"),
        "and the page says so in those words:\n{labels}"
    );

    // Negative: a session with no probes says so rather than reporting a
    // zero-millisecond round trip.
    let (mut h, _requests) = remote_harness(
        FakeBackend::new(Capabilities::ALL),
        FakeLive::scripted(vec![LiveEvent::Ready(full_session())]),
        true,
    );
    h.get_by_label("Watch telemetry").click();
    h.run_ok();
    h.get_by_label_contains("round trip: not measured yet");
    assert_eq!(h.state().state.live.latency.n, 0);
}

/// AL-WEB-16. An expired or absent sign-in is reported as a sign-in to
/// redo, never as an offline node — and a dropped connection is reported
/// as what it is, with no reconnect and no retry.
#[test]
fn web_expired_session_reports_clearly() {
    // middleware's own wording, verbatim (`web/src/trust/oidc.ts`,
    // `web/src/mesh/wsgw.ts`), pinned against the sibling checkout by
    // `the_sign_in_wordings_are_middlewares`.
    let expired = "the sign-in to https://idp.example.com has expired: sign in again (this \
                   page keeps no refresh token)";
    let (mut h, _requests) = remote_harness(
        FakeBackend::new(Capabilities::ALL),
        FakeLive::scripted(vec![LiveEvent::Closed(Some(expired.to_owned()))]),
        true,
    );
    h.get_by_label("Watch telemetry").click();
    h.run_ok();

    h.get_by_label_contains(&format!("session ended: {expired}"));
    h.get_by_label_contains("the sign-in is what expired, not the node");
    let labels = all_labels(&h);
    assert!(
        !labels.to_lowercase().contains("offline"),
        "an expired sign-in must never be reported as an offline node:\n{labels}"
    );
    assert_eq!(
        h.state().state.live.status,
        LiveStatus::Closed(Some(expired.to_owned())),
        "and the reason is kept verbatim"
    );

    // A dropped connection is the other thing, and must not be reported
    // as a sign-in: nothing reconnects, because a resent signed commit is
    // a replay the node refuses (docs/fleet-rung.md §6.1, §11.4).
    let dropped = "the gateway closed the connection (code 1006): reconnect by calling \
                   wsgwPort() again";
    let live = FakeLive::scripted(vec![
        publication("app/robot/pose", pose_bytes(1.0, 2.0, 0.5), 0.0),
        LiveEvent::Closed(Some(dropped.to_owned())),
    ]);
    let starts = live.starts();
    let (mut h, _requests) = remote_harness(FakeBackend::new(Capabilities::ALL), live, true);
    h.get_by_label("Watch telemetry").click();
    for _ in 0..4 {
        h.run_ok();
    }
    h.get_by_label_contains(&format!("session ended: {dropped}"));
    h.get_by_label_contains("a resent signed commit is a replay");
    assert_eq!(
        starts.borrow().len(),
        1,
        "a dropped session must not be reopened: no frame may reconnect it"
    );
    // The trace it did collect stays on screen.
    assert_eq!(h.state().state.live.samples, 3);
    assert!(
        h.query_by_label("Probe").is_none(),
        "a closed session offers no probe action"
    );

    // A sign-in that fails reports the provider's words and offers the
    // sign-in again, rather than a node diagnosis.
    let (mut h, _requests) = remote_harness(
        FakeBackend::scripted(
            Capabilities::ALL,
            vec![DeployEvent::SignedIn(SignIn::Failed(expired.to_owned()))],
        ),
        FakeLive::scripted(vec![]),
        false,
    );
    h.get_by_label("Sign in").click();
    h.run_ok();
    h.get_by_label_contains(&format!("sign-in failed: {expired}"));
    h.get_by_label_contains("sign in again and retry");
    assert_eq!(
        h.state().state.deploy.sign_in,
        SignIn::Failed(expired.to_owned())
    );
}

/// AL-WEB-17. A key the endpoint's allowlist does not carry is refused in
/// the page, before the first frame is sent — and the refusal names both
/// gates that could be withholding it, because a denial at either looks
/// identical from here (`middleware/docs/wsgw.md` §8).
#[test]
fn web_endpoint_allowlist_refuses_unlisted_keys() {
    // A session whose allowlist is missing `sys/loader/commit`: the
    // upload would reach the last step and stall there.
    let mut short = full_session();
    short.keys.retain(|k| k != "sys/loader/commit");
    let (mut h, _requests) = remote_harness(
        FakeBackend::new(Capabilities::ALL),
        FakeLive::scripted(vec![LiveEvent::Ready(short.clone())]),
        true,
    );
    h.get_by_label("Watch telemetry").click();
    h.run_ok();

    h.get_by_label_contains("does not carry sys/loader/commit");
    h.get_by_label_contains("MW_WSGW_ALLOW_KEYS");
    h.get_by_label_contains("MW_GATEWAY_SYS_ALLOW");
    h.get_by_label_contains("neither logs anything");
    assert_eq!(
        remote::missing_deploy_keys(&short.keys),
        ["sys/loader/commit"]
    );

    // The full list carries a deploy, and says nothing about allowlists.
    let (mut h, _requests) = remote_harness(
        FakeBackend::new(Capabilities::ALL),
        FakeLive::scripted(vec![LiveEvent::Ready(full_session())]),
        true,
    );
    h.get_by_label("Watch telemetry").click();
    h.run_ok();
    assert!(
        h.query_by_label_contains("does not carry").is_none(),
        "a complete allowlist must not be reported as incomplete"
    );
    assert_eq!(remote::deploy_refusal(&full_session().keys), None);

    // And a key off the list is not asked for at all. `sys/trust/claim`
    // is the one that matters: claiming a node needs physical presence,
    // and the endpoint refuses it by classification whatever any
    // allowlist says — so the page never sends it either.
    let listed = full_session().keys;
    assert!(
        !listed.iter().any(|k| k == "sys/trust/claim"),
        "the endpoint's default list must never carry claiming"
    );
    let refusal = remote::check_key(&listed, "sys/trust/claim")
        .expect_err("claiming must be refused in the page");
    assert!(refusal.contains("sys/trust/claim"), "{refusal}");
    assert!(refusal.contains("allowlist"), "{refusal}");
    assert!(
        remote::check_key(&listed, "sys/loader/commit").is_ok(),
        "a listed key is asked for"
    );
}

/// AL-WEB-18. The live trace is plotted beside the simulated one and
/// judged against it: the §7.5 trajectory rows with their tolerances, the
/// timing rows reported and not judged, and **no verdict at all** when
/// there is no simulated run to compare against.
///
/// The live samples here are the simulated run's own traces replayed as
/// publications, which is what makes the judged deltas exactly zero —
/// bit-for-bit, not within a tolerance. It is also the only way to get a
/// deterministic live trace without a node: what is under test is the
/// comparison, not the robot.
#[test]
fn web_live_trace_is_verdicted_against_the_simulation() {
    let scenario = reference_scenarios()
        .into_iter()
        .find(|s| s.name == "tc1_nominal")
        .expect("the reference scenarios include tc1_nominal");
    let (report, recorder) = run_scenario(&scenario);

    // Replay every full-rate sample as a publication, 1 ms apart, so the
    // live trace is the simulated trace.
    let xs = recorder.trace("x").expect("x");
    let ys = recorder.trace("y").expect("y");
    let th = recorder.trace("theta").expect("theta");
    let wr = recorder.trace("w_r").expect("w_r");
    let wl = recorder.trace("w_l").expect("w_l");
    assert_eq!(xs.len(), 15_001, "the 15 s reference scenario at 1 ms");
    let mut events: Vec<LiveEvent> = vec![LiveEvent::Ready(full_session())];
    for i in 0..xs.len() {
        let at_ms = xs[i].0 * 1000.0;
        events.push(publication(
            "app/robot/pose",
            pose_bytes(xs[i].1, ys[i].1, th[i].1),
            at_ms,
        ));
        events.push(publication(
            "app/robot/wheels",
            wheels_bytes(wr[i].1, wl[i].1),
            at_ms,
        ));
    }

    let mut app = AludaApp::default();
    app.state
        .deploy
        .select_target(DeployTarget::remote(ENDPOINT, NODE));
    app.state.deploy.sign_in = SignIn::In;
    app.state.live = LiveState::with(Box::new(FakeLive::scripted(events)));
    app.state.insert_result(RunResult {
        name: scenario.name.clone(),
        report: report.clone(),
        recorder,
    });
    app.state.live.start(DeployTarget::remote(ENDPOINT, NODE));
    let mut h = harness(app);
    h.run_ok();

    // Every sample landed (the cap is exactly the reference length).
    assert_eq!(
        h.state()
            .state
            .live
            .recorder
            .trace("x")
            .map(<[(f64, f64)]>::len),
        Some(15_001)
    );
    assert!(
        !h.state().state.live.full(),
        "a reference-length trace must fit without overflowing"
    );
    assert_eq!(h.state().state.live.covered_s(), 15.0);

    // The verdict: judged, passing, with the three trajectory deltas
    // exactly zero.
    let comparison = h.state().state.live_comparison();
    assert!(comparison.is_pass(), "{comparison:?}");
    let verdict = comparison.verdict().expect("a complete trace is judged");
    for name in ["final_error_m", "path_length_m", "final_heading_rad"] {
        let row = verdict.rows.iter().find(|r| r.name == name).expect(name);
        assert_eq!(
            row.delta.map(f64::to_bits),
            Some(0.0_f64.to_bits()),
            "{name}: a replayed simulated trace must be bit-identical, not merely close"
        );
        assert!(row.tolerance.is_some(), "{name} is judged");
        assert!(row.pass);
    }
    // The timing rows are reported and not judged — and this is why: the
    // node publishes per plant step here, so a per-publication saturation
    // count is ten times the per-interval golden. A judged row would fail
    // for a reason that has nothing to do with the robot.
    let n_lim = verdict
        .rows
        .iter()
        .find(|r| r.name == "n_lim")
        .expect("n_lim");
    assert_eq!(n_lim.tolerance, None, "reported, not judged");
    assert!(n_lim.pass);
    assert_eq!(n_lim.golden, Some(f64::from(report.n_lim)));
    assert_eq!(
        n_lim.measured,
        Some(f64::from(report.n_lim) * 10.0),
        "ten plant steps per controller interval"
    );

    // The Scope pane shows it, and says it is not a rung.
    h.get_by_label_contains("Live telemetry");
    h.get_by_label_contains("live trace matches tc1_nominal within the §7.5 trajectory");
    h.get_by_label_contains("Not a rung");
    h.get_by_label_contains("final_error_m");
    assert_eq!(
        h.query_all_by_label_contains("reported, not judged")
            .count(),
        4,
        "four informative rows: t2cm, n_lim, wheel-limit time and min distance"
    );
    let labels = all_labels(&h);
    assert!(!labels.contains("C7"), "no rung may be named:\n{labels}");

    // The live series is drawn beside the simulated one, under the same
    // name plus `(live)` — one line per series so the legend says which
    // is which.
    assert_eq!(aluda_app::panes::scope::live_label("x"), "x (live)");
    // The plot's legend is in the accesskit tree, so this asserts the
    // second *line* exists and not merely that the label function does:
    // `x` is enabled by default, so its unit group has both series.
    h.get_by_label_contains("x (live)");

    // Negative: the same live trace with no simulated run is no verdict
    // at all, said in those words, and not a pass.
    let mut app = AludaApp::default();
    app.state.live = LiveState::with(Box::new(FakeLive::scripted(vec![
        LiveEvent::Ready(full_session()),
        publication("app/robot/pose", pose_bytes(0.5, 0.5, 1.0), 0.0),
    ])));
    app.state.live.start(DeployTarget::remote(ENDPOINT, NODE));
    let mut h = harness(app);
    h.run_ok();
    assert!(h.state().state.results.is_empty(), "no simulated run");
    let comparison = h.state().state.live_comparison();
    assert!(
        !comparison.is_pass(),
        "no baseline must never read as a pass: {comparison:?}"
    );
    assert!(comparison.verdict().is_none(), "and show no rows");
    h.get_by_label_contains("no simulated run to compare against");
    h.get_by_label_contains("rather than a pass");
    // The live trace is still plotted and still counted.
    assert_eq!(h.state().state.live.samples, 3);
}

/// A partial live trace is reported and not judged: the §4.1 metrics are
/// defined over a whole run, so three seconds of a fifteen second
/// scenario would fail every row for the wrong reason.
#[test]
fn web_partial_live_trace_is_not_judged() {
    let scenario = reference_scenarios()
        .into_iter()
        .find(|s| s.name == "tc1_nominal")
        .expect("tc1_nominal");
    let (report, recorder) = run_scenario(&scenario);
    let xs = recorder.trace("x").expect("x").to_vec();
    let ys = recorder.trace("y").expect("y").to_vec();
    let th = recorder.trace("theta").expect("theta").to_vec();

    // The first three seconds only.
    let mut events: Vec<LiveEvent> = vec![LiveEvent::Ready(full_session())];
    for i in 0..3_000 {
        events.push(publication(
            "app/robot/pose",
            pose_bytes(xs[i].1, ys[i].1, th[i].1),
            xs[i].0 * 1000.0,
        ));
    }

    let mut app = AludaApp::default();
    app.state.live = LiveState::with(Box::new(FakeLive::scripted(events)));
    app.state.insert_result(RunResult {
        name: scenario.name.clone(),
        report,
        recorder,
    });
    app.state.live.start(DeployTarget::remote(ENDPOINT, NODE));
    let mut h = harness(app);
    h.run_ok();

    let comparison = h.state().state.live_comparison();
    assert!(!comparison.is_pass(), "a partial trace is not a pass");
    let verdict = comparison.verdict().expect("the rows are still shown");
    assert!(
        verdict.rows.iter().all(|r| r.tolerance.is_none()),
        "nothing is judged while the trace is short"
    );
    h.get_by_label_contains("of tc1_nominal's 15.00 s");
    h.get_by_label_contains("none is judged");
}

/// AL-WEB-20. The operator the endpoint says it authenticated the page as
/// is shown, with **who asserted it** attached, and an endpoint that
/// disclosed none says so in words.
///
/// The qualifier is the requirement, not the name: the endpoint checked
/// the bearer and the node never learns the result, so an unqualified
/// address beside the node id — which the node itself answered with —
/// would read as an authenticated identity this deploy is attributable
/// to. It is not; that stays the payload signing key the node pinned
/// (`docs/fleet-rung.md` §3.5). This is also why AL-WEB-14 is still
/// planned: a record naming this field would have to label it the same
/// way, and it has no record to be written into yet.
#[test]
fn web_endpoint_operator_is_reported_as_asserted() {
    let live = FakeLive::scripted(vec![
        LiveEvent::Ready(full_session()),
        publication("app/robot/pose", pose_bytes(0.0, 0.0, 1.5), 1_000.0),
    ]);
    let (mut h, _requests) = remote_harness(FakeBackend::new(Capabilities::ALL), live, true);
    h.get_by_label("Watch telemetry").click();
    h.run_ok();

    assert_eq!(
        h.state()
            .state
            .live
            .session
            .as_ref()
            .map(|s| s.operator.clone()),
        Some(OPERATOR.to_owned()),
        "the `ready` envelope's operator reaches the state"
    );
    h.get_by_label_contains(&format!("operator: {OPERATOR}, asserted by the endpoint"));
    let labels = all_labels(&h);
    assert!(
        labels.contains("not by the node"),
        "the page must say who did not assert it:\n{labels}"
    );

    // An endpoint that disclosed none: said in words, because a blank
    // would read as "nobody is signed in" — the one thing it cannot
    // mean, since the session is open and a bearer was accepted.
    let mut session = full_session();
    session.operator = String::new();
    let mut app = AludaApp::default();
    app.state.live = LiveState::with(Box::new(FakeLive::scripted(vec![
        LiveEvent::Ready(session),
        publication("app/robot/pose", pose_bytes(0.0, 0.0, 1.5), 1_000.0),
    ])));
    app.state.live.start(DeployTarget::remote(ENDPOINT, NODE));
    let mut h = harness(app);
    h.run_ok();
    h.get_by_label_contains("operator: none disclosed by the endpoint");
    let labels = all_labels(&h);
    assert!(
        !labels.contains("operator: ,"),
        "an absent operator must never be rendered as an empty name:\n{labels}"
    );
}

/// AL-WEB-23. While a session is open the Deploy pane offers no second
/// `Watch telemetry`, and says where the controls for the open one are.
///
/// Starting a second watch closes the first (`LiveState::start`), which
/// discards the trace a verdict was computed over and spends a ticket and
/// a session to do it. The control that ends a watch therefore lives in
/// the Scope pane, next to the trace it would throw away.
#[test]
fn only_one_watch_is_offered_while_a_session_is_open() {
    let live = FakeLive::scripted(vec![
        LiveEvent::Ready(full_session()),
        publication("app/robot/pose", pose_bytes(0.0, 0.0, 1.5), 1_000.0),
    ]);
    let starts = live.starts();
    let (mut h, _requests) = remote_harness(FakeBackend::new(Capabilities::ALL), live, true);

    h.get_by_label("Watch telemetry").click();
    h.run_ok();
    assert_eq!(starts.borrow().len(), 1);

    // The Deploy pane, which is the tab the harness is on.
    assert!(
        h.query_by_label("Watch telemetry").is_none(),
        "a second Watch would close the session the first one opened"
    );
    h.get_by_label_contains("already watching: the Scope pane has Probe and Stop watching");

    // And the named controls are really there: stopping ends the session,
    // after which the Deploy pane offers a watch again.
    h.get_by_label("Stop watching").click();
    h.run_ok();
    assert_eq!(
        h.state().state.live.status,
        LiveStatus::Closed(None),
        "the operator's own close"
    );
    h.get_by_label("Deploy").click();
    h.run_ok();
    h.get_by_label("Watch telemetry").click();
    h.run_ok();
    assert_eq!(
        starts.borrow().len(),
        2,
        "a closed session may be replaced by a fresh one"
    );
}
