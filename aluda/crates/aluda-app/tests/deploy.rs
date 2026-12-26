//! egui_kittest UI tests for the Deploy pane (M8).
//!
//! Driven through accesskit queries like `ui.rs`, and natively: the point
//! of the [`DeployBackend`](aluda_app::deploy::DeployBackend) seam is that
//! every branch of the pane — including the browser-capability branches —
//! can be driven on a test runner with no browser at all.
//!
//! The template these tests patch is **synthetic**: the 56 sentinel bytes
//! of [`aluda_payload_image::param_block`] of
//! [`aluda_payload_image::TEMPLATE_PARAMS`] surrounded by filler, which is
//! all [`aluda_payload_image::locate`] looks for. That a patched *real*
//! template equals a baked build of the same parameter set is proven where
//! the toolchain runs — `template_patching_equals_a_baked_build` in
//! `aluda-codegen-wasm` and the SIL rung C3 gate — not here, and these
//! tests deliberately do not read `ALUDA_PAYLOAD_TEMPLATE` so they assert
//! the same thing in every run.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use aluda_app::AludaApp;
use aluda_app::deploy::{
    Capabilities, DeployEvent, DeployOutcome, DeployState, DeployTarget, FakeBackend, FakeRequests,
    Template, hex,
};
use aluda_app::site::{Site, SiteConfig, SiteSource};
use aluda_payload_image::{
    CHANNEL_KEYS, ImageError, PARAM_BLOCK_LEN, TEMPLATE_PARAMS, image_sha256, param_block, patch,
    standard_binding,
};
use aluda_robot_core::CtrlParams;
use eframe::egui;
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable as _;

/// Harness over the full production UI ([`AludaApp::show`]) at `ui.rs`'s
/// window size, including its disabled accessibility completeness check
/// (panes contain intentionally unnamed widgets: plots, spinners, grid
/// filler).
fn harness(app: AludaApp) -> Harness<'static, AludaApp> {
    sized_harness(app, egui::Vec2::new(1400.0, 900.0))
}

/// The same harness at a chosen window size.
///
/// The Deploy pane lives in the 22%-wide left tile, so at `ui.rs`'s
/// 1400x900 its lower sections sit below the pane's `ScrollArea` clip
/// rect: their nodes are in the accesskit tree, but egui rejects a
/// pointer outside the clip rect, so a *click* on them does nothing (a
/// real user scrolls; kittest does not). The deploy tests therefore open
/// a larger window. The production layout is untouched.
fn sized_harness(app: AludaApp, size: egui::Vec2) -> Harness<'static, AludaApp> {
    Harness::builder()
        .with_size(size)
        .with_accessibility_check(false)
        .build_ui_state(|ui, app: &mut AludaApp| app.show(ui), app)
}

/// Offset of the sentinel parameter block in [`fake_template`].
const FAKE_OFFSET: usize = 64;

/// A stand-in template image (see the module docs).
fn fake_template() -> Vec<u8> {
    let mut bytes = vec![0xAAu8; FAKE_OFFSET];
    bytes.extend_from_slice(&param_block(&TEMPLATE_PARAMS));
    bytes.extend_from_slice(&[0xBBu8; 32]);
    bytes
}

/// An app whose Deploy pane is wired to `backend` and `template`, with the
/// Deploy tab brought up (it is tabbed behind the ModelTree, exactly as
/// the Scenarios pane is).
///
/// Returns the harness and a handle on the requests the pane hands to the
/// backend.
fn deploy_harness(
    backend: FakeBackend,
    template: Template,
) -> (Harness<'static, AludaApp>, FakeRequests) {
    let requests = backend.requests();
    let mut app = AludaApp::default();
    app.state.deploy = DeployState::with(Box::new(backend), template);
    let mut h = sized_harness(app, egui::Vec2::new(2000.0, 1400.0));
    h.run_ok();
    h.get_by_label("Deploy").click();
    h.run_ok();
    (h, requests)
}

/// How many rendered labels contain `text` (the pane names "Web Serial" in
/// several places on purpose, so an exact-one query would be wrong).
fn labels_containing(h: &Harness<'static, AludaApp>, text: &str) -> usize {
    h.query_all_by_label_contains(text).count()
}

/// AL-WEB-07. A browser without Web Serial gets a message naming what is
/// missing and which browser works, and is offered no deploy action — the
/// lack is a browser limitation, not an app failure, and an action that
/// could only fail is worse than no action.
#[test]
fn unsupported_browser_is_reported() {
    let (mut h, _requests) = deploy_harness(
        FakeBackend::new(Capabilities::NONE),
        Template::from_bytes("fixture bytes", fake_template()),
    );

    h.get_by_label_contains("Web Serial: no · JSPI: no · secure context: no");
    h.get_by_label_contains("this browser cannot deploy from the page");
    h.get_by_label_contains("Chrome or Edge on the desktop");
    assert!(
        labels_containing(&h, "Web Serial") >= 2,
        "the capability line and the message both name the missing API"
    );
    assert!(
        h.query_by_label("Sign and upload").is_none(),
        "an unsupported browser must not be offered a deploy action"
    );
    assert!(
        h.query_by_label_contains("deploying needs Web Serial")
            .is_some(),
        "the Device section says why it has no action"
    );

    // Producing the image is pure computation, so it is offered anyway:
    // the bytes are still useful (`aluda deploy` can flash them).
    h.get_by_label("Generate payload").click();
    h.run_ok();
    assert!(h.state().state.deploy.generated.is_some());
    assert!(
        h.query_by_label("Sign and upload").is_none(),
        "a generated payload must not conjure a deploy action on a browser without Web Serial"
    );

    // The same pane on Chrome or Edge: no message, and a deploy action.
    let (mut h, _requests) = deploy_harness(
        FakeBackend::new(Capabilities::ALL),
        Template::from_bytes("fixture bytes", fake_template()),
    );
    h.get_by_label_contains("Web Serial: yes · JSPI: yes · secure context: yes");
    h.get_by_label_contains("this browser can deploy over Web Serial");
    assert_eq!(
        labels_containing(&h, "cannot deploy from the page"),
        0,
        "a capable browser gets no unsupported-browser message"
    );
    h.get_by_label_contains("generate the payload first");
    h.get_by_label("Generate payload").click();
    h.run_ok();
    h.get_by_label("Sign and upload");
}

/// The payload is produced in the page, from the template bytes and the
/// model's resolved parameters, and the pane shows what it produced
/// (AL-WEB-01/AL-WEB-03: the bytes are `patch`'s bytes, and `patch` is
/// what the native build driver calls).
#[test]
fn deploy_pane_generates_the_payload_in_page() {
    let template = fake_template();
    let (mut h, _requests) = deploy_harness(
        FakeBackend::new(Capabilities::ALL),
        Template::from_bytes("fixture bytes", template.clone()),
    );

    // The reference model resolves to the §2.4 base set, and the pane
    // lists the seven fields in the parameter block's own order.
    let params = aluda_app::deploy::resolved_params(&h.state().state);
    assert_eq!(params, CtrlParams::DEFAULT);
    for (name, value) in aluda_payload_image::PARAM_NAMES
        .iter()
        .zip(aluda_payload_image::param_values(&params))
    {
        h.get_by_label(name);
        assert!(
            labels_containing(&h, &format!("{value}")) >= 1,
            "{name} = {value} must be shown"
        );
    }

    h.get_by_label("Generate payload").click();
    h.run_ok();

    let want = patch(&template, &CtrlParams::DEFAULT).unwrap();
    let want_sha = image_sha256(&want);
    let want_binding = standard_binding(want_sha).unwrap();
    assert_eq!(
        h.state()
            .state
            .deploy
            .generated
            .as_ref()
            .expect("the generate action must produce a payload")
            .image,
        want,
        "the in-page image must be exactly `patch(template, params)`"
    );

    h.get_by_label_contains(&format!("image: {} bytes", want.len()));
    h.get_by_label_contains(&format!("sha256: {}", hex(&want_sha)));
    h.get_by_label_contains(&format!(
        "parameter block at offset {FAKE_OFFSET} ({PARAM_BLOCK_LEN} bytes)"
    ));
    h.get_by_label_contains(&format!("binding.bin: {} bytes", want_binding.len()));
    for (channel, key) in CHANNEL_KEYS {
        h.get_by_label_contains(&format!("{channel} -> {key}"));
    }

    // Selecting a scenario's overrides retargets the payload: the stale
    // image is dropped, and regenerating patches the new parameters.
    h.get_by_label("tc3_weak_motors").click();
    h.run_ok();
    assert!(
        h.state().state.deploy.generated.is_none(),
        "changing the parameters must drop the image patched to the old ones"
    );
    assert_eq!(
        aluda_app::deploy::resolved_params(&h.state().state),
        CtrlParams {
            wmax: 4.0,
            ..CtrlParams::DEFAULT
        }
    );
    h.get_by_label("Generate payload").click();
    h.run_ok();
    let wmax4 = patch(
        &template,
        &CtrlParams {
            wmax: 4.0,
            ..CtrlParams::DEFAULT
        },
    )
    .unwrap();
    assert_eq!(
        h.state().state.deploy.generated.as_ref().unwrap().image,
        wmax4
    );
    assert_ne!(wmax4, want, "a different parameter set is different bytes");
    h.get_by_label_contains(&format!("sha256: {}", hex(&image_sha256(&wmax4))));

    // And back: "(model only)" drops the overrides again, and the image
    // patched with them with it.
    h.get_by_label("(model only)").click();
    h.run_ok();
    assert!(h.state().state.deploy.scenario.is_none());
    assert!(h.state().state.deploy.generated.is_none());
    assert_eq!(
        aluda_app::deploy::resolved_params(&h.state().state),
        CtrlParams::DEFAULT
    );
    h.get_by_label("Generate payload").click();
    h.run_ok();
    assert_eq!(
        h.state().state.deploy.generated.as_ref().unwrap().image,
        want
    );
}

/// The template's provenance is on screen, so what is about to be signed
/// is attributable: where the bytes came from, their digest, and the
/// offset `locate` found the parameter block at.
#[test]
fn deploy_pane_shows_the_template_provenance() {
    let template = fake_template();
    let (h, _requests) = deploy_harness(
        FakeBackend::new(Capabilities::ALL),
        Template::from_bytes("fixture bytes", template.clone()),
    );
    h.get_by_label_contains("origin: fixture bytes");
    h.get_by_label_contains(&format!(
        "template sha256: {}",
        hex(&image_sha256(&template))
    ));
    h.get_by_label_contains(&format!(
        "parameter block located at offset {FAKE_OFFSET} of {} bytes",
        template.len()
    ));
    assert_eq!(
        h.state().state.deploy.template.loaded().map(|t| t.offset),
        Some(FAKE_OFFSET)
    );
}

/// Bytes that are not a template are refused in the error's own words, and
/// nothing is offered to generate or deploy. The refusal text is pinned
/// here so a reworded `ImageError` cannot drift away from the pane.
#[test]
fn deploy_pane_reports_a_bad_template() {
    let refusal = ImageError::BlockMissing.to_string();
    assert!(
        refusal.contains("this is not an aluda payload template")
            && refusal.contains("`aluda build --template`"),
        "the refusal must say what it is and what to do: {refusal}"
    );

    let (h, _requests) = deploy_harness(
        FakeBackend::new(Capabilities::ALL),
        // Capabilities are present: the template alone is the problem.
        Template::from_bytes("fixture bytes", vec![0u8; 300]),
    );
    h.get_by_label_contains(&refusal);
    h.get_by_label_contains("no payload can be produced without a template");
    h.get_by_label_contains("no template loaded");
    assert!(
        h.query_by_label("Generate payload").is_none(),
        "bytes that are not a template must not be offered for patching"
    );
    assert!(
        h.query_by_label("Sign and upload").is_none(),
        "and must certainly not be offered for signing"
    );
    assert!(h.state().state.deploy.template.loaded().is_none());
}

/// A deploy's progress, its completion and its failure all reach the pane
/// through the polled event stream.
#[test]
fn deploy_pane_reports_progress_and_completion() {
    let template = fake_template();
    let want = patch(&template, &CtrlParams::DEFAULT).unwrap();
    let want_sha = image_sha256(&want);
    let total = want.len();

    // In flight: a note, a partial progress report, no result yet.
    let (mut h, requests) = deploy_harness(
        FakeBackend::scripted(
            Capabilities::ALL,
            vec![
                DeployEvent::Note("opening the port".to_owned()),
                DeployEvent::Progress { done: 48, total },
            ],
        ),
        Template::from_bytes("fixture bytes", template.clone()),
    );
    h.get_by_label("Generate payload").click();
    h.run_ok();
    h.get_by_label("Sign and upload").click();
    h.run_ok();
    h.get_by_label_contains(&format!("48/{total} bytes"));
    h.get_by_label_contains("opening the port");
    h.get_by_label("deploying");
    assert!(h.state().state.deploy.in_flight, "still in flight");

    // What was handed to the backend is exactly what the pane displayed.
    {
        let started = requests.borrow();
        assert_eq!(started.len(), 1, "one deploy, one request");
        assert_eq!(started[0].image, want);
        assert_eq!(started[0].sha256, want_sha);
        assert_eq!(started[0].binding, standard_binding(want_sha).unwrap());
    }

    // Completed: progress runs to the end and the outcome is named.
    let outcome = DeployOutcome {
        version: Some(7),
        fingerprint: Some("0123456789abcdef".to_owned()),
        node_id: Some("00000000000000a1".to_owned()),
    };
    let (mut h, _requests) = deploy_harness(
        FakeBackend::scripted(
            Capabilities::ALL,
            vec![
                DeployEvent::Progress { done: total, total },
                DeployEvent::Done(outcome.clone()),
            ],
        ),
        Template::from_bytes("fixture bytes", template.clone()),
    );
    h.get_by_label("Generate payload").click();
    h.run_ok();
    h.get_by_label("Sign and upload").click();
    h.run_ok();
    h.get_by_label_contains(&format!("{total}/{total} bytes"));
    h.get_by_label("deployed");
    h.get_by_label_contains("signed version 7 · key 0123456789abcdef · node 00000000000000a1");
    assert!(!h.state().state.deploy.in_flight);
    assert_eq!(h.state().state.deploy.result, Some(Ok(outcome)));
    assert_eq!(
        labels_containing(&h, "deploy failed"),
        0,
        "a completed deploy reports no failure"
    );

    // Failed: middleware's own wording, verbatim, and no "deployed".
    let failure = "upload failed at step 3 (sys/payload/chunk): NotFound";
    let (mut h, _requests) = deploy_harness(
        FakeBackend::scripted(
            Capabilities::ALL,
            vec![
                DeployEvent::Progress { done: 48, total },
                DeployEvent::Failed(failure.to_owned()),
            ],
        ),
        Template::from_bytes("fixture bytes", template),
    );
    h.get_by_label("Generate payload").click();
    h.run_ok();
    h.get_by_label("Sign and upload").click();
    h.run_ok();
    h.get_by_label_contains(&format!("deploy failed: {failure}"));
    assert!(
        h.query_by_label("deployed").is_none(),
        "a failed deploy must not also claim success"
    );
    assert!(!h.state().state.deploy.in_flight);
    assert_eq!(h.state().state.deploy.result, Some(Err(failure.to_owned())));

    // A zero total would be a division by zero in the progress fraction.
    // The numbers come from JavaScript, so the pane guards it rather than
    // trusting the contract; this drives that guard.
    let (mut h, _requests) = deploy_harness(
        FakeBackend::scripted(
            Capabilities::ALL,
            vec![DeployEvent::Progress { done: 0, total: 0 }],
        ),
        Template::from_bytes("fixture bytes", fake_template()),
    );
    h.get_by_label("Generate payload").click();
    h.run_ok();
    h.get_by_label("Sign and upload").click();
    h.run_ok();
    h.get_by_label_contains("0/0 bytes");
}

/// An unsigned upload (an unclaimed board, or firmware predating
/// `sys/trust`) is reported as unsigned rather than implying a signature.
#[test]
fn deploy_pane_reports_an_unsigned_upload() {
    let (mut h, _requests) = deploy_harness(
        FakeBackend::scripted(
            Capabilities::ALL,
            vec![DeployEvent::Done(DeployOutcome {
                version: None,
                fingerprint: None,
                node_id: Some("00000000000000a1".to_owned()),
            })],
        ),
        Template::from_bytes("fixture bytes", fake_template()),
    );
    h.get_by_label("Generate payload").click();
    h.run_ok();
    h.get_by_label("Sign and upload").click();
    h.run_ok();
    h.get_by_label("deployed");
    h.get_by_label_contains("unsigned · node 00000000000000a1");
}

/// The backup passphrase is typed in the pane and travels with the
/// request: it is what middleware encrypts a first-use signing key's
/// backup under, and a page must never invent one (a non-extractable key
/// cannot be escrowed afterwards). It is also masked, so it is a
/// `PasswordInput` and not a plain text field.
#[test]
fn deploy_pane_carries_the_backup_passphrase() {
    let (mut h, requests) = deploy_harness(
        FakeBackend::scripted(
            Capabilities::ALL,
            vec![DeployEvent::Done(DeployOutcome::default())],
        ),
        Template::from_bytes("fixture bytes", fake_template()),
    );
    h.get_by_label("Generate payload").click();
    h.run_ok();
    h.get_by_label("Backup passphrase");

    // The one masked field in the tree is the pane's (the Editor's TOML
    // field is a MultilineTextInput), and the assertions below would fail
    // loudly if the text went anywhere else.
    let source_before = h.state().state.source.clone();
    h.get_by_role(egui::Role::PasswordInput).focus();
    h.run_ok();
    h.get_by_role(egui::Role::PasswordInput)
        .type_text("correct horse battery");
    h.run_ok();
    assert_eq!(
        h.state().state.deploy.passphrase,
        "correct horse battery",
        "what was typed must land in the deploy state"
    );
    assert_eq!(
        h.state().state.source,
        source_before,
        "typing a passphrase must not edit the model"
    );

    h.get_by_label("Sign and upload").click();
    h.run_ok();
    let started = requests.borrow();
    assert_eq!(started.len(), 1);
    assert_eq!(started[0].passphrase, "correct horse battery");
    // And an untouched field deploys an empty passphrase, which
    // middleware reads as "do not create a key" — a refusal, not a
    // silently unbacked-up key.
    let (mut h, requests) = deploy_harness(
        FakeBackend::scripted(
            Capabilities::ALL,
            vec![DeployEvent::Done(DeployOutcome::default())],
        ),
        Template::from_bytes("fixture bytes", fake_template()),
    );
    h.get_by_label("Generate payload").click();
    h.run_ok();
    h.get_by_label("Sign and upload").click();
    h.run_ok();
    assert_eq!(requests.borrow()[0].passphrase, "");
}

/// Adding the Deploy pane must not move the other panes: it is a third tab
/// of the left tile, so the ModelTree is still what the left tile shows
/// first and the Scenarios tab is still reachable beside it (the shares
/// `panes::default_tree` sets are what the other UI tests pinned).
#[test]
fn deploy_is_a_tab_beside_the_model_tree_and_scenarios() {
    let mut h = harness(AludaApp::default());
    h.run_ok();

    // All three tabs exist, and the ModelTree's content is the one shown.
    h.get_by_label("Model");
    h.get_by_label("Scenarios");
    h.get_by_label("Deploy");
    h.get_by_label_contains("plant (plant)");
    assert_eq!(
        labels_containing(&h, "Browser support"),
        0,
        "the Deploy pane is behind its tab, not on screen by default"
    );

    // Bringing up Deploy and going back leaves the ModelTree as it was.
    h.get_by_label("Deploy").click();
    h.run_ok();
    h.get_by_label("Browser support");
    h.get_by_label("Model").click();
    h.run_ok();
    h.get_by_label_contains("plant (plant)");
}

/// The Deploy pane of an app whose deployment is `site`, with the remote
/// target selected the way an operator selects it.
fn site_harness(site: Site) -> Harness<'static, AludaApp> {
    let mut app = AludaApp::default();
    app.state.deploy = DeployState::with(
        Box::new(FakeBackend::new(Capabilities::ALL)),
        Template::from_bytes("fixture bytes", fake_template()),
    )
    .with_site(site);
    let mut h = sized_harness(app, egui::Vec2::new(2000.0, 1400.0));
    h.run_ok();
    h.get_by_label("Deploy").click();
    h.run_ok();
    h.get_by_label("Remote node").click();
    h.run_ok();
    h
}

/// AL-WEB-25. The endpoint and the sign-in provider are not built into
/// the page: the deployment serving it names them in `config.json`, and
/// the Deploy pane starts out holding them. The target stays the
/// operator's choice, an address the page would not post a token to is
/// reported instead of prefilled, and a deployment that names nothing
/// leaves the pane exactly as it was.
#[test]
fn a_deployments_config_prefills_the_endpoint_and_issuer() {
    const ENDPOINT: &str = "https://wsgw.example.com";
    const ISSUER: &str = "https://auth.example.com/realms/mesh";

    // Before the operator picks the remote target, the page has only
    // prefilled: Web Serial is still where a deploy would go.
    let mut app = AludaApp::default();
    app.state.deploy = DeployState::with(
        Box::new(FakeBackend::new(Capabilities::ALL)),
        Template::from_bytes("fixture bytes", fake_template()),
    )
    .with_site(Site::fixed(SiteConfig::from_members(
        Some(ENDPOINT),
        Some(ISSUER),
    )));
    let mut h = sized_harness(app, egui::Vec2::new(2000.0, 1400.0));
    h.run_ok();
    assert_eq!(h.state().state.deploy.target, DeployTarget::WebSerial);
    assert_eq!(h.state().state.deploy.endpoint, ENDPOINT);
    assert_eq!(h.state().state.deploy.issuer, ISSUER);

    // Selecting the remote target uses the prefilled endpoint as it is.
    let h = site_harness(Site::fixed(SiteConfig::from_members(
        Some(ENDPOINT),
        Some(ISSUER),
    )));
    let deploy = &h.state().state.deploy;
    assert_eq!(deploy.target.base_url(), Some(ENDPOINT));
    assert_eq!(deploy.issuer, ISSUER);
    h.get_by_label_contains("this deployment names its own endpoint and issuer (config.json)");

    // An issuer alone is said to be an issuer alone.
    let h = site_harness(Site::fixed(SiteConfig::from_members(None, Some(ISSUER))));
    assert!(h.state().state.deploy.endpoint.is_empty());
    h.get_by_label_contains("this deployment names its own issuer (config.json)");

    // A plain-http endpoint is where a bearer would be posted in the
    // clear: reported by member, and the field left for the operator.
    let h = site_harness(Site::fixed(SiteConfig::from_members(
        Some("http://wsgw.example.com"),
        None,
    )));
    assert!(h.state().state.deploy.endpoint.is_empty());
    h.get_by_label_contains("config.json endpoint: ");

    // A config.json that exists and cannot be read says so.
    let h = site_harness(Site::new(SiteSource::Fixed(Err(
        "not JSON: unexpected token".to_owned(),
    ))));
    h.get_by_label_contains(
        "this deployment's config.json could not be read: not JSON: unexpected token",
    );

    // And a deployment that names nothing adds no line at all.
    let h = site_harness(Site::unconfigured());
    assert!(h.state().state.deploy.endpoint.is_empty());
    assert!(h.state().state.deploy.issuer.is_empty());
    assert_eq!(labels_containing(&h, "config.json"), 0);
}
