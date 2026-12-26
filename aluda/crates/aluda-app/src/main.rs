//! Thin entry point for the aluda editor; everything real lives in the
//! `aluda_app` library crate (so the UI tests can drive it).

use aluda_app::AludaApp;

/// Native: starts on the Project Hub (`AludaApp::start_with_storage`); an
/// optional CLI argument opens that model file straight into the Workspace.
#[cfg(not(target_arch = "wasm32"))]
fn main() -> eframe::Result {
    let initial_file =
        std::env::args()
            .nth(1)
            .and_then(|path| match std::fs::read_to_string(&path) {
                Ok(source) => Some((path, source)),
                Err(e) => {
                    eprintln!("aluda: cannot read `{path}`: {e}; opening Project Hub");
                    None
                }
            });
    eframe::run_native(
        "aluda",
        eframe::NativeOptions::default(),
        Box::new(move |cc| {
            let app = match initial_file {
                Some((path, source)) => AludaApp::open_initial_file(source, path, cc.storage),
                None => AludaApp::start_with_storage(cc.storage),
            };
            Ok(Box::new(app))
        }),
    )
}

/// wasm32: attach to the `aluda_canvas` element created by `index.html` and
/// start on the Project Hub.
#[cfg(target_arch = "wasm32")]
#[allow(clippy::expect_used)] // Startup-only: a missing canvas is unrecoverable.
fn main() {
    use eframe::wasm_bindgen::JsCast as _;

    let web_options = eframe::WebOptions::default();
    wasm_bindgen_futures::spawn_local(async move {
        let document = web_sys::window()
            .and_then(|w| w.document())
            .expect("no document");
        let canvas = document
            .get_element_by_id("aluda_canvas")
            .expect("index.html must have a canvas with id aluda_canvas")
            .dyn_into::<web_sys::HtmlCanvasElement>()
            .expect("aluda_canvas is not a canvas element");
        eframe::WebRunner::new()
            .start(
                canvas,
                web_options,
                Box::new(|cc| Ok(Box::new(AludaApp::start_with_storage(cc.storage)))),
            )
            .await
            .expect("failed to start eframe web runner");
    });
}
