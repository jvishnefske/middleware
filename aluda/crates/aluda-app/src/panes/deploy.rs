//! Deploy pane: produce the payload image in the page, say exactly what
//! is about to be signed, and hand it to the browser to sign and upload.
//!
//! Top to bottom the pane answers four questions, in the order a user
//! needs them answered:
//!
//! 1. **Can this browser deploy at all?** Web Serial and JSPI are Chrome
//!    and Edge desktop only. When they are absent the pane says so in
//!    plain words and offers no deploy action (AL-WEB-07,
//!    `unsupported_browser_is_reported`) — it is a limitation of the
//!    browser, not a failure of the app, and the message says what still
//!    works.
//! 2. **What would be deployed?** The resolved controller parameters
//!    ([`crate::deploy::resolved_params`], the simulator's own
//!    resolution), and a Generate action that patches them into the
//!    template with [`aluda_payload_image::patch`] — the same function
//!    the native build driver calls, so the bytes are the bytes
//!    (AL-WEB-03). The pane then shows the image size, its SHA-256, the
//!    parameter-block offset, the `binding.bin` size and the three
//!    channel→key mappings.
//! 3. **Where did the template come from?** Its origin and its SHA-256,
//!    so what is about to be signed is attributable.
//! 4. **Deploy.** One action, then progress and a single final result.
//!
//! Generation is offered on *every* browser, including one that cannot
//! deploy: patching an image is pure computation and useful on its own
//! (the bytes can be flashed from the desktop with `aluda deploy`). Only
//! the signing-and-upload action depends on the browser.
//!
//! Refusals from [`aluda_payload_image::ImageError`] are shown verbatim.
//! They are instructions ("this is not an aluda payload template: …
//! rebuild the template with `aluda build --template`"), and a paraphrase
//! would drop the instruction.

use eframe::egui;

use super::fields::Tone;
use crate::deploy::{self, Capabilities, DeployTarget, SignIn, TemplateState};
use crate::remote;
use crate::site::{PAGE_CONFIG_URL, SiteState};
use crate::state::AppState;

/// What a click asked for, applied after the render borrow ends.
enum Action {
    Generate,
    Deploy,
    Scenario(Option<String>),
    /// Switch where the next deploy goes (M9). Applied where the others
    /// are, so the "changing what is deployed drops the stale image" rule
    /// is one rule in one place.
    Target(DeployTarget),
    /// Start watching the selected node's telemetry.
    Watch,
    /// Sign in to the endpoint's identity provider.
    SignIn,
}

pub fn ui(state: &mut AppState, ui: &mut egui::Ui) {
    let params = deploy::resolved_params(state);
    let caps = state.deploy.backend.capabilities();
    // Scenario names come from the parsed model (as the Scenarios pane's
    // sweeps section takes them), so the picker offers what the model
    // actually declares.
    let scenarios: Vec<String> = state
        .model
        .as_ref()
        .map(|m| m.scenarios.iter().map(|s| s.name.clone()).collect())
        .unwrap_or_default();

    // Read before the `&mut state.deploy` borrow below.
    let watching = state.live.is_active();

    let mut action: Option<Action> = None;
    // A payload of a model that was changed since is not that model's.
    let built = state.deploy.generated.as_ref().and_then(|g| g.revision);
    if built.is_some_and(|r| r != state.revision) {
        state.deploy.generated = None;
    }
    let equations = state.system.is_some();
    egui::ScrollArea::both()
        .id_salt("deploy_scroll")
        .show(ui, |ui| {
            if equations {
                let deploy = &mut state.deploy;
                browser_support(ui, caps, &deploy.target);
                ui.separator();
                destination(ui, deploy, caps, watching, &mut action);
                ui.separator();
                super::component_deploy::ui(state, ui);
                ui.separator();
                device(ui, &mut state.deploy, caps, &mut action);
                return;
            }
            // `&mut`: the Device section owns the passphrase field.
            let deploy = &mut state.deploy;
            browser_support(ui, caps, &deploy.target);
            ui.separator();
            destination(ui, deploy, caps, watching, &mut action);
            ui.separator();
            parameters(
                ui,
                &params,
                deploy.scenario.as_deref(),
                &scenarios,
                &mut action,
            );
            ui.separator();
            payload(ui, deploy, &mut action);
            ui.separator();
            template(ui, deploy);
            ui.separator();
            device(ui, deploy, caps, &mut action);
        });

    match action {
        Some(Action::Generate) => state.deploy.generate(params),
        Some(Action::Deploy) => state.deploy.deploy(),
        Some(Action::Scenario(name)) => {
            // The payload belongs to the parameters it was patched to;
            // changing them must not leave a stale image on screen.
            state.deploy.scenario = name;
            state.deploy.generated = None;
            state.deploy.gen_error = None;
        }
        Some(Action::Target(target)) => {
            // The image itself is target-independent (the binding record
            // is what differs between rungs, not the bytes), so the
            // payload is kept: unlike a parameter change, this does not
            // make what is on screen stale.
            state.deploy.select_target(target);
            state.deploy.result = None;
        }
        Some(Action::Watch) => {
            let target = state.deploy.target.clone();
            state.live.start(target);
        }
        Some(Action::SignIn) => state.deploy.begin_sign_in(),
        None => {}
    }
}

/// Section 1: what this browser can do, for the selected target
/// (AL-WEB-07 for Web Serial, and the remote target's own question).
fn browser_support(ui: &mut egui::Ui, caps: Capabilities, target: &DeployTarget) {
    ui.strong("Browser support");
    ui.monospace(format!(
        "Web Serial: {} · JSPI: {} · secure context: {}",
        yes_no(caps.web_serial),
        yes_no(caps.jspi),
        yes_no(caps.secure_context),
    ));
    if target.is_remote() {
        // A different question, so a different line: Web Serial and JSPI
        // are irrelevant here, and reporting them as the gap would send
        // the operator looking for Chrome.
        ui.monospace(format!("WebSocket: {}", yes_no(caps.web_socket)));
        if caps.can_deploy_to(target) {
            Tone::Good.say(
                ui,
                "this browser can deploy to a remote node through the endpoint",
            );
        } else {
            Tone::Look.say(ui, deploy::target_refusal(caps, target));
        }
        return;
    }
    if caps.can_deploy() {
        // Deliberately not worded with the deploy button's own label: the
        // UI tests assert the *absence* of that label on an unsupported
        // browser, and a status line echoing it would mask the regression.
        Tone::Good.say(ui, "this browser can deploy over Web Serial");
    } else {
        Tone::Look.say(ui, deploy::unsupported_message(caps));
    }
}

/// What the deployment serving the page said about the two addresses
/// (`crate::site`): that they are its own, or why it could not say.
///
/// Shown with the remote target only, like the fields it is about. A
/// deployment that names nothing gets no line at all — that is the page
/// hosted as plain files, and there is nothing to tell the operator.
fn site_settings(ui: &mut egui::Ui, deploy: &deploy::DeployState) {
    match deploy.site.state() {
        SiteState::Ready(config) if !config.is_empty() => {
            ui.weak(format!(
                "this deployment names its own {} ({PAGE_CONFIG_URL}); type over a field to use \
                 another",
                match (&config.endpoint, &config.issuer) {
                    (Some(_), Some(_)) => "endpoint and issuer",
                    (Some(_), None) => "endpoint",
                    _ => "issuer",
                }
            ));
        }
        SiteState::Failed(reason) => {
            Tone::Look.say(
                ui,
                format!("this deployment's {PAGE_CONFIG_URL} could not be read: {reason}"),
            );
        }
        SiteState::Ready(_) | SiteState::Loading => {}
    }
    for problem in &deploy.site_problems {
        Tone::Look.say(ui, problem);
    }
}

/// Section 1b: where the next deploy goes (M9).
fn destination(
    ui: &mut egui::Ui,
    deploy: &mut deploy::DeployState,
    caps: Capabilities,
    watching: bool,
    action: &mut Option<Action>,
) {
    ui.strong("Destination");
    ui.horizontal_wrapped(|ui| {
        if ui
            .selectable_label(!deploy.target.is_remote(), "Web Serial")
            .clicked()
        {
            *action = Some(Action::Target(DeployTarget::WebSerial));
        }
        if ui
            .selectable_label(deploy.target.is_remote(), "Remote node")
            .clicked()
        {
            *action = Some(Action::Target(deploy.edited_remote()));
        }
    });
    ui.monospace(format!("transport: {}", deploy.target.transport()));
    if !deploy.target.is_remote() {
        ui.weak("the board on this desk, over the serial loader");
        return;
    }

    // The endpoint's address and the node, as data: the page posts its
    // bearer to `<endpoint>/api/session` and middleware builds the socket
    // URL from the ticket it gets back. None of that is this side's.
    ui.horizontal(|ui| {
        ui.label("Endpoint");
        if ui
            .add(
                egui::TextEdit::singleline(&mut deploy.endpoint)
                    .hint_text("https://wsgw.example.com")
                    .desired_width(240.0),
            )
            .changed()
        {
            *action = Some(Action::Target(deploy.edited_remote()));
        }
    });
    ui.horizontal(|ui| {
        ui.label("Node");
        if ui
            .add(
                egui::TextEdit::singleline(&mut deploy.node)
                    .hint_text("16 lowercase hex digits")
                    .desired_width(160.0),
            )
            .changed()
        {
            *action = Some(Action::Target(deploy.edited_remote()));
        }
    });
    if let Some(problem) = deploy.target.configuration_problem() {
        Tone::Look.say(ui, problem);
    }
    site_settings(ui, deploy);

    // The sign-in. The token lives in middleware's `OidcSession` for the
    // life of the page and is never persisted, so a reload is a new
    // sign-in and this section always starts at "signed out".
    ui.horizontal(|ui| {
        ui.label("Issuer");
        ui.add(
            egui::TextEdit::singleline(&mut deploy.issuer)
                .hint_text("https://idp.example.com/realms/mw")
                .desired_width(240.0),
        );
    });
    match &deploy.sign_in {
        SignIn::Out => {
            if ui.button("Sign in").clicked() {
                *action = Some(Action::SignIn);
            }
            ui.weak(
                "no sign-in yet: the endpoint checks a bearer token on an ordinary HTTPS \
                 request, so a page cannot reach a node without one",
            );
        }
        SignIn::Starting => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("asking the provider for a device code");
            });
        }
        SignIn::Prompt {
            user_code,
            verification_uri,
        } => {
            Tone::Look.say(
                ui,
                format!("open {verification_uri} and enter the code {user_code}"),
            );
            ui.weak("the page is polling the provider; nothing is stored when it completes");
        }
        SignIn::In => {
            Tone::Good.say(ui, "signed in");
            ui.weak(
                "held in memory for this page only: there is no refresh token, so a reload \
                 is a new sign-in",
            );
        }
        SignIn::Failed(text) => {
            let refusal = remote::classify_refusal(text);
            Tone::Bad.say(ui, format!("sign-in failed: {}", refusal.text()));
            ui.weak(refusal.advice());
            if ui.button("Sign in").clicked() {
                *action = Some(Action::SignIn);
            }
        }
    }

    // Watching is read-only and needs no payload, so it is offered as
    // soon as the target is usable — and separately from the deploy,
    // because a monitor holds the session's streams and a deploy needs
    // them (middleware's `WsgwMonitor` says so: one session, one user).
    if caps.can_deploy_to(&deploy.target) {
        if watching {
            // No second Watch while one is open. Starting another closes
            // the first (`LiveState::start`), which discards the trace a
            // verdict was computed over and costs a ticket and a session
            // for nothing — so the control that does it lives in the
            // Scope pane, next to the trace it would throw away.
            ui.weak("already watching: the Scope pane has Probe and Stop watching");
        } else {
            if ui.button("Watch telemetry").clicked() {
                *action = Some(Action::Watch);
            }
            ui.weak(
                "a monitor owns the session's streams, so close it before deploying over the \
                 same endpoint (or the deploy opens its own session with its own ticket)",
            );
        }
    }
}

/// Section 2a: the parameters the image would carry, and which scenario's
/// overrides they were resolved with.
fn parameters(
    ui: &mut egui::Ui,
    params: &aluda_robot_core::CtrlParams,
    selected: Option<&str>,
    scenarios: &[String],
    action: &mut Option<Action>,
) {
    ui.strong("Controller parameters");
    ui.horizontal_wrapped(|ui| {
        ui.label("overrides:");
        if ui
            .selectable_label(selected.is_none(), "(model only)")
            .clicked()
        {
            *action = Some(Action::Scenario(None));
        }
        for name in scenarios {
            if ui
                .selectable_label(selected == Some(name.as_str()), name)
                .clicked()
            {
                *action = Some(Action::Scenario(Some(name.clone())));
            }
        }
    });

    let values = aluda_payload_image::param_values(params);
    egui::Grid::new("deploy_params")
        .striped(true)
        .num_columns(2)
        .show(ui, |ui| {
            // PARAM_NAMES order is the parameter block's wire format, so
            // the pane lists them in exactly the order the image does.
            for (name, value) in aluda_payload_image::PARAM_NAMES.iter().zip(values) {
                ui.monospace(*name);
                ui.monospace(format!("{value}"));
                ui.end_row();
            }
        });
}

/// Section 2b: the Generate action and what it produced.
fn payload(ui: &mut egui::Ui, deploy: &deploy::DeployState, action: &mut Option<Action>) {
    ui.strong("Payload");
    match deploy.template.state() {
        TemplateState::Loading => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("loading the payload template");
            });
        }
        TemplateState::Failed(text) => {
            // Verbatim: an ImageError says what to rebuild.
            Tone::Bad.say(ui, text);
            ui.weak("no payload can be produced without a template");
        }
        TemplateState::Ready(_) => {
            if ui.button("Generate payload").clicked() {
                *action = Some(Action::Generate);
            }
        }
    }

    if let Some(text) = &deploy.gen_error {
        Tone::Bad.say(ui, text);
    }
    let Some(generated) = &deploy.generated else {
        return;
    };
    let offset = deploy.template.loaded().map_or(0, |t| t.offset);
    ui.monospace(format!("image: {} bytes", generated.image.len()));
    ui.monospace(format!("sha256: {}", deploy::hex(&generated.sha256)));
    ui.monospace(format!(
        "parameter block at offset {offset} ({} bytes)",
        aluda_payload_image::PARAM_BLOCK_LEN
    ));
    ui.monospace(format!("binding.bin: {} bytes", generated.binding.len()));
    for (channel, key) in aluda_payload_image::CHANNEL_KEYS {
        ui.monospace(format!("{channel} -> {key}"));
    }
}

/// Section 3: where the template came from, and its digest.
fn template(ui: &mut egui::Ui, deploy: &deploy::DeployState) {
    ui.strong("Template");
    match deploy.template.loaded() {
        Some(t) => {
            ui.monospace(format!("origin: {}", t.origin));
            ui.monospace(format!("template sha256: {}", deploy::hex(&t.sha256)));
            ui.monospace(format!(
                "parameter block located at offset {} of {} bytes",
                t.offset,
                t.bytes.len()
            ));
        }
        None => {
            ui.weak("no template loaded");
        }
    }
}

/// Section 4: the deploy action, its progress and its single result.
fn device(
    ui: &mut egui::Ui,
    deploy: &mut deploy::DeployState,
    caps: Capabilities,
    action: &mut Option<Action>,
) {
    ui.strong("Device");
    if !caps.can_deploy_to(&deploy.target) {
        // No action at all on a target that cannot be reached: offering a
        // button that can only fail is worse than offering none. The Web
        // Serial wording is M8's, word for word — two tests assert it.
        if deploy.target.is_remote() {
            ui.weak("deploying needs a reachable endpoint (see Destination above)");
        } else {
            ui.weak("deploying needs Web Serial (see Browser support above)");
        }
        return;
    }
    if deploy.target.is_remote() && !deploy.sign_in.is_in() {
        ui.weak("deploying to a remote node needs a sign-in (see Destination above)");
        return;
    }
    if deploy.generated.is_none() {
        ui.weak("generate the payload first");
        return;
    }
    // The passphrase protects the encrypted backup of a key this browser
    // does not have yet; a key already in IndexedDB ignores it. Shown
    // rather than hidden because middleware refuses to create a key it
    // cannot back up: a non-extractable key cannot be escrowed later, so
    // losing it means a trip to the board with BOOT held.
    ui.horizontal(|ui| {
        ui.label("Backup passphrase");
        ui.add(
            egui::TextEdit::singleline(&mut deploy.passphrase)
                .password(true)
                .hint_text("first use only")
                .desired_width(140.0),
        );
    });
    ui.add_enabled_ui(!deploy.in_flight, |ui| {
        if ui.button("Sign and upload").clicked() {
            *action = Some(Action::Deploy);
        }
    });
    if let Some((done, total)) = deploy.progress {
        // `total` is the image length, so zero would mean an empty image;
        // guarded anyway because it arrives from JavaScript.
        let fraction = if total == 0 {
            0.0
        } else {
            done as f32 / total as f32
        };
        ui.add(
            egui::ProgressBar::new(fraction)
                .desired_width(220.0)
                .text(format!("{done}/{total} bytes")),
        );
    }
    for note in &deploy.notes {
        ui.weak(note);
    }
    match &deploy.result {
        Some(Ok(outcome)) => {
            Tone::Good.say(ui, "deployed");
            ui.monospace(describe_outcome(outcome));
        }
        Some(Err(text)) => {
            Tone::Bad.say(ui, format!("deploy failed: {text}"));
            if deploy.target.is_remote() {
                // AL-WEB-16: an expired sign-in and a dropped link arrive
                // as the same text and need opposite things done about
                // them, and nothing was retried for the operator.
                ui.weak(remote::classify_refusal(text).advice());
            }
        }
        None => {
            if deploy.in_flight {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("deploying");
                });
            }
        }
    }
}

/// How a finished deploy is summarised.
///
/// Every field is optional: an unsigned upload (an unclaimed board, or
/// firmware predating `sys/trust`) has no version and no fingerprint, and
/// saying "unsigned" is the honest reading of that.
fn describe_outcome(outcome: &deploy::DeployOutcome) -> String {
    let mut parts = Vec::new();
    match outcome.version {
        Some(v) => parts.push(format!("signed version {v}")),
        None => parts.push("unsigned".to_owned()),
    }
    if let Some(fingerprint) = &outcome.fingerprint {
        parts.push(format!("key {fingerprint}"));
    }
    if let Some(node) = &outcome.node_id {
        parts.push(format!("node {node}"));
    }
    parts.join(" · ")
}

/// Capability flags read as words, not as `true`/`false`.
fn yes_no(flag: bool) -> &'static str {
    if flag { "yes" } else { "no" }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;
    use crate::deploy::DeployOutcome;

    #[test]
    fn yes_no_reads_as_words() {
        assert_eq!(yes_no(true), "yes");
        assert_eq!(yes_no(false), "no");
    }

    #[test]
    fn an_outcome_names_the_version_the_key_and_the_node() {
        assert_eq!(
            describe_outcome(&DeployOutcome {
                version: Some(12),
                fingerprint: Some("0123456789abcdef".to_owned()),
                node_id: Some("00000000000000a1".to_owned()),
            }),
            "signed version 12 · key 0123456789abcdef · node 00000000000000a1"
        );
        // An unsigned upload says so rather than implying a signature.
        assert_eq!(describe_outcome(&DeployOutcome::default()), "unsigned");
        assert_eq!(
            describe_outcome(&DeployOutcome {
                version: None,
                fingerprint: None,
                node_id: Some("00000000000000a1".to_owned()),
            }),
            "unsigned · node 00000000000000a1"
        );
    }
}
