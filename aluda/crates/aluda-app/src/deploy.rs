//! The deploy seam: what this browser can do, what gets signed, and who
//! signs and uploads it.
//!
//! Producing the bytes is pure and runs anywhere
//! ([`aluda_payload_image::patch`] — the same function the native build
//! driver calls, which is what makes an in-page image and a natively
//! built one the same bytes rather than merely similar ones, AL-WEB-01 /
//! AL-WEB-03). *Shipping* them is not: it needs Web Serial to reach the
//! board and WebCrypto to sign the commit, so it exists in Chrome and
//! Edge on the desktop and nowhere else.
//!
//! Everything in that second half sits behind [`DeployBackend`], for the
//! same reason [`crate::sim`] splits a native thread from a frame pump:
//! the egui frame loop must never block, so progress arrives as a polled
//! event stream ([`DeployEvent`]) rather than from an awaited call. The
//! trait also makes the pane testable without a browser — the native
//! backend reports no Web Serial at all (which is how
//! `unsupported_browser_is_reported` runs on a desktop test runner), and
//! [`FakeBackend`] scripts whichever event sequence a test needs.
//!
//! # The template
//!
//! A deployable image is the prebuilt *template* image with its 56-byte
//! parameter block rewritten, so the pane needs the template bytes before
//! it can produce anything. [`TemplateSource`] says where they come from:
//! fetched next to the page on wasm32, `$ALUDA_PAYLOAD_TEMPLATE` on the
//! desktop, supplied directly in tests. Whatever the origin, the bytes are
//! validated with [`aluda_payload_image::locate`] before the pane offers
//! to deploy them, and a template that cannot be located is reported with
//! [`aluda_payload_image::ImageError`]'s own words — those messages are
//! refusals, and paraphrasing a refusal loses the instruction in it.

use aluda_ir::system::System;
use aluda_payload_image::{ImageError, image_sha256, patch, standard_binding};
use aluda_robot_core::CtrlParams;
use eframe::egui;

use crate::remote;
use crate::site::{PAGE_CONFIG_URL, Site, SiteConfig, SiteSource};
use crate::state::AppState;

/// Where a deploy goes.
///
/// An **enum, not a trait**, for the reason `aluda_hil::link::CtlLink`'s
/// module docs give for the rig's two transports: there are exactly two
/// destinations, the difference between them is pure data (a port the
/// browser chooses, or an endpoint address and a node id), and there is no
/// behaviour here to dispatch — the behaviour lives behind
/// [`DeployBackend`], which is one implementation either way because the
/// upload sequence is middleware's and must not be forked. Keeping both
/// arms in one place also means one test can pin both transports' names
/// side by side, which is the property that makes the Web Serial path safe
/// to refactor: a transport name that drifts by one token is a different
/// line in an evidence record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeployTarget {
    /// The board on this desk, over `navigator.serial` (M8, AL-WEB-01..11).
    WebSerial,
    /// A node on the fleet mesh, through the authenticated `mw-wsgw`
    /// endpoint (M9). The endpoint terminates the page's connection and
    /// speaks the mesh on its own behalf; it **never signs anything**, so
    /// the node still verifies every deploy against the key it pinned
    /// (`middleware/docs/wsgw.md` §1).
    RemoteNode {
        /// The endpoint's base URL, e.g. `https://wsgw.example.com`. The
        /// page posts its bearer here for a one-time ticket; the socket
        /// URL is middleware's to build, not this side's.
        base_url: String,
        /// The node to reach: 16 lowercase hex digits.
        node: String,
    },
}

impl DeployTarget {
    /// A remote target for `node` through `base_url`.
    #[must_use]
    pub fn remote(base_url: impl Into<String>, node: impl Into<String>) -> Self {
        DeployTarget::RemoteNode {
            base_url: base_url.into(),
            node: node.into(),
        }
    }

    /// The transport name the UI shows and any evidence would carry.
    ///
    /// Named like `CtlLink::transport`'s `"serial-pty"` / `"zenoh-mtls"`,
    /// because these are read side by side with those.
    #[must_use]
    pub fn transport(&self) -> &'static str {
        match self {
            DeployTarget::WebSerial => "web-serial",
            DeployTarget::RemoteNode { .. } => "wsgw-mesh",
        }
    }

    /// The endpoint address, for the target that has one.
    #[must_use]
    pub fn base_url(&self) -> Option<&str> {
        match self {
            DeployTarget::WebSerial => None,
            DeployTarget::RemoteNode { base_url, .. } => Some(base_url),
        }
    }

    /// The node id this target names, for the target that names one.
    ///
    /// Web Serial does not: a port reaches exactly one board, and which
    /// node it is is something the board reports
    /// ([`DeployOutcome::node_id`]) rather than something the page picks.
    #[must_use]
    pub fn node(&self) -> Option<&str> {
        match self {
            DeployTarget::WebSerial => None,
            DeployTarget::RemoteNode { node, .. } => Some(node),
        }
    }

    /// Whether this target goes through the endpoint.
    #[must_use]
    pub fn is_remote(&self) -> bool {
        matches!(self, DeployTarget::RemoteNode { .. })
    }

    /// Why this target is not usable as configured, or `None`.
    ///
    /// Only the address is judged here, with the page's mirror of
    /// middleware's own checks ([`crate::remote::endpoint_problem`],
    /// [`crate::remote::node_problem`]): the endpoint re-checks everything
    /// and is the authority.
    #[must_use]
    pub fn configuration_problem(&self) -> Option<String> {
        match self {
            DeployTarget::WebSerial => None,
            DeployTarget::RemoteNode { base_url, node } => {
                remote::endpoint_problem(base_url).or_else(|| remote::node_problem(node))
            }
        }
    }

    /// One line naming the destination, as the pane and the live trace
    /// header show it.
    #[must_use]
    pub fn describe(&self) -> String {
        match self {
            DeployTarget::WebSerial => "web-serial · the board on this desk".to_owned(),
            DeployTarget::RemoteNode { base_url, node } => {
                format!("wsgw-mesh · node {node} through {base_url}")
            }
        }
    }
}

impl Default for DeployTarget {
    /// Web Serial: what M8 shipped, and what a page with no endpoint
    /// configured can still do.
    fn default() -> Self {
        DeployTarget::WebSerial
    }
}

/// What this browser can do.
///
/// Web Serial and JSPI are Chrome/Edge desktop only — neither Safari nor
/// Firefox nor any iOS browser has either, and that is a browser decision
/// rather than a missing feature detection, so the pane reports it as an
/// unsupported browser and not as a failure (AL-WEB-07).
///
/// The questions are **per target**: [`Self::can_deploy`] stays the Web
/// Serial question it has always been (two tests assert its message
/// verbatim), and [`Self::can_deploy_to`] asks the one that belongs to the
/// selected [`DeployTarget`]. A remote deploy needs neither Web Serial nor
/// JSPI — the frames go over a WebSocket, and the suspending the loader
/// sequence needs is JavaScript's own, not wasm's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capabilities {
    /// `navigator.serial` exists: the page can open the board's port.
    pub web_serial: bool,
    /// JavaScript Promise Integration exists: the loader protocol's
    /// request/response sequencing can suspend inside wasm.
    pub jspi: bool,
    /// The page is a secure context (https or localhost), without which
    /// `crypto.subtle` — and so commit signing — is unavailable.
    pub secure_context: bool,
    /// `WebSocket` exists: the page can reach the `mw-wsgw` endpoint.
    ///
    /// Universally true in every browser of the last decade, and asked
    /// anyway — it is the one API the remote target cannot do without, and
    /// a capability nobody checks is a capability nobody can report.
    pub web_socket: bool,
}

impl Capabilities {
    /// Nothing available: the desktop build, and every browser that is not
    /// Chrome or Edge on a desktop.
    pub const NONE: Self = Self {
        web_serial: false,
        jspi: false,
        secure_context: false,
        web_socket: false,
    };

    /// Everything available: Chrome or Edge on the desktop, over https.
    pub const ALL: Self = Self {
        web_serial: true,
        jspi: true,
        secure_context: true,
        web_socket: true,
    };

    /// A browser that has no Web Serial and no JSPI but can still reach an
    /// endpoint: Safari, Firefox, anything on iOS, over https.
    ///
    /// This combination is the reason the capability question became
    /// per-target: M8 reported it as "cannot deploy", and with an endpoint
    /// configured it can.
    pub const REMOTE_ONLY: Self = Self {
        web_serial: false,
        jspi: false,
        secure_context: true,
        web_socket: true,
    };

    /// Whether an in-page deploy **over Web Serial** can be attempted at
    /// all. Unchanged since M8, and deliberately so: it is what
    /// [`unsupported_message`] explains.
    #[must_use]
    pub fn can_deploy(self) -> bool {
        self.web_serial && self.jspi && self.secure_context
    }

    /// Whether a deploy to `target` can be attempted.
    #[must_use]
    pub fn can_deploy_to(self, target: &DeployTarget) -> bool {
        match target {
            DeployTarget::WebSerial => self.can_deploy(),
            DeployTarget::RemoteNode { .. } => {
                self.secure_context && self.web_socket && target.configuration_problem().is_none()
            }
        }
    }

    /// What `target` is missing, named as the user should read them.
    #[must_use]
    pub fn missing_for(self, target: &DeployTarget) -> Vec<String> {
        match target {
            DeployTarget::WebSerial => self.missing().into_iter().map(str::to_owned).collect(),
            DeployTarget::RemoteNode { .. } => {
                let mut missing = Vec::new();
                if !self.secure_context {
                    missing.push("a secure context (https or localhost)".to_owned());
                }
                if !self.web_socket {
                    missing.push("WebSockets".to_owned());
                }
                if let Some(problem) = target.configuration_problem() {
                    missing.push(problem);
                }
                missing
            }
        }
    }

    /// The missing capabilities, named as the user should read them.
    #[must_use]
    pub fn missing(self) -> Vec<&'static str> {
        let mut missing = Vec::new();
        if !self.web_serial {
            missing.push("Web Serial");
        }
        if !self.jspi {
            missing.push("JSPI");
        }
        if !self.secure_context {
            missing.push("a secure context (https or localhost)");
        }
        missing
    }
}

/// The unsupported-browser message (AL-WEB-07).
///
/// Names what is missing and what would work, and says plainly that the
/// rest of the app does not depend on it: a browser without Web Serial is
/// not a broken browser, and the message must not read like a fault.
#[must_use]
pub fn unsupported_message(caps: Capabilities) -> String {
    let missing = caps.missing();
    let (list, verb) = match missing.split_last() {
        None => return String::new(),
        Some((last, [])) => ((*last).to_owned(), "is"),
        Some((last, head)) => (format!("{} and {last}", head.join(", ")), "are"),
    };
    format!(
        "this browser cannot deploy from the page: {list} {verb} unavailable here. \
         In-page deploy needs Chrome or Edge on the desktop — no other browser \
         (Safari, Firefox, anything on iOS) implements Web Serial or JSPI. \
         Everything else works as usual: editing, simulation and payload \
         generation are all in-page, and the generated image can be flashed \
         from the desktop with `aluda deploy`."
    )
}

/// Why a deploy to `target` is not available, or `""` when it is.
///
/// Web Serial keeps [`unsupported_message`] verbatim: it is a browser
/// limitation with a known shape, and two tests assert its wording word
/// for word. The remote arm is a different sentence because it is a
/// different situation — nothing about the browser is wrong, something
/// about the page's configuration (or its sign-in) is incomplete — and
/// reading the Web Serial message there would send the operator looking
/// for Chrome.
#[must_use]
pub fn target_refusal(caps: Capabilities, target: &DeployTarget) -> String {
    match target {
        DeployTarget::WebSerial => unsupported_message(caps),
        DeployTarget::RemoteNode { .. } => {
            let missing = caps.missing_for(target);
            let (list, verb) = match missing.split_last() {
                None => return String::new(),
                Some((last, [])) => (last.clone(), "is"),
                Some((last, head)) => (format!("{} and {last}", head.join(", ")), "are"),
            };
            format!(
                "this page cannot deploy to a remote node yet: {list} {verb} missing. A \
                 remote deploy needs neither Web Serial nor JSPI — the frames cross a \
                 WebSocket — so any browser can do it, given a secure context (the commit \
                 is signed in the page with `crypto.subtle`) and an endpoint to reach. \
                 Everything else works as usual: editing, simulation and payload \
                 generation are all in-page."
            )
        }
    }
}

/// Lower-case hex of `bytes` — how every digest in this pane is shown.
#[must_use]
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// An image, its digest and its binding record: everything the device
/// needs, and exactly what gets signed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeployRequest {
    /// The patched payload image, byte for byte as it will be stored.
    pub image: Vec<u8>,
    /// The `binding.bin` record mapping the payload's channels to keys.
    pub binding: Vec<u8>,
    /// SHA-256 of [`Self::image`], as the loader computes it.
    pub sha256: [u8; 32],
    /// Passphrase for the encrypted backup of a key this browser does
    /// not have yet; empty means "do not create one".
    ///
    /// Carried here rather than left to the JS side because the one
    /// thing a page must not do is invent it. Middleware's
    /// `createSigningKey` generates the key extractable inside that one
    /// call, encrypts the private key under this passphrase, and stores
    /// a non-extractable re-import; with no passphrase it refuses,
    /// because a non-extractable key cannot be escrowed afterwards and
    /// losing it means a trip to the board with BOOT held. A key
    /// already in the store is used as it is and this is ignored.
    pub passphrase: String,
    /// Where these bytes go: the board on this desk, or a node through
    /// the endpoint.
    ///
    /// Part of the request rather than backend state because it is part
    /// of what was asked for — the same image to two destinations is two
    /// deploys, and a test asserting what the pane deployed has to be
    /// able to see which one it was.
    pub target: DeployTarget,
}

/// What a finished deploy did, as the device and the key store reported it.
///
/// Every field is optional because an unsigned upload (an unclaimed board,
/// or firmware predating `sys/trust`) legitimately has no version and no
/// fingerprint — see middleware's `trust/wire.ts` `planUpload`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeployOutcome {
    /// Trust version stamped into the signed commit, when signed.
    pub version: Option<u32>,
    /// Fingerprint of the signing key (16 hex digits), when signed.
    pub fingerprint: Option<String>,
    /// The device's node id, when it reported one.
    pub node_id: Option<String>,
}

/// One step of a deploy, delivered by polling (never by blocking).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeployEvent {
    /// `done` of `total` bytes acknowledged by the device.
    Progress {
        /// Bytes the device has acknowledged.
        done: usize,
        /// Bytes in the image.
        total: usize,
    },
    /// A human-readable step note ("claiming the device", "signed").
    Note(String),
    /// The deploy finished.
    Done(DeployOutcome),
    /// The deploy did not finish, with the reason as the user should see it.
    Failed(String),
    /// The sign-in moved on: a prompt to show, a token held, or a
    /// refusal in the provider's own words.
    ///
    /// On the same event stream as a deploy's progress because it comes
    /// from the same place (one JavaScript boundary, one polled queue),
    /// and because a sign-in that expires *during* a deploy has to arrive
    /// in order with the deploy's own events.
    SignedIn(SignIn),
}

/// The signing-and-uploading half of a deploy.
///
/// Implementors must not block: [`Self::start`] kicks work off and
/// [`Self::poll`] returns whatever has happened since the last call, one
/// event per call, draining to `None`.
pub trait DeployBackend {
    /// What this browser can do (queried every frame; must stay cheap).
    fn capabilities(&self) -> Capabilities;

    /// Begin signing and uploading `req`. Progress arrives via
    /// [`Self::poll`]; a backend that cannot deploy at all reports that as
    /// a [`DeployEvent::Failed`] rather than refusing silently.
    fn start(&mut self, req: DeployRequest);

    /// Begin a device-grant sign-in to `issuer` for the remote target.
    ///
    /// Progress arrives as [`DeployEvent::SignedIn`]. A backend with no
    /// provider to talk to reports that the same way — a refusal, not
    /// silence.
    fn sign_in(&mut self, issuer: &str);

    /// The next event, or `None` when nothing has happened since the last
    /// call.
    fn poll(&mut self) -> Option<DeployEvent>;
}

/// Where the prebuilt template image comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TemplateSource {
    /// This target's production source: `payload-template.wasm` fetched
    /// relative to the page on wasm32, `$ALUDA_PAYLOAD_TEMPLATE` natively.
    Production,
    /// Bytes supplied directly, with a provenance string to display. Used
    /// by the tests, and by any future "open a template file" action.
    Bytes {
        /// Where these bytes came from, for the provenance line.
        origin: String,
        /// The template image.
        bytes: Vec<u8>,
    },
}

/// Page-relative URL of the template image on wasm32. `trunk` copies the
/// built template into `dist/` under this name.
pub const PAGE_TEMPLATE_URL: &str = "payload-template.wasm";

/// Environment variable naming the template image for the desktop build.
pub const TEMPLATE_ENV: &str = "ALUDA_PAYLOAD_TEMPLATE";

/// A validated template: its bytes, where they came from, their digest and
/// the offset [`aluda_payload_image::locate`] found the parameter block at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoadedTemplate {
    /// Provenance, as shown in the pane.
    pub origin: String,
    /// The template image.
    pub bytes: Vec<u8>,
    /// Offset of the 56-byte parameter block.
    pub offset: usize,
    /// SHA-256 of the template itself.
    pub sha256: [u8; 32],
}

/// How far the template has got.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TemplateState {
    /// Not loaded yet (or in flight, on wasm32).
    Loading,
    /// Loaded and located.
    Ready(LoadedTemplate),
    /// Not usable, with the reason as the user should see it — an
    /// [`ImageError`]'s own words when the bytes were the problem.
    Failed(String),
}

/// The template image, loaded once and then held.
///
/// Loading is a polled state machine rather than a call that returns
/// bytes: on wasm32 it is a `fetch`, which the frame loop cannot await.
pub struct Template {
    source: TemplateSource,
    state: TemplateState,
    /// wasm32 only: where the spawned fetch leaves its result.
    #[cfg(target_arch = "wasm32")]
    pending: Option<std::rc::Rc<std::cell::RefCell<Option<Result<Vec<u8>, String>>>>>,
}

impl Template {
    /// A template to be loaded from `source`.
    #[must_use]
    pub fn new(source: TemplateSource) -> Self {
        Self {
            source,
            state: TemplateState::Loading,
            #[cfg(target_arch = "wasm32")]
            pending: None,
        }
    }

    /// A template from bytes already in hand (tests; a dropped file).
    #[must_use]
    pub fn from_bytes(origin: impl Into<String>, bytes: Vec<u8>) -> Self {
        Self::new(TemplateSource::Bytes {
            origin: origin.into(),
            bytes,
        })
    }

    /// How far loading has got.
    #[must_use]
    pub fn state(&self) -> &TemplateState {
        &self.state
    }

    /// The loaded template, if it loaded and located.
    #[must_use]
    pub fn loaded(&self) -> Option<&LoadedTemplate> {
        match &self.state {
            TemplateState::Ready(t) => Some(t),
            _ => None,
        }
    }

    /// Validate `bytes` and record the result.
    ///
    /// `locate` is the gate: bytes whose parameter block is absent or
    /// ambiguous are refused here, before anything offers to sign them.
    fn accept(&mut self, origin: String, bytes: Vec<u8>) {
        self.state = match aluda_payload_image::locate(&bytes) {
            Ok(offset) => TemplateState::Ready(LoadedTemplate {
                origin,
                sha256: image_sha256(&bytes),
                bytes,
                offset,
            }),
            // The ImageError text is the refusal, verbatim; the origin is
            // prepended so the user knows which file is being refused.
            Err(e) => TemplateState::Failed(format!("{origin}: {e}")),
        };
    }

    /// Advance loading by whatever can be done this frame.
    pub fn poll(&mut self, ctx: &egui::Context) {
        if !matches!(self.state, TemplateState::Loading) {
            return;
        }
        if let TemplateSource::Bytes { origin, bytes } = &self.source {
            let (origin, bytes) = (origin.clone(), bytes.clone());
            self.accept(origin, bytes);
            return;
        }
        self.poll_production(ctx);
    }

    /// Native production source: a path in [`TEMPLATE_ENV`].
    #[cfg(not(target_arch = "wasm32"))]
    fn poll_production(&mut self, _ctx: &egui::Context) {
        let Some(path) = std::env::var_os(TEMPLATE_ENV).filter(|p| !p.is_empty()) else {
            self.state = TemplateState::Failed(format!(
                "no payload template: set {TEMPLATE_ENV} to a `payload.wasm` built \
                 by `aluda build --template` (the desktop build has no page to \
                 fetch one from)"
            ));
            return;
        };
        let shown = path.to_string_lossy().into_owned();
        match std::fs::read(&path) {
            Ok(bytes) => self.accept(format!("{TEMPLATE_ENV}={shown}"), bytes),
            Err(e) => {
                self.state = TemplateState::Failed(format!("cannot read {shown}: {e}"));
            }
        }
    }

    /// wasm32 production source: fetched next to the page.
    #[cfg(target_arch = "wasm32")]
    fn poll_production(&mut self, ctx: &egui::Context) {
        let Some(slot) = self.pending.clone() else {
            // First poll: start the fetch and keep repainting until it
            // lands (the frame loop cannot await it).
            let slot = std::rc::Rc::new(std::cell::RefCell::new(None));
            self.pending = Some(slot.clone());
            let ctx = ctx.clone();
            wasm_bindgen_futures::spawn_local(async move {
                let got = web::fetch_bytes(PAGE_TEMPLATE_URL).await;
                *slot.borrow_mut() = Some(got);
                ctx.request_repaint();
            });
            return;
        };
        let Some(got) = slot.borrow_mut().take() else {
            ctx.request_repaint();
            return;
        };
        match got {
            Ok(bytes) => self.accept(format!("{PAGE_TEMPLATE_URL} (fetched by the page)"), bytes),
            Err(e) => {
                self.state =
                    TemplateState::Failed(format!("cannot fetch {PAGE_TEMPLATE_URL}: {e}"));
            }
        }
    }
}

/// A generated payload: the bytes, their digest and the binding record.
///
/// Not `Eq`: [`CtrlParams`] is seven `f64`s. Comparisons in the tests are
/// over the bytes, which are exact.
#[derive(Debug, Clone, PartialEq)]
pub struct Generated {
    /// The parameters the image was patched to; `None` for a payload
    /// written from equations.
    pub params: Option<CtrlParams>,
    /// The state of the model it was built from, for such a payload
    /// ([`AppState::revision`]).
    pub revision: Option<u64>,
    /// Each key such a payload speaks on, and what the numbers of a
    /// message are.
    pub channels: Vec<(String, Vec<String>)>,
    /// The deployable image.
    pub image: Vec<u8>,
    /// SHA-256 of [`Self::image`].
    pub sha256: [u8; 32],
    /// The `binding.bin` record for that digest.
    pub binding: Vec<u8>,
}

impl Generated {
    /// Patch `template` to `params` and encode the standard binding.
    ///
    /// # Errors
    ///
    /// Whatever [`aluda_payload_image::patch`] or
    /// [`aluda_payload_image::standard_binding`] refuses.
    pub fn produce(template: &[u8], params: CtrlParams) -> Result<Self, ImageError> {
        let image = patch(template, &params)?;
        let sha256 = image_sha256(&image);
        let binding = standard_binding(sha256)?;
        Ok(Self {
            params: Some(params),
            revision: None,
            channels: Vec::new(),
            image,
            sha256,
            binding,
        })
    }

    /// The payload of a component written in equations, with the model's
    /// own parameter values.
    ///
    /// # Errors
    ///
    /// Whatever [`aluda_lower::lower`] refuses.
    pub fn component(
        system: &System,
        name: &str,
        revision: u64,
    ) -> Result<Self, aluda_lower::LowerError> {
        let params = system.unit(name).map(|u| u.param_values());
        let image = aluda_lower::lower(system, name, &params.unwrap_or_default())?;
        let channels = image.inputs.iter().chain(&image.output);
        Ok(Self {
            params: None,
            revision: Some(revision),
            channels: channels
                .map(|c| (c.key.clone(), c.numbers.clone()))
                .collect(),
            image: image.wasm,
            sha256: image.sha256,
            binding: image.binding,
        })
    }

    /// The request this payload would be deployed as: the bytes, the
    /// passphrase a first-use key creation needs, and where it goes.
    #[must_use]
    pub fn request(&self, passphrase: &str, target: DeployTarget) -> DeployRequest {
        DeployRequest {
            image: self.image.clone(),
            binding: self.binding.clone(),
            sha256: self.sha256,
            passphrase: passphrase.to_owned(),
            target,
        }
    }
}

/// Everything the Deploy pane holds between frames.
pub struct DeployState {
    /// Who signs and uploads.
    pub backend: Box<dyn DeployBackend>,
    /// The template image the payload is patched from.
    pub template: Template,
    /// Which model scenario's overrides the parameters resolve with;
    /// `None` is the model's own parameters, unmodified.
    pub scenario: Option<String>,
    /// The component that goes to the node, in a model written in
    /// equations.
    pub component: Option<String>,
    /// The last generated payload, if any.
    pub generated: Option<Generated>,
    /// Why the last generate attempt produced nothing.
    pub gen_error: Option<String>,
    /// `(done, total)` bytes of the deploy in flight.
    pub progress: Option<(usize, usize)>,
    /// Step notes of the deploy in flight, in arrival order.
    pub notes: Vec<String>,
    /// The finished deploy's outcome, or its failure text.
    pub result: Option<Result<DeployOutcome, String>>,
    /// Whether a deploy is running.
    pub in_flight: bool,
    /// Passphrase for a first-use key's encrypted backup, as typed.
    ///
    /// Kept in memory for the session only, and never stored: it
    /// protects the backup file, and a copy of it beside that file would
    /// make the encryption decorative.
    pub passphrase: String,
    /// Where the next deploy goes ([`DeployTarget`]).
    pub target: DeployTarget,
    /// The endpoint address the remote target is edited through, kept
    /// even while Web Serial is selected so switching back and forth
    /// does not lose it.
    pub endpoint: String,
    /// The node id, likewise.
    pub node: String,
    /// The OIDC issuer the page signs in to for the endpoint.
    pub issuer: String,
    /// How the sign-in stands ([`SignIn`]).
    pub sign_in: SignIn,
    /// What the deployment serving the page names for the two addresses
    /// above ([`crate::site`]); applied once, as a prefill.
    pub site: Site,
    /// Addresses the deployment named that the page will not use, each
    /// with the reason ([`Self::apply_site`]).
    pub site_problems: Vec<String>,
}

/// How the page's sign-in to the endpoint's identity provider stands.
///
/// Nothing is persisted: middleware's `OidcSession` keeps the access token
/// in memory for the life of the page and no refresh token at all (a
/// credential in web storage is readable by any script on the origin), so
/// a reload is a new sign-in and this enum is the whole of what aluda
/// knows about it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum SignIn {
    /// No sign-in has been attempted, or the last one was forgotten.
    #[default]
    Out,
    /// Asked for, and the provider has not answered with a code yet.
    Starting,
    /// A device-grant prompt is on screen and the page is polling.
    Prompt {
        /// The code the operator types at the provider.
        user_code: String,
        /// Where they type it.
        verification_uri: String,
    },
    /// There is a token worth sending.
    In,
    /// The sign-in did not complete, in the provider's own words.
    Failed(String),
}

impl SignIn {
    /// Whether a bearer is available for a session.
    #[must_use]
    pub fn is_in(&self) -> bool {
        matches!(self, SignIn::In)
    }

    /// Whether an answer is still owed by the provider.
    ///
    /// Both non-terminal states, and both need the frame loop pumped:
    /// [`SignIn::Starting`] is waiting for the device code and
    /// [`SignIn::Prompt`] is polling for the approval, and each outcome
    /// arrives from a JavaScript promise rather than from an input event
    /// ([`DeployState::poll`]).
    #[must_use]
    pub fn is_waiting(&self) -> bool {
        matches!(self, SignIn::Starting | SignIn::Prompt { .. })
    }
}

impl DeployState {
    /// The production state for this target: the real backend and the
    /// target's own template source.
    #[must_use]
    pub fn new() -> Self {
        Self::with(default_backend(), Template::new(TemplateSource::Production))
            .with_site(Site::new(SiteSource::Page))
    }

    /// A state over an explicit backend and template (tests; a future
    /// "deploy to this other thing" action).
    #[must_use]
    pub fn with(backend: Box<dyn DeployBackend>, template: Template) -> Self {
        Self {
            backend,
            template,
            scenario: None,
            component: None,
            generated: None,
            gen_error: None,
            progress: None,
            notes: Vec::new(),
            result: None,
            in_flight: false,
            passphrase: String::new(),
            target: DeployTarget::default(),
            endpoint: String::new(),
            node: String::new(),
            issuer: String::new(),
            sign_in: SignIn::Out,
            site: Site::unconfigured(),
            site_problems: Vec::new(),
        }
    }

    /// The same state, configured by `site` instead of by nothing.
    #[must_use]
    pub fn with_site(mut self, site: Site) -> Self {
        self.site = site;
        self
    }

    /// Prefill the endpoint and the issuer from what the deployment names.
    ///
    /// A prefill and nothing more: a field the operator has already typed
    /// in is left alone, and the target is not switched — Web Serial stays
    /// the default, because a deployment having an endpoint says nothing
    /// about where this operator's board is.
    ///
    /// Each address is held to the rule a typed one is
    /// ([`remote::endpoint_problem`]). One that fails it is not put in the
    /// field: the page would refuse to post a token there anyway, and a
    /// prefilled address reads as one the deployment vouches for. It is
    /// reported in [`Self::site_problems`] instead, so a mistake in the
    /// deployment's settings is visible on the pane rather than a field
    /// that is mysteriously empty.
    pub fn apply_site(&mut self, config: &SiteConfig) {
        let mut prefill = |name: &str, named: Option<&String>, field: &mut String| {
            let Some(url) = named else { return };
            if let Some(problem) = remote::endpoint_problem(url) {
                self.site_problems
                    .push(format!("{PAGE_CONFIG_URL} {name}: {problem}"));
            } else if field.trim().is_empty() {
                field.clone_from(url);
            }
        };
        prefill("endpoint", config.endpoint.as_ref(), &mut self.endpoint);
        prefill("issuer", config.issuer.as_ref(), &mut self.issuer);
    }

    /// Select `target`, keeping the remote fields so switching back is
    /// not a retype.
    pub fn select_target(&mut self, target: DeployTarget) {
        if let DeployTarget::RemoteNode { base_url, node } = &target {
            self.endpoint = base_url.clone();
            self.node = node.clone();
        }
        self.target = target;
    }

    /// The remote target the endpoint and node fields currently describe.
    #[must_use]
    pub fn edited_remote(&self) -> DeployTarget {
        DeployTarget::remote(self.endpoint.trim(), self.node.trim())
    }

    /// Start a sign-in to [`Self::issuer`], or refuse an empty one here
    /// rather than letting the provider refuse it a round trip later.
    pub fn begin_sign_in(&mut self) {
        let issuer = self.issuer.trim().to_owned();
        if let Some(problem) = remote::endpoint_problem(&issuer) {
            // The issuer is checked with the endpoint's own URL rule:
            // it is where a token is posted, so it carries the same
            // requirement.
            self.sign_in = SignIn::Failed(problem);
            return;
        }
        self.sign_in = SignIn::Starting;
        self.backend.sign_in(&issuer);
    }

    /// Advance the template load and drain the backend's events.
    ///
    /// Called once per frame from [`crate::AludaApp::show`] — not from the
    /// pane — so a deploy keeps making progress while the user looks at
    /// another tab.
    pub fn poll(&mut self, ctx: &egui::Context) {
        self.template.poll(ctx);
        if let Some(config) = self.site.poll(ctx) {
            self.apply_site(&config);
        }
        while let Some(event) = self.backend.poll() {
            match event {
                DeployEvent::Progress { done, total } => self.progress = Some((done, total)),
                DeployEvent::Note(text) => self.notes.push(text),
                DeployEvent::Done(outcome) => {
                    self.in_flight = false;
                    self.result = Some(Ok(outcome));
                }
                DeployEvent::Failed(text) => {
                    self.in_flight = false;
                    self.result = Some(Err(text));
                }
                DeployEvent::SignedIn(state) => self.sign_in = state,
            }
        }
        if self.needs_frames() {
            ctx.request_repaint();
        }
    }

    /// Whether something is in flight whose outcome arrives from outside
    /// the frame loop, so the loop has to be kept running.
    ///
    /// eframe's web runner runs the loop only when a repaint was asked
    /// for, and every asynchronous answer here comes from a JavaScript
    /// promise rather than from an input event. A sign-in needs this as
    /// much as a deploy does: a device grant is a prompt that arrives,
    /// then an approval that completes minutes later. Without the pump
    /// the pane sits on "asking the provider for a device code" — or,
    /// worse, on "enter the code" with the token already in hand and
    /// `Sign and upload` still hidden — until some unrelated input event
    /// happens to request a frame.
    ///
    /// A predicate rather than an expression inlined in [`Self::poll`]
    /// because a fresh `egui::Context` already reports a pending repaint,
    /// so a test asserting `has_requested_repaint` after one `poll`
    /// asserts nothing. This is the decision, and it is tested directly;
    /// `tests/live.rs` covers the frame loop consuming it.
    #[must_use]
    pub fn needs_frames(&self) -> bool {
        self.in_flight || self.sign_in.is_waiting()
    }

    /// Patch the template to `params`, recording the image or the refusal.
    ///
    /// The refusal is [`ImageError`]'s own `Display` text: those messages
    /// say what to rebuild, so paraphrasing them loses the instruction.
    pub fn generate(&mut self, params: CtrlParams) {
        let produced = match self.template.loaded() {
            Some(template) => {
                Generated::produce(&template.bytes, params).map_err(|e| e.to_string())
            }
            // Unreachable from the pane (the action only exists once the
            // template is Ready), but reported rather than ignored.
            None => Err("no payload template is loaded".to_owned()),
        };
        match produced {
            Ok(generated) => {
                self.generated = Some(generated);
                self.gen_error = None;
            }
            Err(text) => {
                self.generated = None;
                self.gen_error = Some(text);
            }
        }
    }

    /// Builds the payload of the chosen component of a model.
    pub fn build(&mut self, system: &System, revision: u64) {
        let name = self.component.as_deref().unwrap_or_default();
        let built = Generated::component(system, name, revision);
        self.gen_error = built.as_ref().err().map(ToString::to_string);
        self.generated = built.ok();
        self.result = None;
    }

    /// How the last failure should be read: a sign-in to redo, or a
    /// transport that failed ([`remote::Refusal`]).
    ///
    /// `None` when nothing failed. The distinction matters because both
    /// arrive as the same [`DeployEvent::Failed`] text and they need
    /// opposite things from the operator (AL-WEB-16).
    #[must_use]
    pub fn refusal(&self) -> Option<remote::Refusal> {
        match &self.result {
            Some(Err(text)) => Some(remote::classify_refusal(text)),
            _ => None,
        }
    }

    /// Hand the generated payload to the backend to sign and upload.
    pub fn deploy(&mut self) {
        let Some(generated) = &self.generated else {
            // Same as `generate`: the pane gates the action on a payload
            // existing, so this is a belt-and-braces refusal.
            self.result = Some(Err(
                "nothing to deploy: generate the payload first".to_owned()
            ));
            return;
        };
        // Both of these are gated in the pane too; refused here as well
        // because `deploy()` is public and an upload that starts without
        // an address or without a bearer fails half way through a
        // sequence that is not safe to retry.
        if let Some(problem) = self.target.configuration_problem() {
            self.result = Some(Err(problem));
            return;
        }
        if self.target.is_remote() && !self.sign_in.is_in() {
            // Worded as middleware's own `OidcSession::token` refusal
            // ends, so `remote::classify_refusal` reads it as a sign-in
            // to redo rather than as a node that is not answering.
            self.result = Some(Err(format!(
                "not signed in to the endpoint{}: sign in first",
                match self.target.base_url() {
                    Some(url) if !url.is_empty() => format!(" at {url}"),
                    _ => String::new(),
                }
            )));
            return;
        }
        self.progress = None;
        self.notes.clear();
        self.result = None;
        self.in_flight = true;
        let request = generated.request(&self.passphrase, self.target.clone());
        self.backend.start(request);
    }
}

impl Default for DeployState {
    fn default() -> Self {
        Self::new()
    }
}

/// The controller parameters the payload would carry.
///
/// Resolution reuses the simulator's, rather than re-reading the TOML:
/// start from the reference base set
/// ([`aluda_sim::robot::default_params`], §2.4), overlay the model's own
/// flattened parameters (`aluda_ir::Ir::params`, the same dotted paths —
/// so an edit in the Editor pane moves these numbers), apply the selected
/// scenario's overrides, then read the seven paths. That is exactly
/// the rung crates' `ctrl_params_for`
/// (`crates/aluda-rung/src/lib.rs`, private there — it moved out of
/// `aluda-sil` with the M10 rung split) plus the model overlay, with the same fallbacks
/// `aluda_sim::robot::GoToGoalController::step` uses, so the pane can
/// never show a parameter set the simulator would not run.
///
/// Scenario overrides come from the parsed model (as the Scenarios pane's
/// sweeps section takes them), not from
/// `aluda_sim::robot::reference_scenarios`, so a model that renames or
/// retunes a scenario deploys what it says.
#[must_use]
pub fn resolved_params(state: &AppState) -> CtrlParams {
    let mut p = aluda_sim::robot::default_params();
    if let Some(ir) = &state.ir {
        for (path, value) in &ir.params {
            p.set(path, *value);
        }
    }
    if let Some(scenario) = selected_scenario(state) {
        for o in &scenario.overrides {
            p.set(&o.path, o.value);
        }
    }
    let d = CtrlParams::DEFAULT;
    CtrlParams {
        r: p.get("plant.r").unwrap_or(d.r),
        track: p.get("plant.track").unwrap_or(d.track),
        kv: p.get("controller.kv").unwrap_or(d.kv),
        kw: p.get("controller.kw").unwrap_or(d.kw),
        vmax: p.get("controller.vmax").unwrap_or(d.vmax),
        wmax: p.get("controller.wmax").unwrap_or(d.wmax),
        rho_gate: p.get("controller.rho_gate").unwrap_or(d.rho_gate),
    }
}

/// The model scenario [`DeployState::scenario`] names, if the model has it.
#[must_use]
pub fn selected_scenario(state: &AppState) -> Option<&aluda_model::Scenario> {
    let name = state.deploy.scenario.as_deref()?;
    state
        .model
        .as_ref()?
        .scenarios
        .iter()
        .find(|s| s.name == name)
}

/// The backend this target actually deploys with.
#[must_use]
pub fn default_backend() -> Box<dyn DeployBackend> {
    #[cfg(target_arch = "wasm32")]
    return Box::new(web::WebDeploy::new());
    #[cfg(not(target_arch = "wasm32"))]
    return Box::new(native::NativeDeploy::default());
}

/// Why the desktop build does not deploy from this pane.
#[cfg(not(target_arch = "wasm32"))]
pub const NATIVE_REFUSAL: &str = "the desktop build has no Web Serial: deploy from a \
     Chrome or Edge page, or run `aluda deploy` (rungs C5/C6), which signs and uploads \
     the same bytes over the serial loader or the mTLS mesh";

/// Why the desktop build does not sign in to the endpoint's provider.
///
/// Not a stub: the device grant needs a browser to show the prompt in,
/// and the desktop path to a remote node is `mwctl`'s own sign-in, which
/// already exists and holds its token where a page cannot.
#[cfg(not(target_arch = "wasm32"))]
pub const NATIVE_SIGN_IN_REFUSAL: &str = "the desktop build has no browser sign-in: `mwctl` \
     signs in with the same device grant and reaches a node over the mTLS mesh directly, \
     which needs no endpoint at all";

/// The desktop backend: no Web Serial, no JSPI, and a `start` that says
/// where deploying from the desktop actually happens.
///
/// This is not a stub standing in for missing work — the desktop binary
/// genuinely has no browser API to use, and `aluda deploy` is the real
/// path there. It is also what makes `unsupported_browser_is_reported`
/// run on a test runner with no browser at all.
#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::collections::VecDeque;

    use super::{
        Capabilities, DeployBackend, DeployEvent, DeployRequest, NATIVE_REFUSAL,
        NATIVE_SIGN_IN_REFUSAL, SignIn,
    };

    /// See the module docs.
    #[derive(Default)]
    pub struct NativeDeploy {
        events: VecDeque<DeployEvent>,
    }

    impl DeployBackend for NativeDeploy {
        fn capabilities(&self) -> Capabilities {
            Capabilities::NONE
        }

        fn start(&mut self, _req: DeployRequest) {
            self.events
                .push_back(DeployEvent::Failed(NATIVE_REFUSAL.to_owned()));
        }

        fn sign_in(&mut self, _issuer: &str) {
            self.events.push_back(DeployEvent::SignedIn(SignIn::Failed(
                NATIVE_SIGN_IN_REFUSAL.to_owned(),
            )));
        }

        fn poll(&mut self) -> Option<DeployEvent> {
            self.events.pop_front()
        }
    }
}

/// The browser backend: middleware's own browser deploy code, reached
/// through one small JavaScript module.
#[cfg(target_arch = "wasm32")]
mod web {
    use std::cell::{Cell, RefCell};
    use std::collections::VecDeque;
    use std::rc::Rc;

    use wasm_bindgen::JsCast as _;
    use wasm_bindgen::prelude::*;

    use super::{
        Capabilities, DeployBackend, DeployEvent, DeployOutcome, DeployRequest, DeployTarget,
        SignIn,
    };

    /// The JavaScript side of the deploy seam.
    ///
    /// Nothing here reimplements signing or uploading: middleware's
    /// browser code already does all of it
    /// (`web/src/device/upload.ts` `trustedUpload`, which reads
    /// `sys/trust/info`, decides signed vs unsigned vs refuse via
    /// `web/src/trust/wire.ts` `planUpload`, signs the commit with
    /// `web/src/trust/crypto.ts` `signImage` and installs the binding
    /// record with `web/src/device/binding.ts` `installBinding`; the
    /// signing key comes from `web/src/trust/keyStore.ts`). This module
    /// declares the boundary and nothing else.
    ///
    /// # The contract `aluda-deploy.js` must satisfy
    ///
    /// ```text
    /// export function aludaCapabilities(): {
    ///   webSerial: boolean;      // "serial" in navigator
    ///   jspi: boolean;           // typeof WebAssembly.Suspending === "function"
    ///   secureContext: boolean;  // globalThis.isSecureContext
    /// };
    ///
    /// export type AludaDeployEvent =
    ///   | { kind: "progress"; done: number; total: number }
    ///   | { kind: "note"; text: string }
    ///   | { kind: "done"; version?: number; fingerprint?: string; nodeId?: string }
    ///   | { kind: "failed"; text: string };
    ///
    /// export function aludaDeploy(
    ///   image: Uint8Array,
    ///   binding: Uint8Array,
    ///   onEvent: (e: AludaDeployEvent) => void,
    ///   passphrase?: string,
    /// ): Promise<unknown>;
    ///
    /// // M9, the endpoint. Same rules, same event shape.
    /// export function aludaRemoteCapabilities(): {
    ///   webSocket: boolean;      // typeof WebSocket === "function"
    ///   secureContext: boolean;  // globalThis.isSecureContext
    /// };
    ///
    /// export function aludaSignIn(
    ///   issuer: string,
    ///   onPrompt: (p: { kind: "prompt"; userCode: string; verificationUri: string }
    ///                 | { kind: "signedIn" }
    ///                 | { kind: "failed"; text: string }) => void,
    /// ): Promise<unknown>;
    ///
    /// export function aludaDeployRemote(opts: {
    ///   image: Uint8Array;
    ///   binding: Uint8Array;
    ///   onEvent: (e: AludaDeployEvent) => void;
    ///   passphrase?: string;
    ///   baseUrl: string;
    ///   node: string;
    /// }): Promise<unknown>;
    ///
    /// export function aludaMonitor(opts: {
    ///   baseUrl: string;
    ///   node: string;
    ///   onSample: (s: { key: string; payload: Uint8Array; atMs: number }) => void;
    ///   onReady: (r: { node: string; abi: number; keys: string[]; telemetry: string[] }) => void;
    ///   onProbe: (ms: number) => void;
    ///   onClosed: (reason?: string) => void;
    /// }): { probe(): void; close(): void };
    ///
    /// export function aludaMonitorProbe(handle: unknown): void;
    /// export function aludaMonitorClose(handle: unknown): void;
    /// ```
    ///
    /// The promise's resolved value is ignored: the outcome is the `done`
    /// event, so the one source of truth is the event stream.
    ///
    /// Rules the Rust side relies on:
    ///
    /// * `aludaCapabilities` is **synchronous**, pure and cheap: it is
    ///   called every frame. It must never throw — report an absent API as
    ///   `false`, not as an exception.
    /// * `aludaDeploy` emits exactly one terminal event, `done` or
    ///   `failed`, and emits it before the promise settles. A promise that
    ///   resolves without a terminal event, or rejects, is reported to the
    ///   user as a failure (the rejection's `message` when it has one).
    /// * `onEvent` is called synchronously from the JS side; every event
    ///   is queued and consumed on a later frame, so the callback must not
    ///   expect a return value and must not be retained after the promise
    ///   settles (the Rust closure is dropped then).
    /// * `progress.done` counts bytes of `image` the device has
    ///   acknowledged and `total` is `image.length` — the numbers
    ///   `uploadPayload`'s `onProgress` already reports.
    /// * `failed.text` is shown to the user verbatim, so it carries
    ///   middleware's own wording (`UploadError`, `TrustRefusal`), not a
    ///   paraphrase: those messages say what to do next.
    /// * `image` is the exact bytes to store (the digest the device signs
    ///   is over them); `binding` is the encoded binding record for that
    ///   digest, to install with `installBinding`.
    /// * Port selection, claiming and any confirm-unsigned prompt belong
    ///   to the JS side. `aludaDeploy` is called from the frame loop
    ///   shortly after the user's click, so a `navigator.serial.requestPort`
    ///   it makes runs inside that activation window; reusing an
    ///   already-granted port is preferred.
    /// * Whether middleware's deploy bundle (`mw-deploy.js`, which
    ///   `aluda-deploy.js` imports lazily) is beside the page is **not** a
    ///   capability: a missing bundle is how the page was built, not what
    ///   the browser can do, and it arrives as a terminal `failed` event
    ///   instead. The Rust side therefore never shows "unsupported
    ///   browser" for a missing file.
    ///
    /// The fourth argument is the passphrase from
    /// [`DeployRequest::passphrase`], used only when this browser holds no
    /// signing key yet: middleware refuses to create a key it cannot back
    /// up, because a non-extractable key cannot be escrowed afterwards.
    /// It is passed as an empty string when the user left the field
    /// blank, which `aluda-deploy.js` treats as "do not create one", so a
    /// first deploy from a fresh profile fails with middleware's own
    /// wording rather than quietly storing an unbacked-up key.
    ///
    /// The module is declared with `raw_module`, so its path is resolved
    /// by the browser relative to the wasm-bindgen glue in `dist/` — where
    /// `index.html`'s `rel="copy-file"` puts `aluda-deploy.js` — rather
    /// than by wasm-bindgen at build time. One copy of the file, the one
    /// the page ships, and a Rust side that compiles either way.
    ///
    /// # The M9 additions, and the rules they inherit
    ///
    /// `aludaRemoteCapabilities` is bound by exactly the
    /// `aludaCapabilities` rules: synchronous, pure, cheap, called every
    /// frame, and it never throws. It reports what the *browser* has and
    /// nothing about how the page was built or where it is pointed — so
    /// neither a missing bundle nor an unconfigured endpoint appears
    /// there.
    ///
    /// `aludaDeployRemote` resolves the same outcome shape and emits
    /// exactly one terminal event before its promise settles, like
    /// `aludaDeploy`. It must reach the node through middleware's own
    /// adapter (`web/src/mesh/wsgw.ts` `wsgwPort`), which presents the
    /// endpoint as the byte-stream `PortLike` the published `deploy()`
    /// already injects in its tests — so `trustedUpload` and `deploy()`
    /// run over the mesh **unchanged** and there stays exactly one
    /// implementation of the upload sequence. A second one in
    /// `aluda-deploy.js` would be the one thing this boundary exists to
    /// prevent.
    ///
    /// A bundle that is absent, or present but too old to export the mesh
    /// adapter, is a terminal `failed` event carrying build instructions —
    /// never an unsupported-browser report, by the rule above.
    ///
    /// `aludaMonitor` returns an opaque handle; `aludaMonitorProbe` and
    /// `aludaMonitorClose` act on it. The handle is opaque because the
    /// Rust side has no business reaching into a JS object's methods, and
    /// `probe` is one attempt with no retry — a resent request would be
    /// measured inside the same round trip and the figure would be a
    /// fiction.
    #[wasm_bindgen(raw_module = "./aluda-deploy.js")]
    extern "C" {
        #[wasm_bindgen(js_name = "aludaCapabilities")]
        fn aluda_capabilities() -> JsValue;

        #[wasm_bindgen(js_name = "aludaRemoteCapabilities")]
        fn aluda_remote_capabilities() -> JsValue;

        #[wasm_bindgen(js_name = "aludaDeploy")]
        fn aluda_deploy(
            image: js_sys::Uint8Array,
            binding: js_sys::Uint8Array,
            on_event: &js_sys::Function,
            passphrase: &str,
        ) -> js_sys::Promise;

        #[wasm_bindgen(js_name = "aludaDeployRemote")]
        fn aluda_deploy_remote(options: &JsValue) -> js_sys::Promise;

        #[wasm_bindgen(js_name = "aludaSignIn")]
        fn aluda_sign_in(issuer: &str, on_prompt: &js_sys::Function) -> js_sys::Promise;
    }

    /// A field of a JS object, or `JsValue::UNDEFINED`.
    fn field(obj: &JsValue, name: &str) -> JsValue {
        js_sys::Reflect::get(obj, &JsValue::from_str(name)).unwrap_or(JsValue::UNDEFINED)
    }

    /// A string field, or `None` when absent or not a string.
    fn string_field(obj: &JsValue, name: &str) -> Option<String> {
        field(obj, name).as_string()
    }

    /// A non-negative integer field, saturating; `0` when absent.
    fn usize_field(obj: &JsValue, name: &str) -> usize {
        let n = field(obj, name).as_f64().unwrap_or(0.0);
        if n.is_finite() && n > 0.0 {
            n as usize
        } else {
            0
        }
    }

    /// Readable text for a rejected promise or a thrown value.
    fn js_error_text(e: &JsValue) -> String {
        if let Some(s) = e.as_string() {
            return s;
        }
        if let Some(s) = string_field(e, "message") {
            return s;
        }
        format!("{e:?}")
    }

    /// One `AludaDeployEvent` as the Rust side sees it.
    fn parse_event(value: &JsValue) -> DeployEvent {
        let kind = string_field(value, "kind").unwrap_or_default();
        match kind.as_str() {
            "progress" => DeployEvent::Progress {
                done: usize_field(value, "done"),
                total: usize_field(value, "total"),
            },
            "note" => DeployEvent::Note(string_field(value, "text").unwrap_or_default()),
            "done" => DeployEvent::Done(DeployOutcome {
                version: field(value, "version")
                    .as_f64()
                    .filter(|v| v.is_finite() && *v >= 0.0)
                    .map(|v| v as u32),
                fingerprint: string_field(value, "fingerprint"),
                node_id: string_field(value, "nodeId"),
            }),
            "failed" => DeployEvent::Failed(
                string_field(value, "text")
                    .unwrap_or_else(|| "the deploy failed without a reason".to_owned()),
            ),
            // Contract drift, not a reason to fail an upload that may
            // already have happened: shown as a note and nothing more.
            other => DeployEvent::Note(format!("unrecognised deploy event `{other}`")),
        }
    }

    /// Fetch `url` relative to the page (used for the template image).
    pub(super) async fn fetch_bytes(url: &str) -> Result<Vec<u8>, String> {
        let window = web_sys::window().ok_or_else(|| "no window".to_owned())?;
        let response = wasm_bindgen_futures::JsFuture::from(window.fetch_with_str(url))
            .await
            .map_err(|e| js_error_text(&e))?
            .dyn_into::<web_sys::Response>()
            .map_err(|_| "fetch did not return a Response".to_owned())?;
        if !response.ok() {
            return Err(format!(
                "HTTP {} {}",
                response.status(),
                response.status_text()
            ));
        }
        let buffer = wasm_bindgen_futures::JsFuture::from(
            response.array_buffer().map_err(|e| js_error_text(&e))?,
        )
        .await
        .map_err(|e| js_error_text(&e))?;
        Ok(js_sys::Uint8Array::new(&buffer).to_vec())
    }

    /// Browser backend: see the extern block's contract.
    pub struct WebDeploy {
        events: Rc<RefCell<VecDeque<DeployEvent>>>,
        /// Whether a terminal event was seen, so a settling promise does
        /// not report a second outcome.
        terminal: Rc<Cell<bool>>,
    }

    impl WebDeploy {
        /// An idle backend.
        pub fn new() -> Self {
            Self {
                events: Rc::new(RefCell::new(VecDeque::new())),
                terminal: Rc::new(Cell::new(false)),
            }
        }
    }

    impl DeployBackend for WebDeploy {
        fn capabilities(&self) -> Capabilities {
            let caps = aluda_capabilities();
            // Two synchronous, pure calls per frame rather than one
            // widened object: the Web Serial answer is M8's, unchanged,
            // and the remote answer is a different question that a
            // browser without Web Serial still answers yes to.
            let remote = aluda_remote_capabilities();
            Capabilities {
                web_serial: field(&caps, "webSerial").as_bool().unwrap_or(false),
                jspi: field(&caps, "jspi").as_bool().unwrap_or(false),
                secure_context: field(&caps, "secureContext").as_bool().unwrap_or(false),
                web_socket: field(&remote, "webSocket").as_bool().unwrap_or(false),
            }
        }

        fn sign_in(&mut self, issuer: &str) {
            let sink = Rc::clone(&self.events);
            let on_prompt = Closure::<dyn FnMut(JsValue)>::new(move |value: JsValue| {
                let kind = string_field(&value, "kind").unwrap_or_default();
                let state = match kind.as_str() {
                    "prompt" => SignIn::Prompt {
                        user_code: string_field(&value, "userCode").unwrap_or_default(),
                        verification_uri: string_field(&value, "verificationUri")
                            .unwrap_or_default(),
                    },
                    "signedIn" => SignIn::In,
                    // Anything else, including contract drift, is a
                    // refusal: a sign-in whose state is unknown must not
                    // read as a token in hand.
                    _ => SignIn::Failed(
                        string_field(&value, "text")
                            .unwrap_or_else(|| format!("the sign-in reported `{kind}`")),
                    ),
                };
                sink.borrow_mut().push_back(DeployEvent::SignedIn(state));
            });
            let promise = aluda_sign_in(issuer, on_prompt.as_ref().unchecked_ref());
            let events = Rc::clone(&self.events);
            wasm_bindgen_futures::spawn_local(async move {
                let settled = wasm_bindgen_futures::JsFuture::from(promise).await;
                drop(on_prompt);
                if let Err(e) = settled {
                    events
                        .borrow_mut()
                        .push_back(DeployEvent::SignedIn(SignIn::Failed(js_error_text(&e))));
                }
            });
        }

        fn start(&mut self, req: DeployRequest) {
            self.terminal.set(false);
            let sink = Rc::clone(&self.events);
            let seen = Rc::clone(&self.terminal);
            let on_event = Closure::<dyn FnMut(JsValue)>::new(move |value: JsValue| {
                let event = parse_event(&value);
                if matches!(event, DeployEvent::Done(_) | DeployEvent::Failed(_)) {
                    seen.set(true);
                }
                sink.borrow_mut().push_back(event);
            });
            let image = js_sys::Uint8Array::from(req.image.as_slice());
            let binding = js_sys::Uint8Array::from(req.binding.as_slice());
            // One upload sequence, two destinations: the only difference
            // is which `PortLike` middleware's `deploy()` is handed, and
            // that choice is made in `aluda-deploy.js` from these two
            // fields. Nothing about the bytes or the signing changes.
            let promise = match &req.target {
                DeployTarget::RemoteNode { base_url, node } => {
                    let options = js_sys::Object::new();
                    let set = |name: &str, value: &JsValue| {
                        let _ = js_sys::Reflect::set(&options, &JsValue::from_str(name), value);
                    };
                    set("image", image.as_ref());
                    set("binding", binding.as_ref());
                    set("onEvent", on_event.as_ref());
                    set("passphrase", &JsValue::from_str(&req.passphrase));
                    set("baseUrl", &JsValue::from_str(base_url));
                    set("node", &JsValue::from_str(node));
                    aluda_deploy_remote(options.as_ref())
                }
                DeployTarget::WebSerial => aluda_deploy(
                    image,
                    binding,
                    on_event.as_ref().unchecked_ref(),
                    &req.passphrase,
                ),
            };
            let events = Rc::clone(&self.events);
            let terminal = Rc::clone(&self.terminal);
            wasm_bindgen_futures::spawn_local(async move {
                let settled = wasm_bindgen_futures::JsFuture::from(promise).await;
                // The closure must outlive the promise it was passed to.
                drop(on_event);
                if terminal.get() {
                    return;
                }
                let text = match settled {
                    Err(e) => js_error_text(&e),
                    Ok(_) => "the deploy helper finished without reporting a result".to_owned(),
                };
                events.borrow_mut().push_back(DeployEvent::Failed(text));
            });
        }

        fn poll(&mut self) -> Option<DeployEvent> {
            self.events.borrow_mut().pop_front()
        }
    }
}

/// Requests a [`FakeBackend`] was asked to deploy.
///
/// Shared, because the backend itself lives inside the app under test
/// behind a `Box<dyn DeployBackend>`: the handle is how a test asserts
/// that the pane deployed exactly the bytes it displayed.
pub type FakeRequests = std::rc::Rc<std::cell::RefCell<Vec<DeployRequest>>>;

/// The test double: settable capabilities and a scripted event queue.
///
/// Public rather than `#[cfg(test)]` so the egui_kittest integration tests
/// (a separate crate) can drive the pane's deploy branches without a
/// browser. It is never constructed by the app itself.
pub struct FakeBackend {
    capabilities: Capabilities,
    events: std::collections::VecDeque<DeployEvent>,
    requests: FakeRequests,
    sign_ins: FakeSignIns,
}

/// Issuers a [`FakeBackend`] was asked to sign in to.
pub type FakeSignIns = std::rc::Rc<std::cell::RefCell<Vec<String>>>;

impl FakeBackend {
    /// A backend with the given capabilities and no scripted events.
    #[must_use]
    pub fn new(capabilities: Capabilities) -> Self {
        Self {
            capabilities,
            events: std::collections::VecDeque::new(),
            requests: FakeRequests::default(),
            sign_ins: FakeSignIns::default(),
        }
    }

    /// A backend that will emit `events` once `start` is called.
    #[must_use]
    pub fn scripted(capabilities: Capabilities, events: Vec<DeployEvent>) -> Self {
        Self {
            events: events.into(),
            ..Self::new(capabilities)
        }
    }

    /// A handle on the requests this backend is asked to deploy.
    #[must_use]
    pub fn requests(&self) -> FakeRequests {
        std::rc::Rc::clone(&self.requests)
    }

    /// A handle on the issuers this backend is asked to sign in to.
    #[must_use]
    pub fn sign_ins(&self) -> FakeSignIns {
        std::rc::Rc::clone(&self.sign_ins)
    }
}

impl DeployBackend for FakeBackend {
    fn capabilities(&self) -> Capabilities {
        self.capabilities
    }

    fn start(&mut self, req: DeployRequest) {
        self.requests.borrow_mut().push(req);
    }

    fn sign_in(&mut self, issuer: &str) {
        self.sign_ins.borrow_mut().push(issuer.to_owned());
    }

    fn poll(&mut self) -> Option<DeployEvent> {
        // Events stay queued until a deploy or a sign-in actually starts,
        // so no test can see progress the pane could not have asked for.
        if self.requests.borrow().is_empty() && self.sign_ins.borrow().is_empty() {
            return None;
        }
        self.events.pop_front()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use aluda_payload_image::{PARAM_BLOCK_LEN, TEMPLATE_PARAMS, param_block};

    use super::*;

    /// A stand-in template: the sentinel parameter block surrounded by
    /// filler, which is all [`aluda_payload_image::locate`] looks for.
    ///
    /// A *real* template image is not needed to test this crate: that a
    /// patched real image equals a baked build of the same parameters is
    /// proven by `template_patching_equals_a_baked_build` in
    /// `aluda-codegen-wasm` and by the SIL rung C3 gate, which run the
    /// toolchain. Here the question is only whether the pane patches the
    /// bytes it was given and shows what it produced.
    fn fake_template() -> Vec<u8> {
        let mut bytes = vec![0xAAu8; 64];
        bytes.extend_from_slice(&param_block(&TEMPLATE_PARAMS));
        bytes.extend_from_slice(&[0xBBu8; 32]);
        bytes
    }

    #[test]
    fn capabilities_name_what_is_missing() {
        assert!(Capabilities::ALL.can_deploy());
        assert!(Capabilities::ALL.missing().is_empty());
        assert_eq!(
            Capabilities::NONE.missing(),
            vec![
                "Web Serial",
                "JSPI",
                "a secure context (https or localhost)"
            ]
        );
        // Each capability alone is not enough.
        let serial_only = Capabilities {
            web_serial: true,
            ..Capabilities::NONE
        };
        assert!(!serial_only.can_deploy());
        assert_eq!(
            serial_only.missing(),
            vec!["JSPI", "a secure context (https or localhost)"]
        );
        let no_jspi = Capabilities {
            jspi: false,
            ..Capabilities::ALL
        };
        assert!(!no_jspi.can_deploy());
        assert_eq!(no_jspi.missing(), vec!["JSPI"]);
    }

    /// AL-WEB-07: the message names what is missing and the browser that
    /// would work, and reads as a limitation rather than a failure.
    #[test]
    fn the_unsupported_message_names_the_browser_and_the_gap() {
        let text = unsupported_message(Capabilities::NONE);
        assert!(
            text.contains(
                "Web Serial, JSPI and a secure context (https or localhost) are unavailable"
            ),
            "all three gaps are listed, and read as plural: {text}"
        );
        assert!(text.contains("Chrome or Edge on the desktop"));
        assert!(text.contains("`aluda deploy`"));
        assert!(!text.contains("error"), "not phrased as a failure: {text}");

        // One gap reads as one gap.
        let one = unsupported_message(Capabilities {
            jspi: false,
            ..Capabilities::ALL
        });
        assert!(one.starts_with("this browser cannot deploy from the page: JSPI is unavailable"));

        // A capable browser has nothing to say.
        assert_eq!(unsupported_message(Capabilities::ALL), "");
    }

    /// The capability question is asked **per target**. The Web Serial
    /// answer is M8's, unchanged; the remote answer is a different
    /// question that a browser with no Web Serial at all answers yes to.
    #[test]
    fn the_capability_question_is_per_target() {
        let remote = DeployTarget::remote("https://wsgw.example.com", "00000000000000a1");

        // Safari, Firefox, anything on iOS: cannot deploy over Web
        // Serial, can deploy to a node.
        assert!(!Capabilities::REMOTE_ONLY.can_deploy());
        assert!(!Capabilities::REMOTE_ONLY.can_deploy_to(&DeployTarget::WebSerial));
        assert!(
            Capabilities::REMOTE_ONLY.can_deploy_to(&remote),
            "a remote deploy needs neither Web Serial nor JSPI"
        );
        assert!(Capabilities::REMOTE_ONLY.missing_for(&remote).is_empty());
        assert_eq!(target_refusal(Capabilities::REMOTE_ONLY, &remote), "");

        // Chrome over https: both.
        assert!(Capabilities::ALL.can_deploy_to(&DeployTarget::WebSerial));
        assert!(Capabilities::ALL.can_deploy_to(&remote));

        // No secure context: the commit cannot be signed, so neither.
        let insecure = Capabilities {
            secure_context: false,
            ..Capabilities::ALL
        };
        assert!(!insecure.can_deploy_to(&DeployTarget::WebSerial));
        assert!(!insecure.can_deploy_to(&remote));
        assert_eq!(
            insecure.missing_for(&remote),
            ["a secure context (https or localhost)"]
        );
        let text = target_refusal(insecure, &remote);
        assert!(
            text.starts_with(
                "this page cannot deploy to a remote node yet: a secure context \
                 (https or localhost) is missing"
            ),
            "{text}"
        );
        assert!(text.contains("neither Web Serial nor JSPI"), "{text}");
        assert!(text.contains("crypto.subtle"), "{text}");
        assert!(!text.contains("error"), "not phrased as a failure: {text}");
        assert!(
            !text.contains("Chrome or Edge"),
            "the Web Serial message would send the operator to the wrong place: {text}"
        );

        // No WebSocket: only the remote target cares.
        let no_ws = Capabilities {
            web_socket: false,
            ..Capabilities::ALL
        };
        assert!(no_ws.can_deploy_to(&DeployTarget::WebSerial));
        assert!(!no_ws.can_deploy_to(&remote));
        assert_eq!(no_ws.missing_for(&remote), ["WebSockets"]);

        // An unconfigured endpoint is "missing" like an API is, and is
        // listed with it — two gaps read as two.
        let empty = DeployTarget::remote("", "");
        assert!(!Capabilities::ALL.can_deploy_to(&empty));
        assert_eq!(Capabilities::ALL.missing_for(&empty).len(), 1);
        let both = Capabilities {
            web_socket: false,
            ..Capabilities::ALL
        }
        .missing_for(&empty);
        assert_eq!(both.len(), 2, "{both:?}");
        assert!(target_refusal(Capabilities::ALL, &empty).contains("is missing"));

        // The Web Serial arm is M8's message, character for character.
        assert_eq!(
            target_refusal(Capabilities::NONE, &DeployTarget::WebSerial),
            unsupported_message(Capabilities::NONE)
        );
    }

    /// The target is data, with the accessors the UI and any evidence
    /// read it through — and both transport names are pinned side by
    /// side, because a name that drifts is a different line in a record.
    #[test]
    fn a_target_names_its_transport_and_where_it_goes() {
        let serial = DeployTarget::WebSerial;
        assert_eq!(serial, DeployTarget::default());
        assert_eq!(serial.transport(), "web-serial");
        assert_eq!(serial.base_url(), None);
        assert_eq!(serial.node(), None);
        assert!(!serial.is_remote());
        assert_eq!(serial.configuration_problem(), None);
        assert_eq!(serial.describe(), "web-serial · the board on this desk");

        let remote = DeployTarget::remote("https://wsgw.example.com", "00000000000000a1");
        assert_eq!(remote.transport(), "wsgw-mesh");
        assert_eq!(remote.base_url(), Some("https://wsgw.example.com"));
        assert_eq!(remote.node(), Some("00000000000000a1"));
        assert!(remote.is_remote());
        assert_eq!(remote.configuration_problem(), None);
        assert_eq!(
            remote.describe(),
            "wsgw-mesh · node 00000000000000a1 through https://wsgw.example.com"
        );

        // The address is judged before anything is spent on it, and the
        // endpoint's own problem is reported before the node's.
        let bad_url = DeployTarget::remote("http://wsgw.example.com", "nope");
        assert!(
            bad_url
                .configuration_problem()
                .is_some_and(|p| p.contains("only to localhost")),
            "{:?}",
            bad_url.configuration_problem()
        );
        let bad_node = DeployTarget::remote("https://wsgw.example.com", "nope");
        assert!(
            bad_node
                .configuration_problem()
                .is_some_and(|p| p.contains("not a node id")),
            "{:?}",
            bad_node.configuration_problem()
        );
    }

    /// Switching target keeps the fields, keeps the image (it is
    /// target-independent) and clears the previous attempt's result.
    #[test]
    fn selecting_a_target_keeps_the_fields_and_the_image() {
        let ctx = egui::Context::default();
        let mut state = DeployState::with(
            Box::new(FakeBackend::new(Capabilities::ALL)),
            Template::from_bytes("ok", fake_template()),
        );
        state.poll(&ctx);
        state.generate(CtrlParams::DEFAULT);
        let image = state.generated.as_ref().map(|g| g.image.clone());
        assert!(image.is_some());

        state.endpoint = "https://wsgw.example.com".to_owned();
        state.node = "00000000000000a1".to_owned();
        let edited = state.edited_remote();
        assert_eq!(edited.base_url(), Some("https://wsgw.example.com"));
        state.select_target(edited);
        assert!(state.target.is_remote());
        assert_eq!(
            state.generated.as_ref().map(|g| g.image.clone()),
            image,
            "the image is target-independent: the binding record is what differs"
        );

        // Back to Web Serial, and the typed fields survive.
        state.select_target(DeployTarget::WebSerial);
        assert_eq!(state.endpoint, "https://wsgw.example.com");
        assert_eq!(state.node, "00000000000000a1");
        assert_eq!(state.edited_remote().node(), Some("00000000000000a1"));
        // Whitespace is trimmed, since these come from text fields.
        state.endpoint = "  https://wsgw.example.com  ".to_owned();
        assert_eq!(
            state.edited_remote().base_url(),
            Some("https://wsgw.example.com")
        );
    }

    /// A remote deploy refuses without a sign-in, and the refusal reads
    /// as a sign-in to redo rather than as a node that is not answering
    /// (AL-WEB-16). An unusable address refuses before that.
    #[test]
    fn a_remote_deploy_without_a_session_refuses_as_a_sign_in() {
        let ctx = egui::Context::default();
        let backend = FakeBackend::new(Capabilities::ALL);
        let requests = backend.requests();
        let mut state = DeployState::with(
            Box::new(backend),
            Template::from_bytes("ok", fake_template()),
        );
        state.poll(&ctx);
        state.generate(CtrlParams::DEFAULT);
        state.select_target(DeployTarget::remote(
            "https://wsgw.example.com",
            "00000000000000a1",
        ));

        state.deploy();
        let refusal = state.refusal().expect("a refusal");
        assert!(refusal.needs_sign_in(), "{refusal:?}");
        assert!(
            refusal.text().contains("https://wsgw.example.com"),
            "the refusal names the endpoint: {}",
            refusal.text()
        );
        assert!(refusal.text().ends_with("sign in first"));
        assert!(
            requests.borrow().is_empty(),
            "nothing may be uploaded without a bearer"
        );
        assert!(!state.in_flight);

        // Signed in: the request goes, and carries the target.
        state.sign_in = SignIn::In;
        state.deploy();
        assert!(state.in_flight);
        assert_eq!(requests.borrow().len(), 1);
        assert_eq!(
            requests.borrow()[0].target,
            DeployTarget::remote("https://wsgw.example.com", "00000000000000a1")
        );

        // A mistyped node refuses before the sign-in question, and is
        // not a sign-in problem.
        state.select_target(DeployTarget::remote("https://wsgw.example.com", "nope"));
        state.deploy();
        let refusal = state.refusal().expect("a refusal");
        assert!(!refusal.needs_sign_in(), "{refusal:?}");
        assert!(refusal.text().contains("not a node id"));
        assert_eq!(requests.borrow().len(), 1, "and still one upload");
    }

    /// What the deployment names is a prefill: it lands in an empty field
    /// once, it never replaces what the operator typed, and it does not
    /// pick the target for them.
    #[test]
    fn a_deployments_settings_prefill_and_never_override() {
        let ctx = egui::Context::default();
        let named = SiteConfig::from_members(
            Some("https://wsgw.example.com"),
            Some("https://auth.example.com/realms/mesh"),
        );
        let state_with = |site: Site| {
            DeployState::with(
                Box::new(FakeBackend::new(Capabilities::ALL)),
                Template::from_bytes("ok", fake_template()),
            )
            .with_site(site)
        };

        let mut state = state_with(Site::fixed(named.clone()));
        assert!(state.endpoint.is_empty() && state.issuer.is_empty());
        state.poll(&ctx);
        assert_eq!(state.endpoint, "https://wsgw.example.com");
        assert_eq!(state.issuer, "https://auth.example.com/realms/mesh");
        assert!(state.site_problems.is_empty());
        assert!(
            !state.target.is_remote(),
            "a deployment having an endpoint does not choose the target"
        );
        assert_eq!(
            state.edited_remote().base_url(),
            Some("https://wsgw.example.com"),
            "the prefilled endpoint is the one the remote target would use"
        );

        // Cleared by the operator, it stays cleared: applied once.
        state.endpoint.clear();
        state.poll(&ctx);
        assert!(state.endpoint.is_empty());

        // Typed before the settings arrived, it is kept.
        let mut state = state_with(Site::fixed(named));
        state.issuer = "https://idp.example.com/realms/mw".to_owned();
        state.poll(&ctx);
        assert_eq!(state.issuer, "https://idp.example.com/realms/mw");
        assert_eq!(state.endpoint, "https://wsgw.example.com");

        // A deployment that names nothing changes nothing.
        let mut state = state_with(Site::unconfigured());
        state.poll(&ctx);
        assert!(state.endpoint.is_empty() && state.issuer.is_empty());
        assert!(state.site_problems.is_empty());
    }

    /// An address the page would refuse to post a token to is not put in
    /// the field on the deployment's say-so; it is reported, by member.
    #[test]
    fn a_deployments_unusable_address_is_reported_not_prefilled() {
        let ctx = egui::Context::default();
        let mut state = DeployState::with(
            Box::new(FakeBackend::new(Capabilities::ALL)),
            Template::from_bytes("ok", fake_template()),
        )
        .with_site(Site::fixed(SiteConfig::from_members(
            Some("http://wsgw.example.com"),
            Some("https://auth.example.com/realms/mesh"),
        )));
        state.poll(&ctx);

        assert!(state.endpoint.is_empty(), "plain http is not prefilled");
        assert_eq!(state.issuer, "https://auth.example.com/realms/mesh");
        let [problem] = state.site_problems.as_slice() else {
            panic!(
                "exactly the endpoint is reported: {:?}",
                state.site_problems
            );
        };
        assert!(problem.starts_with("config.json endpoint: "), "{problem}");
        assert!(problem.contains("http://wsgw.example.com"), "{problem}");
    }

    /// The sign-in is asked for through the backend, and an issuer that
    /// is not an https URL is refused here rather than a round trip
    /// later. The desktop backend refuses with `mwctl` instead.
    #[test]
    fn a_sign_in_goes_through_the_backend_and_a_bad_issuer_does_not() {
        let ctx = egui::Context::default();
        let backend = FakeBackend::scripted(
            Capabilities::ALL,
            vec![DeployEvent::SignedIn(SignIn::Prompt {
                user_code: "WDJB-MJHT".to_owned(),
                verification_uri: "https://idp.example.com/device".to_owned(),
            })],
        );
        let issuers = backend.sign_ins();
        let mut state = DeployState::with(
            Box::new(backend),
            Template::from_bytes("ok", fake_template()),
        );

        // An empty issuer never reaches the backend.
        state.begin_sign_in();
        assert!(issuers.borrow().is_empty());
        let SignIn::Failed(text) = &state.sign_in else {
            panic!("an empty issuer must refuse: {:?}", state.sign_in);
        };
        assert!(text.contains("empty"), "{text}");

        // Nor does a plain-http one: that is where a bearer is posted.
        state.issuer = "http://idp.example.com".to_owned();
        state.begin_sign_in();
        assert!(issuers.borrow().is_empty());
        assert!(matches!(state.sign_in, SignIn::Failed(_)));

        state.issuer = "  https://idp.example.com/realms/mw  ".to_owned();
        state.begin_sign_in();
        assert_eq!(state.sign_in, SignIn::Starting, "no prompt until one comes");
        assert_eq!(
            issuers.borrow().as_slice(),
            ["https://idp.example.com/realms/mw"],
            "trimmed, and exactly once"
        );
        state.poll(&ctx);
        assert_eq!(
            state.sign_in,
            SignIn::Prompt {
                user_code: "WDJB-MJHT".to_owned(),
                verification_uri: "https://idp.example.com/device".to_owned(),
            }
        );
        assert!(!state.sign_in.is_in(), "a prompt is not a token");

        // The desktop backend says where signing in actually happens.
        let mut native = DeployState::with(
            default_backend(),
            Template::from_bytes("ok", fake_template()),
        );
        native.issuer = "https://idp.example.com".to_owned();
        native.begin_sign_in();
        native.poll(&ctx);
        let SignIn::Failed(text) = &native.sign_in else {
            panic!("the desktop build must refuse: {:?}", native.sign_in);
        };
        assert!(text.contains("mwctl"), "{text}");
        assert!(!text.contains("C7"), "no rung may be named: {text}");
    }

    /// A sign-in in flight has to pump the frame loop, because its
    /// outcome arrives from a JavaScript promise and eframe's web runner
    /// runs the loop only when a repaint was asked for. Without this the
    /// pane sits on "asking the provider for a device code" — and after
    /// the operator approves at the provider, on "enter the code" with
    /// the token already in hand and `Sign and upload` still hidden —
    /// until some unrelated input event happens to request a frame.
    ///
    /// Both non-terminal states are checked, because `Prompt` is the one
    /// with no spinner on screen to request frames by accident, and it is
    /// the one that waits for minutes rather than for a round trip.
    #[test]
    fn a_sign_in_in_flight_keeps_the_frame_loop_running() {
        let prompt = SignIn::Prompt {
            user_code: "WDJB-MJHT".to_owned(),
            verification_uri: "https://idp.example.com/device".to_owned(),
        };
        for state in [&SignIn::Starting, &prompt] {
            assert!(state.is_waiting(), "{state:?}");
        }
        for state in [SignIn::Out, SignIn::In, SignIn::Failed("no".to_owned())] {
            assert!(!state.is_waiting(), "{state:?}");
        }

        let mut state = DeployState::with(
            Box::new(FakeBackend::scripted(Capabilities::ALL, Vec::new())),
            Template::from_bytes("ok", fake_template()),
        );
        assert!(
            !state.needs_frames(),
            "an idle pane must not hold the loop awake"
        );
        for sign_in in [SignIn::Starting, prompt] {
            state.sign_in = sign_in.clone();
            assert!(
                state.needs_frames(),
                "a {sign_in:?} sign-in must keep the loop running"
            );
        }
        // A settled sign-in has nothing to wait for; a deploy still does.
        state.sign_in = SignIn::In;
        assert!(!state.needs_frames());
        state.in_flight = true;
        assert!(state.needs_frames(), "the deploy's own reason is unchanged");
    }

    #[test]
    fn hex_is_lower_case_and_two_digits_per_byte() {
        assert_eq!(hex(&[0x00, 0x0f, 0xa0, 0xff]), "000fa0ff");
        assert_eq!(hex(&[]), "");
        assert_eq!(hex(&image_sha256(b"abc")).len(), 64);
    }

    #[test]
    fn a_template_from_bytes_locates_its_parameter_block() {
        let ctx = egui::Context::default();
        let mut template = Template::from_bytes("test bytes", fake_template());
        assert!(matches!(template.state(), TemplateState::Loading));
        template.poll(&ctx);
        let loaded = template.loaded().expect("the fake template must locate");
        assert_eq!(loaded.offset, 64);
        assert_eq!(loaded.origin, "test bytes");
        assert_eq!(loaded.sha256, image_sha256(&fake_template()));
        // Polling again is a no-op, not a reload.
        template.poll(&ctx);
        assert_eq!(template.loaded().map(|t| t.offset), Some(64));
    }

    #[test]
    fn a_template_without_the_block_is_refused_in_the_errors_own_words() {
        let ctx = egui::Context::default();
        let mut template = Template::from_bytes("garbage", vec![0u8; 300]);
        template.poll(&ctx);
        assert!(template.loaded().is_none());
        let TemplateState::Failed(text) = template.state() else {
            panic!(
                "bytes with no parameter block must fail: {:?}",
                template.state()
            );
        };
        assert!(text.starts_with("garbage: "), "{text}");
        assert!(
            text.contains(&ImageError::BlockMissing.to_string()),
            "{text}"
        );
    }

    #[test]
    fn an_ambiguous_template_is_refused_too() {
        let ctx = egui::Context::default();
        let mut doubled = fake_template();
        doubled.extend_from_slice(&param_block(&TEMPLATE_PARAMS));
        let mut template = Template::from_bytes("doubled", doubled);
        template.poll(&ctx);
        let TemplateState::Failed(text) = template.state() else {
            panic!("an ambiguous template must fail");
        };
        assert!(
            text.contains(&ImageError::BlockAmbiguous { found: 2 }.to_string()),
            "{text}"
        );
    }

    /// Natively, the production template comes from
    /// `$ALUDA_PAYLOAD_TEMPLATE`. The test asserts the right thing in
    /// either environment rather than depending on one: unset must refuse
    /// with instructions, set must load the file it names.
    #[test]
    fn the_native_production_template_reports_a_missing_path() {
        let ctx = egui::Context::default();
        let mut template = Template::new(TemplateSource::Production);
        template.poll(&ctx);
        let set = std::env::var_os(TEMPLATE_ENV).filter(|p| !p.is_empty());
        match (set, template.state()) {
            // The usual run: a refusal naming the variable and saying how
            // to produce a template.
            (None, TemplateState::Failed(text)) => {
                assert!(text.contains(TEMPLATE_ENV), "{text}");
                assert!(text.contains("aluda build --template"), "{text}");
            }
            // Exported (some runs do): the real template loads, and the
            // provenance line names the path it came from.
            (Some(path), TemplateState::Ready(loaded)) => {
                assert_eq!(
                    loaded.origin,
                    format!("{TEMPLATE_ENV}={}", path.to_string_lossy())
                );
                assert_eq!(loaded.sha256, image_sha256(&loaded.bytes));
                assert!(loaded.offset + PARAM_BLOCK_LEN <= loaded.bytes.len());
            }
            // Exported, but not a template (or unreadable): refused, and
            // the message names the file so it can be fixed.
            (Some(path), TemplateState::Failed(text)) => {
                assert!(text.contains(&*path.to_string_lossy()), "{text}");
                // And only because it is not a template: a locatable one
                // at that path must have reached `Ready` above, which is
                // what makes this test's pass meaningful when the
                // variable points at a real image.
                let bytes = std::fs::read(&path).unwrap_or_default();
                assert!(
                    aluda_payload_image::locate(&bytes).is_err(),
                    "a locatable template must load, not fail: {text}"
                );
            }
            (_, state) => panic!("the native load is synchronous: {state:?}"),
        }
    }

    #[test]
    fn generated_payload_is_the_patch_plus_the_binding() {
        let template = fake_template();
        let params = CtrlParams::DEFAULT;
        let generated = Generated::produce(&template, params).unwrap();
        assert_eq!(generated.image, patch(&template, &params).unwrap());
        assert_eq!(generated.sha256, image_sha256(&generated.image));
        assert_eq!(
            generated.binding,
            standard_binding(generated.sha256).unwrap()
        );
        assert_eq!(generated.image.len(), template.len());
        // The block really moved: the template's own values are gone.
        assert_ne!(
            &generated.image[64..64 + PARAM_BLOCK_LEN],
            &template[64..64 + PARAM_BLOCK_LEN]
        );
        let request = generated.request("a long enough passphrase", DeployTarget::WebSerial);
        assert_eq!(request.image, generated.image);
        assert_eq!(request.binding, generated.binding);
        assert_eq!(request.sha256, generated.sha256);
        assert_eq!(request.passphrase, "a long enough passphrase");
        assert_eq!(request.target, DeployTarget::WebSerial);
        // An empty passphrase is carried as such: middleware reads it as
        // "do not create a key", and refusing is the right answer.
        assert_eq!(
            generated.request("", DeployTarget::WebSerial).passphrase,
            ""
        );
        // The same bytes to a remote node are the same bytes: only the
        // target differs, because the image is target-independent (the
        // binding record is what differs between rungs).
        let remote = generated.request(
            "a long enough passphrase",
            DeployTarget::remote("https://wsgw.example.com", "00000000000000a1"),
        );
        assert_eq!(remote.image, request.image);
        assert_eq!(remote.sha256, request.sha256);
        assert_eq!(remote.binding, request.binding);
        assert_eq!(remote.target.transport(), "wsgw-mesh");
        assert_eq!(remote.target.node(), Some("00000000000000a1"));
    }

    #[test]
    fn producing_from_bytes_that_are_not_a_template_refuses() {
        assert_eq!(
            Generated::produce(&[0u8; 100], CtrlParams::DEFAULT),
            Err(ImageError::BlockMissing)
        );
    }

    #[test]
    fn generate_without_a_template_reports_instead_of_panicking() {
        let ctx = egui::Context::default();
        let mut state = DeployState::with(
            Box::new(FakeBackend::new(Capabilities::ALL)),
            Template::from_bytes("garbage", vec![7u8; 80]),
        );
        state.poll(&ctx);
        state.generate(CtrlParams::DEFAULT);
        assert!(state.generated.is_none());
        assert_eq!(
            state.gen_error.as_deref(),
            Some("no payload template is loaded")
        );
    }

    #[test]
    fn regenerating_after_the_template_goes_bad_clears_the_payload() {
        let ctx = egui::Context::default();
        let mut state = DeployState::with(
            Box::new(FakeBackend::new(Capabilities::ALL)),
            Template::from_bytes("ok", fake_template()),
        );
        state.poll(&ctx);
        state.generate(CtrlParams::DEFAULT);
        assert!(state.generated.is_some());
        assert!(state.gen_error.is_none());

        // Regenerating after the template went bad clears the payload
        // rather than leaving the previous image on screen.
        state.template = Template::from_bytes("bad", vec![1u8; 90]);
        state.poll(&ctx);
        state.generate(CtrlParams::DEFAULT);
        assert!(state.generated.is_none());
        assert_eq!(
            state.gen_error.as_deref(),
            Some("no payload template is loaded")
        );
    }

    #[test]
    fn deploy_without_a_payload_refuses() {
        let mut state = DeployState::with(
            Box::new(FakeBackend::new(Capabilities::ALL)),
            Template::from_bytes("ok", fake_template()),
        );
        state.deploy();
        assert_eq!(
            state.result,
            Some(Err(
                "nothing to deploy: generate the payload first".to_owned()
            ))
        );
    }

    #[test]
    fn events_drain_into_progress_notes_and_an_outcome() {
        let ctx = egui::Context::default();
        let outcome = DeployOutcome {
            version: Some(7),
            fingerprint: Some("0123456789abcdef".to_owned()),
            node_id: Some("00000000000000a1".to_owned()),
        };
        let backend = FakeBackend::scripted(
            Capabilities::ALL,
            vec![
                DeployEvent::Note("opening the port".to_owned()),
                DeployEvent::Progress {
                    done: 32,
                    total: 96,
                },
                DeployEvent::Progress {
                    done: 96,
                    total: 96,
                },
                DeployEvent::Done(outcome.clone()),
            ],
        );
        let mut state = DeployState::with(
            Box::new(backend),
            Template::from_bytes("ok", fake_template()),
        );
        state.poll(&ctx);

        // Nothing is delivered before a deploy starts.
        assert_eq!(state.progress, None);
        assert!(state.notes.is_empty());

        state.generate(CtrlParams::DEFAULT);
        state.deploy();
        assert!(state.in_flight);
        state.poll(&ctx);
        assert!(!state.in_flight);
        assert_eq!(state.progress, Some((96, 96)));
        assert_eq!(state.notes, vec!["opening the port".to_owned()]);
        assert_eq!(state.result, Some(Ok(outcome)));
    }

    #[test]
    fn a_failure_event_ends_the_deploy_with_its_text() {
        let ctx = egui::Context::default();
        let backend = FakeBackend::scripted(
            Capabilities::ALL,
            vec![
                DeployEvent::Progress {
                    done: 16,
                    total: 96,
                },
                DeployEvent::Failed("upload failed at step 3 (sys/payload/chunk)".to_owned()),
            ],
        );
        let mut state = DeployState::with(
            Box::new(backend),
            Template::from_bytes("ok", fake_template()),
        );
        state.poll(&ctx);
        state.generate(CtrlParams::DEFAULT);
        state.deploy();
        state.poll(&ctx);
        assert!(!state.in_flight);
        assert_eq!(
            state.result,
            Some(Err("upload failed at step 3 (sys/payload/chunk)".to_owned()))
        );
        // A second deploy clears the previous attempt's trail.
        state.deploy();
        assert_eq!(state.result, None);
        assert_eq!(state.progress, None);
        assert!(state.notes.is_empty());
    }

    /// The desktop build cannot deploy and says where deploying happens.
    #[test]
    fn the_native_backend_refuses_with_the_cli_instead() {
        let ctx = egui::Context::default();
        let mut state = DeployState::with(
            default_backend(),
            Template::from_bytes("ok", fake_template()),
        );
        assert_eq!(state.backend.capabilities(), Capabilities::NONE);
        state.poll(&ctx);
        state.generate(CtrlParams::DEFAULT);
        state.deploy();
        state.poll(&ctx);
        let Some(Err(text)) = &state.result else {
            panic!("the desktop backend must refuse: {:?}", state.result);
        };
        assert!(text.contains("aluda deploy"), "{text}");
        assert!(text.contains("Web Serial"), "{text}");
    }

    #[test]
    fn resolved_params_follow_the_model_and_the_scenario() {
        let mut state = AppState::default();
        // The reference model declares the §2.4 base set.
        assert_eq!(resolved_params(&state), CtrlParams::DEFAULT);

        // tc3_weak_motors overrides controller.wmax = 4.
        state.deploy.scenario = Some("tc3_weak_motors".to_owned());
        assert_eq!(
            resolved_params(&state),
            CtrlParams {
                wmax: 4.0,
                ..CtrlParams::DEFAULT
            }
        );
        // tc4_low_turn_gain overrides controller.kw = 1.
        state.deploy.scenario = Some("tc4_low_turn_gain".to_owned());
        assert_eq!(
            resolved_params(&state),
            CtrlParams {
                kw: 1.0,
                ..CtrlParams::DEFAULT
            }
        );
        // A scenario the model does not have resolves to the model's own
        // parameters rather than guessing.
        state.deploy.scenario = Some("no_such_scenario".to_owned());
        assert!(selected_scenario(&state).is_none());
        assert_eq!(resolved_params(&state), CtrlParams::DEFAULT);

        // Editing the model moves the numbers (the IR overlay).
        state.deploy.scenario = None;
        state.source = state
            .source
            .replace("name = \"kv\", value = 0.8", "name = \"kv\", value = 0.25");
        state.reparse();
        assert_eq!(
            resolved_params(&state),
            CtrlParams {
                kv: 0.25,
                ..CtrlParams::DEFAULT
            }
        );

        // A model that does not lower at all still resolves to the
        // reference base set, so the pane always shows something runnable.
        let broken = AppState::with_source("not toml at all".to_owned());
        assert!(broken.ir.is_none());
        assert_eq!(resolved_params(&broken), CtrlParams::DEFAULT);
    }
}
