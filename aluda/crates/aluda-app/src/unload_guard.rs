//! Browser `beforeunload` guard registered strictly while a model has unsaved
//! changes.
//!
//! Native targets intercept window close via `ViewportCommand::CancelClose`
//! inside [`crate::AludaApp`], so this guard is a zero-cost no-op outside
//! `wasm32`.

/// Synchronizes the browser's `beforeunload` warning with [`crate::state::AppState::is_dirty`].
#[derive(Default)]
pub struct UnloadGuard {
    #[cfg(target_arch = "wasm32")]
    listener: Option<wasm_bindgen::closure::Closure<dyn FnMut(web_sys::BeforeUnloadEvent)>>,
}

impl UnloadGuard {
    /// Create an inactive guard (no listener registered).
    pub fn new() -> Self {
        Self::default()
    }

    /// Ensure the `beforeunload` listener is registered iff `dirty` is `true`.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn sync(&mut self, _dirty: bool) {}

    /// Ensure the `beforeunload` listener is registered iff `dirty` is `true`.
    #[cfg(target_arch = "wasm32")]
    pub fn sync(&mut self, dirty: bool) {
        use wasm_bindgen::JsCast as _;
        use wasm_bindgen::closure::Closure;

        if dirty && self.listener.is_none() {
            let Some(window) = web_sys::window() else {
                return;
            };
            let cb = Closure::<dyn FnMut(web_sys::BeforeUnloadEvent)>::new(
                |ev: web_sys::BeforeUnloadEvent| {
                    ev.prevent_default();
                    ev.set_return_value("");
                },
            );
            if window
                .add_event_listener_with_callback("beforeunload", cb.as_ref().unchecked_ref())
                .is_ok()
            {
                self.listener = Some(cb);
            }
        } else if !dirty
            && let Some(cb) = self.listener.take()
            && let Some(window) = web_sys::window()
        {
            let _ = window
                .remove_event_listener_with_callback("beforeunload", cb.as_ref().unchecked_ref());
        }
    }
}

#[cfg(target_arch = "wasm32")]
impl Drop for UnloadGuard {
    fn drop(&mut self) {
        self.sync(false);
    }
}
