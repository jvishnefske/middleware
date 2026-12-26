//! What the deployment serving this page says about itself.
//!
//! The page is the same bytes wherever it is hosted: no address is built
//! into it. A deployment that has a mesh endpoint and an identity provider
//! names them in `config.json`, served beside the page, and the Deploy
//! pane's two address fields start out holding them instead of empty.
//! That is the whole of it: the values are a prefill, checked with the
//! same rule a typed address is ([`crate::remote::endpoint_problem`]),
//! and an operator who types something else is never overridden.
//!
//! ```json
//! { "endpoint": "https://wsgw.example.com",
//!   "issuer": "https://auth.example.com/realms/mesh" }
//! ```
//!
//! Both members are optional, and so is the file: a page hosted with no
//! `config.json` at all (or the empty `{}` the build ships) behaves as it
//! always has. The container image writes the file at start from its
//! environment and derives the page's `connect-src` from the same two
//! values, so what the page is prefilled with and what the browser will
//! let it connect to cannot disagree (`nix/image.nix`).
//!
//! Loading is a polled state machine for the reason the template's is
//! ([`crate::deploy::Template`]): on wasm32 it is a `fetch`, which the
//! frame loop cannot await.

use eframe::egui;

/// Page-relative URL of the deployment's settings on wasm32.
pub const PAGE_CONFIG_URL: &str = "config.json";

/// The addresses a deployment may name. Either may be absent.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SiteConfig {
    /// The mesh endpoint's base URL (`mw-wsgw`), for the remote target.
    pub endpoint: Option<String>,
    /// The OIDC issuer the page signs in to for that endpoint.
    pub issuer: Option<String>,
}

impl SiteConfig {
    /// A configuration from the two members as they were written.
    ///
    /// Surrounding whitespace is dropped and a blank member is an absent
    /// one, so `"issuer": ""` — what an unset variable renders as — means
    /// "not configured" rather than an empty address to complain about.
    #[must_use]
    pub fn from_members(endpoint: Option<&str>, issuer: Option<&str>) -> Self {
        let clean = |member: Option<&str>| {
            member
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
        };
        Self {
            endpoint: clean(endpoint),
            issuer: clean(issuer),
        }
    }

    /// Whether the deployment names nothing at all.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.endpoint.is_none() && self.issuer.is_none()
    }
}

/// Where the deployment's settings come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SiteSource {
    /// This target's production source: `config.json` fetched relative to
    /// the page on wasm32. The desktop build has no page and no
    /// deployment, so there it is an empty configuration.
    Page,
    /// An outcome supplied directly (tests).
    Fixed(Result<SiteConfig, String>),
}

/// How far loading has got.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SiteState {
    /// Not loaded yet (or in flight, on wasm32).
    Loading,
    /// Loaded; possibly naming nothing.
    Ready(SiteConfig),
    /// A `config.json` exists and could not be used, with the reason as
    /// the operator should see it.
    Failed(String),
}

/// The deployment's settings, loaded once and then held.
pub struct Site {
    source: SiteSource,
    state: SiteState,
    /// wasm32 only: where the spawned fetch leaves its result.
    #[cfg(target_arch = "wasm32")]
    pending: Option<std::rc::Rc<std::cell::RefCell<Option<Result<SiteConfig, String>>>>>,
}

impl Site {
    /// Settings to be loaded from `source`.
    #[must_use]
    pub fn new(source: SiteSource) -> Self {
        Self {
            source,
            state: SiteState::Loading,
            #[cfg(target_arch = "wasm32")]
            pending: None,
        }
    }

    /// A deployment that names nothing (the tests' default, and what a
    /// state built without a page gets).
    #[must_use]
    pub fn unconfigured() -> Self {
        Self::new(SiteSource::Fixed(Ok(SiteConfig::default())))
    }

    /// A deployment whose settings are already in hand (tests).
    #[must_use]
    pub fn fixed(config: SiteConfig) -> Self {
        Self::new(SiteSource::Fixed(Ok(config)))
    }

    /// How far loading has got.
    #[must_use]
    pub fn state(&self) -> &SiteState {
        &self.state
    }

    /// Advance loading by whatever can be done this frame.
    ///
    /// Returns the configuration **once**, on the poll that finishes
    /// loading it, so the caller applies it once: a prefill that was
    /// reapplied every frame would put back an address the operator had
    /// just cleared.
    pub fn poll(&mut self, ctx: &egui::Context) -> Option<SiteConfig> {
        if !matches!(self.state, SiteState::Loading) {
            return None;
        }
        let outcome = match &self.source {
            SiteSource::Fixed(outcome) => outcome.clone(),
            SiteSource::Page => self.poll_page(ctx)?,
        };
        match outcome {
            Ok(config) => {
                self.state = SiteState::Ready(config.clone());
                Some(config)
            }
            Err(text) => {
                self.state = SiteState::Failed(text);
                None
            }
        }
    }

    /// Native production source: there is no page, so nothing is named.
    #[cfg(not(target_arch = "wasm32"))]
    fn poll_page(&mut self, _ctx: &egui::Context) -> Option<Result<SiteConfig, String>> {
        Some(Ok(SiteConfig::default()))
    }

    /// wasm32 production source: fetched next to the page.
    #[cfg(target_arch = "wasm32")]
    fn poll_page(&mut self, ctx: &egui::Context) -> Option<Result<SiteConfig, String>> {
        let Some(slot) = self.pending.clone() else {
            // First poll: start the fetch and keep repainting until it
            // lands (the frame loop cannot await it).
            let slot = std::rc::Rc::new(std::cell::RefCell::new(None));
            self.pending = Some(slot.clone());
            let ctx = ctx.clone();
            wasm_bindgen_futures::spawn_local(async move {
                let got = web::fetch_config(PAGE_CONFIG_URL).await;
                *slot.borrow_mut() = Some(got);
                ctx.request_repaint();
            });
            return None;
        };
        let got = slot.borrow_mut().take();
        if got.is_none() {
            ctx.request_repaint();
        }
        got
    }
}

/// The browser half: fetch the file and read its two members.
///
/// The JSON is parsed by the browser (`Response.json()`), as the deploy
/// events are, rather than by a parser linked into the page for two
/// strings.
#[cfg(target_arch = "wasm32")]
mod web {
    use wasm_bindgen::{JsCast as _, JsValue};

    use super::SiteConfig;

    /// A JavaScript error as text.
    fn js_text(e: &JsValue) -> String {
        e.as_string()
            .or_else(|| {
                js_sys::Reflect::get(e, &JsValue::from_str("message"))
                    .ok()
                    .and_then(|m| m.as_string())
            })
            .unwrap_or_else(|| format!("{e:?}"))
    }

    /// The string member `name` of `value`, if it has one.
    fn member(value: &JsValue, name: &str) -> Option<String> {
        js_sys::Reflect::get(value, &JsValue::from_str(name))
            .ok()
            .and_then(|v| v.as_string())
    }

    /// Fetch `url` relative to the page and read it as a [`SiteConfig`].
    ///
    /// A 404 is a deployment that names nothing, not a failure: the page
    /// may be hosted as plain files with no `config.json` beside it.
    pub(super) async fn fetch_config(url: &str) -> Result<SiteConfig, String> {
        let window = web_sys::window().ok_or_else(|| "no window".to_owned())?;
        let response = wasm_bindgen_futures::JsFuture::from(window.fetch_with_str(url))
            .await
            .map_err(|e| js_text(&e))?
            .dyn_into::<web_sys::Response>()
            .map_err(|_| "fetch did not return a Response".to_owned())?;
        if response.status() == 404 {
            return Ok(SiteConfig::default());
        }
        if !response.ok() {
            return Err(format!(
                "HTTP {} {}",
                response.status(),
                response.status_text()
            ));
        }
        let value = wasm_bindgen_futures::JsFuture::from(response.json().map_err(|e| js_text(&e))?)
            .await
            .map_err(|e| format!("not JSON: {}", js_text(&e)))?;
        if !value.is_object() {
            return Err("not a JSON object".to_owned());
        }
        Ok(SiteConfig::from_members(
            member(&value, "endpoint").as_deref(),
            member(&value, "issuer").as_deref(),
        ))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    /// A blank member is an absent one, and whitespace is not part of an
    /// address: what an unset variable renders as must read as "not
    /// configured".
    #[test]
    fn blank_members_are_absent() {
        let config = SiteConfig::from_members(Some("  https://wsgw.example.com "), Some("   "));
        assert_eq!(config.endpoint.as_deref(), Some("https://wsgw.example.com"));
        assert_eq!(config.issuer, None);
        assert!(!config.is_empty());

        assert!(SiteConfig::from_members(None, Some("")).is_empty());
        assert!(SiteConfig::default().is_empty());
    }

    /// The configuration is handed over exactly once, on the poll that
    /// loads it, and held afterwards.
    #[test]
    fn a_loaded_configuration_is_delivered_once() {
        let ctx = egui::Context::default();
        let config = SiteConfig::from_members(None, Some("https://auth.example.com/realms/mesh"));
        let mut site = Site::fixed(config.clone());
        assert_eq!(site.state(), &SiteState::Loading);

        assert_eq!(site.poll(&ctx), Some(config.clone()));
        assert_eq!(site.state(), &SiteState::Ready(config));
        assert_eq!(site.poll(&ctx), None, "a second poll must not redeliver");
    }

    /// A `config.json` that could not be read is held as the reason, and
    /// delivers nothing to apply.
    #[test]
    fn an_unusable_configuration_is_held_as_its_reason() {
        let ctx = egui::Context::default();
        let mut site = Site::new(SiteSource::Fixed(Err("not JSON: unexpected token".into())));
        assert_eq!(site.poll(&ctx), None);
        assert_eq!(
            site.state(),
            &SiteState::Failed("not JSON: unexpected token".into())
        );
        assert_eq!(site.poll(&ctx), None);
    }

    /// The desktop build has no page to be configured by: its production
    /// source names nothing, and `unconfigured` is the same thing.
    #[test]
    fn the_desktop_build_names_nothing() {
        let ctx = egui::Context::default();
        let mut site = Site::new(SiteSource::Page);
        assert_eq!(site.poll(&ctx), Some(SiteConfig::default()));
        assert_eq!(site.state(), &SiteState::Ready(SiteConfig::default()));

        let mut site = Site::unconfigured();
        assert_eq!(site.poll(&ctx), Some(SiteConfig::default()));
    }
}
