//! Cross-platform file open/save/export behind a small [`FileIo`] seam.
//!
//! * Native Linux uses a pure-Rust XDG Desktop Portal D-Bus client (`zbus`
//!   against `org.freedesktop.portal.FileChooser`) so no GTK system libraries
//!   are required, falling back to `zenity`/`kdialog` if the session portal is
//!   unavailable. macOS and Windows use their built-in scriptable file
//!   dialogs. All interactive dialogs run on a background thread and report
//!   back over an `mpsc` channel so the UI never blocks.
//! * Web (`wasm32`) uses `web-sys`: a hidden `<input type="file">` with
//!   `FileReader` for Open, and a `Blob` + `<a download>` click for Save /
//!   Export.
//! * Tests inject [`MemoryFileIo`] for deterministic Save/Open round-trips.

use std::cell::RefCell;
use std::rc::Rc;

use eframe::egui;

/// File extensions accepted by the Open Project dialog.
///
/// The content format is always the existing TOML model schema; `.aluda` is
/// the product extension for the same content.
pub const OPEN_EXTENSIONS: &[&str] = &["aluda", "toml", "json"];

/// Default file extension used when saving a model.
pub const DEFAULT_SAVE_EXTENSION: &str = "aluda";

/// Distinguishes a normal Save / Save As from an Export copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveKind {
    /// Save or Save As: updates the saved snapshot and remembered file path.
    Save,
    /// Export: writes or downloads a copy without changing the current path.
    Export,
}

/// Asynchronous outcome of an open, save, or export request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileIoEvent {
    /// The user chose a file and its UTF-8 contents were read.
    Opened {
        /// Display file name (e.g. `"robot.aluda"`).
        name: String,
        /// Native filesystem path when available (`None` on web).
        path: Option<String>,
        /// Model source text read from the file.
        contents: String,
    },
    /// A file was written natively or downloaded in the browser.
    Saved {
        /// Display file name or path.
        name: String,
        /// Native filesystem path when available (`None` on web).
        path: Option<String>,
        /// Exact source text that was persisted.
        contents: String,
        /// Whether this was a Save or an Export.
        kind: SaveKind,
    },
    /// The user dismissed the dialog without choosing a file.
    Cancelled,
    /// The file operation failed with a human-readable explanation.
    Failed(String),
}

/// Platform seam for opening, saving, and exporting model files.
pub trait FileIo {
    /// Start an interactive "Open Project..." dialog.
    fn open(&mut self, ctx: &egui::Context);

    /// Save `contents` directly to `path` (when `kind == SaveKind::Save` and
    /// `path` is `Some`), or open a save/export dialog seeded with
    /// `suggested_name`.
    fn save(
        &mut self,
        path: Option<&str>,
        suggested_name: &str,
        contents: &str,
        kind: SaveKind,
        ctx: &egui::Context,
    );

    /// Drain all completed file I/O events since the last poll (non-blocking).
    fn poll(&mut self) -> Vec<FileIoEvent>;
}

/// Ensure `name` ends with one of [`OPEN_EXTENSIONS`], appending
/// `.` + [`DEFAULT_SAVE_EXTENSION`] when it does not.
pub fn ensure_default_extension(name: &str) -> String {
    let trimmed = name.trim();
    let base = if trimmed.is_empty() {
        "untitled"
    } else {
        trimmed
    };
    let lower = base.to_ascii_lowercase();
    if OPEN_EXTENSIONS
        .iter()
        .any(|ext| lower.ends_with(&format!(".{ext}")))
    {
        base.to_owned()
    } else {
        format!("{base}.{DEFAULT_SAVE_EXTENSION}")
    }
}

/// Extract a short display file name from a full path or filename.
pub fn file_display_name(path_or_name: &str) -> String {
    path_or_name
        .rsplit(['/', '\\'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(path_or_name)
        .to_owned()
}

/// Convert a `file:///...` URI (as returned by the XDG Desktop Portal) into a
/// filesystem path string by percent-decoding UTF-8 bytes.
pub fn file_uri_to_path(uri: &str) -> Option<String> {
    let rest = uri
        .strip_prefix("file://localhost")
        .or_else(|| uri.strip_prefix("file://"))?;
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).ok()
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Construct the production [`FileIo`] for the current target platform.
pub fn platform_file_io() -> Box<dyn FileIo> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        Box::new(native::NativeFileIo::new())
    }
    #[cfg(target_arch = "wasm32")]
    {
        Box::new(web::WebFileIo::new())
    }
}

/// In-memory [`FileIo`] fake for deterministic Save/Open tests.
///
/// Cloning shares the same backing state so tests can inspect written files
/// and stage files to open. If no explicit open event is queued, [`FileIo::open`]
/// opens the most recently saved file so a Save -> Open round-trip works out
/// of the box.
#[derive(Debug, Clone, Default)]
pub struct MemoryFileIo {
    inner: Rc<RefCell<MemoryFileIoInner>>,
}

#[derive(Debug, Default)]
struct MemoryFileIoInner {
    saved: Vec<(String, String)>,
    open_queue: Vec<FileIoEvent>,
    pending: Vec<FileIoEvent>,
    cancel_next_save: bool,
}

impl MemoryFileIo {
    /// Create an empty in-memory file I/O fake.
    pub fn new() -> Self {
        Self::default()
    }

    /// Stage a file that the next [`FileIo::open`] call will deliver.
    pub fn queue_open(&self, name: impl Into<String>, contents: impl Into<String>) {
        let name = name.into();
        self.inner
            .borrow_mut()
            .open_queue
            .push(FileIoEvent::Opened {
                path: Some(name.clone()),
                name,
                contents: contents.into(),
            });
    }

    /// Make the next [`FileIo::save`] call report [`FileIoEvent::Cancelled`].
    pub fn cancel_next_save(&self) {
        self.inner.borrow_mut().cancel_next_save = true;
    }

    /// All `(file_name, contents)` pairs saved so far, in order.
    pub fn saved_files(&self) -> Vec<(String, String)> {
        self.inner.borrow().saved.clone()
    }

    /// Most recently saved `(file_name, contents)`, if any.
    pub fn last_saved(&self) -> Option<(String, String)> {
        self.inner.borrow().saved.last().cloned()
    }
}

impl FileIo for MemoryFileIo {
    fn open(&mut self, ctx: &egui::Context) {
        let mut inner = self.inner.borrow_mut();
        let event = if !inner.open_queue.is_empty() {
            inner.open_queue.remove(0)
        } else if let Some((name, contents)) = inner.saved.last().cloned() {
            FileIoEvent::Opened {
                path: Some(name.clone()),
                name,
                contents,
            }
        } else {
            FileIoEvent::Cancelled
        };
        inner.pending.push(event);
        ctx.request_repaint();
    }

    fn save(
        &mut self,
        path: Option<&str>,
        suggested_name: &str,
        contents: &str,
        kind: SaveKind,
        ctx: &egui::Context,
    ) {
        let mut inner = self.inner.borrow_mut();
        if inner.cancel_next_save {
            inner.cancel_next_save = false;
            inner.pending.push(FileIoEvent::Cancelled);
            ctx.request_repaint();
            return;
        }
        let target = match (kind, path) {
            (SaveKind::Save, Some(p)) => p.to_owned(),
            _ => ensure_default_extension(suggested_name),
        };
        inner.saved.push((target.clone(), contents.to_owned()));
        inner.pending.push(FileIoEvent::Saved {
            name: file_display_name(&target),
            path: Some(target),
            contents: contents.to_owned(),
            kind,
        });
        ctx.request_repaint();
    }

    fn poll(&mut self) -> Vec<FileIoEvent> {
        std::mem::take(&mut self.inner.borrow_mut().pending)
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::path::PathBuf;
    use std::sync::mpsc;

    use super::{FileIo, FileIoEvent, SaveKind, egui, ensure_default_extension, file_display_name};

    /// Native file I/O using pure-Rust XDG Desktop Portal on Linux (with
    /// desktop-helper fallback) and built-in dialogs on macOS/Windows.
    pub struct NativeFileIo {
        tx: mpsc::Sender<FileIoEvent>,
        rx: mpsc::Receiver<FileIoEvent>,
    }

    impl NativeFileIo {
        pub fn new() -> Self {
            let (tx, rx) = mpsc::channel();
            Self { tx, rx }
        }
    }

    impl FileIo for NativeFileIo {
        fn open(&mut self, ctx: &egui::Context) {
            let tx = self.tx.clone();
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let event = match pick_open_file() {
                    Ok(Some(path)) => read_opened_file(path),
                    Ok(None) => FileIoEvent::Cancelled,
                    Err(err) => FileIoEvent::Failed(err),
                };
                let _ = tx.send(event);
                ctx.request_repaint();
            });
        }

        fn save(
            &mut self,
            path: Option<&str>,
            suggested_name: &str,
            contents: &str,
            kind: SaveKind,
            ctx: &egui::Context,
        ) {
            let contents_owned = contents.to_owned();
            if kind == SaveKind::Save
                && let Some(existing) = path
            {
                let event = write_saved_file(PathBuf::from(existing), contents_owned, kind);
                let _ = self.tx.send(event);
                ctx.request_repaint();
                return;
            }
            let suggested = ensure_default_extension(suggested_name);
            let tx = self.tx.clone();
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                let event = match pick_save_file(&suggested, kind) {
                    Ok(Some(chosen)) => write_saved_file(chosen, contents_owned, kind),
                    Ok(None) => FileIoEvent::Cancelled,
                    Err(err) => FileIoEvent::Failed(err),
                };
                let _ = tx.send(event);
                ctx.request_repaint();
            });
        }

        fn poll(&mut self) -> Vec<FileIoEvent> {
            let mut out = Vec::new();
            while let Ok(ev) = self.rx.try_recv() {
                out.push(ev);
            }
            out
        }
    }

    fn read_opened_file(path: PathBuf) -> FileIoEvent {
        let path_str = path.to_string_lossy().into_owned();
        match std::fs::read_to_string(&path) {
            Ok(contents) => FileIoEvent::Opened {
                name: file_display_name(&path_str),
                path: Some(path_str),
                contents,
            },
            Err(err) => FileIoEvent::Failed(format!("Could not read `{path_str}`: {err}")),
        }
    }

    fn write_saved_file(path: PathBuf, contents: String, kind: SaveKind) -> FileIoEvent {
        let path_str = path.to_string_lossy().into_owned();
        match std::fs::write(&path, &contents) {
            Ok(()) => FileIoEvent::Saved {
                name: file_display_name(&path_str),
                path: Some(path_str),
                contents,
                kind,
            },
            Err(err) => FileIoEvent::Failed(format!("Could not write `{path_str}`: {err}")),
        }
    }

    #[cfg(target_os = "linux")]
    fn pick_open_file() -> Result<Option<PathBuf>, String> {
        match linux_portal::open_file() {
            Ok(res) => Ok(res),
            Err(portal_err) => linux_cli_fallback::open_file()
                .map_err(|fb_err| format!("File dialog unavailable ({portal_err}; {fb_err})")),
        }
    }

    #[cfg(target_os = "linux")]
    fn pick_save_file(suggested: &str, kind: SaveKind) -> Result<Option<PathBuf>, String> {
        let title = match kind {
            SaveKind::Save => "Save Aluda Model",
            SaveKind::Export => "Export Aluda Model",
        };
        match linux_portal::save_file(title, suggested) {
            Ok(res) => Ok(res),
            Err(portal_err) => linux_cli_fallback::save_file(title, suggested)
                .map_err(|fb_err| format!("File dialog unavailable ({portal_err}; {fb_err})")),
        }
    }

    #[cfg(target_os = "linux")]
    mod linux_portal {
        use std::collections::HashMap;
        use std::path::PathBuf;
        use std::sync::atomic::{AtomicU64, Ordering};

        use zbus::blocking::{Connection, MessageIterator, Proxy};
        use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

        use crate::file_io::file_uri_to_path;

        static TOKEN_SEQ: AtomicU64 = AtomicU64::new(1);

        const PORTAL_DEST: &str = "org.freedesktop.portal.Desktop";
        const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
        const FILE_CHOOSER_IFACE: &str = "org.freedesktop.portal.FileChooser";
        const REQUEST_IFACE: &str = "org.freedesktop.portal.Request";

        fn next_token() -> String {
            let n = TOKEN_SEQ.fetch_add(1, Ordering::Relaxed);
            format!("aluda_file_dialog_{n}")
        }

        fn request_path_for(conn: &Connection, token: &str) -> Result<String, String> {
            let unique = conn
                .unique_name()
                .ok_or_else(|| "D-Bus session has no unique name".to_owned())?;
            let sender = unique.as_str().trim_start_matches(':').replace('.', "_");
            Ok(format!(
                "/org/freedesktop/portal/desktop/request/{sender}/{token}"
            ))
        }

        /// Build an `a(sa(us))` portal file-filter list for `.aluda`, `.toml`,
        /// and `.json` models.
        fn model_filters() -> Value<'static> {
            let patterns: Vec<(u32, &str)> = vec![(0, "*.aluda"), (0, "*.toml"), (0, "*.json")];
            let filters: Vec<(&str, Vec<(u32, &str)>)> = vec![("Aluda Models", patterns)];
            Value::from(filters)
        }

        pub fn open_file() -> Result<Option<PathBuf>, String> {
            let token = next_token();
            let mut opts: HashMap<&str, Value<'_>> = HashMap::new();
            opts.insert("handle_token", Value::from(token.as_str()));
            opts.insert("multiple", Value::from(false));
            opts.insert("filters", model_filters());
            call_portal("OpenFile", "Open Aluda Model", &token, opts)
        }

        pub fn save_file(title: &str, suggested: &str) -> Result<Option<PathBuf>, String> {
            let token = next_token();
            let mut opts: HashMap<&str, Value<'_>> = HashMap::new();
            opts.insert("handle_token", Value::from(token.as_str()));
            opts.insert("current_name", Value::from(suggested));
            opts.insert("filters", model_filters());
            call_portal("SaveFile", title, &token, opts)
        }

        fn call_portal(
            method: &str,
            title: &str,
            token: &str,
            opts: HashMap<&str, Value<'_>>,
        ) -> Result<Option<PathBuf>, String> {
            let conn = Connection::session()
                .map_err(|e| format!("D-Bus session connection failed: {e}"))?;
            let expected_path = request_path_for(&conn, token)?;

            // Subscribe to the Response signal BEFORE issuing the portal call
            // so a fast response cannot race ahead of our listener.
            let rule = zbus::MatchRule::builder()
                .msg_type(zbus::message::Type::Signal)
                .interface(REQUEST_IFACE)
                .map_err(|e| format!("invalid match interface: {e}"))?
                .member("Response")
                .map_err(|e| format!("invalid match member: {e}"))?
                .path(expected_path.as_str())
                .map_err(|e| format!("invalid match path: {e}"))?
                .build();
            let mut stream = MessageIterator::for_match_rule(rule, &conn, None)
                .map_err(|e| format!("portal signal subscription failed: {e}"))?;

            let proxy = Proxy::new(&conn, PORTAL_DEST, PORTAL_PATH, FILE_CHOOSER_IFACE)
                .map_err(|e| format!("portal proxy creation failed: {e}"))?;
            let _req_path: OwnedObjectPath = proxy
                .call(method, &("", title, opts))
                .map_err(|e| format!("portal {method} failed: {e}"))?;

            let msg = stream
                .next()
                .ok_or_else(|| "portal signal stream ended unexpectedly".to_owned())?
                .map_err(|e| format!("portal signal read failed: {e}"))?;
            let (code, results): (u32, HashMap<String, OwnedValue>) = msg
                .body()
                .deserialize()
                .map_err(|e| format!("portal response decode failed: {e}"))?;
            if code != 0 {
                return Ok(None);
            }
            let Some(uris_val) = results.get("uris") else {
                return Ok(None);
            };
            let uris: Vec<String> = uris_val
                .try_clone()
                .and_then(TryInto::try_into)
                .map_err(|e| format!("portal URIs decode failed: {e}"))?;
            let Some(first) = uris.first() else {
                return Ok(None);
            };
            let path =
                file_uri_to_path(first).ok_or_else(|| format!("unsupported file URI `{first}`"))?;
            Ok(Some(PathBuf::from(path)))
        }
    }

    #[cfg(target_os = "linux")]
    mod linux_cli_fallback {
        use std::path::PathBuf;
        use std::process::Command;

        pub fn open_file() -> Result<Option<PathBuf>, String> {
            run_dialog(
                "zenity",
                &[
                    "--file-selection",
                    "--title=Open Aluda Model",
                    "--file-filter=Aluda Models | *.aluda *.toml *.json",
                ],
            )
            .or_else(|_| {
                run_dialog(
                    "kdialog",
                    &["--getopenfilename", ".", "*.aluda *.toml *.json"],
                )
            })
        }

        pub fn save_file(title: &str, suggested: &str) -> Result<Option<PathBuf>, String> {
            let title_arg = format!("--title={title}");
            let name_arg = format!("--filename={suggested}");
            run_dialog(
                "zenity",
                &[
                    "--file-selection",
                    "--save",
                    "--confirm-overwrite",
                    &title_arg,
                    &name_arg,
                    "--file-filter=Aluda Models | *.aluda *.toml *.json",
                ],
            )
            .or_else(|_| {
                run_dialog(
                    "kdialog",
                    &["--getsavefilename", suggested, "*.aluda *.toml *.json"],
                )
            })
        }

        fn run_dialog(program: &str, args: &[&str]) -> Result<Option<PathBuf>, String> {
            let output = Command::new(program)
                .args(args)
                .output()
                .map_err(|e| format!("{program}: {e}"))?;
            if !output.status.success() {
                return Ok(None);
            }
            let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            if text.is_empty() {
                Ok(None)
            } else {
                Ok(Some(PathBuf::from(text)))
            }
        }
    }

    #[cfg(target_os = "macos")]
    fn pick_open_file() -> Result<Option<PathBuf>, String> {
        run_osascript(
            r#"POSIX path of (choose file with prompt "Open Aluda Model" of type {"aluda", "toml", "json"})"#,
        )
    }

    #[cfg(target_os = "macos")]
    fn pick_save_file(suggested: &str, kind: SaveKind) -> Result<Option<PathBuf>, String> {
        let prompt = match kind {
            SaveKind::Save => "Save Aluda Model",
            SaveKind::Export => "Export Aluda Model",
        };
        let safe_name = suggested.replace('"', "");
        run_osascript(&format!(
            r#"POSIX path of (choose file name with prompt "{prompt}" default name "{safe_name}")"#
        ))
    }

    #[cfg(target_os = "macos")]
    fn run_osascript(script: &str) -> Result<Option<PathBuf>, String> {
        let out = std::process::Command::new("osascript")
            .args(["-e", script])
            .output()
            .map_err(|e| format!("osascript failed: {e}"))?;
        if !out.status.success() {
            return Ok(None);
        }
        let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        Ok((!text.is_empty()).then(|| PathBuf::from(text)))
    }

    #[cfg(target_os = "windows")]
    fn pick_open_file() -> Result<Option<PathBuf>, String> {
        run_powershell(
            "Add-Type -AssemblyName System.Windows.Forms; \
             $d = New-Object System.Windows.Forms.OpenFileDialog; \
             $d.Filter = 'Aluda Models (*.aluda;*.toml;*.json)|*.aluda;*.toml;*.json'; \
             if ($d.ShowDialog() -eq 'OK') { Write-Output $d.FileName }",
        )
    }

    #[cfg(target_os = "windows")]
    fn pick_save_file(suggested: &str, _kind: SaveKind) -> Result<Option<PathBuf>, String> {
        let safe_name = suggested.replace('\'', "");
        run_powershell(&format!(
            "Add-Type -AssemblyName System.Windows.Forms; \
             $d = New-Object System.Windows.Forms.SaveFileDialog; \
             $d.FileName = '{safe_name}'; \
             $d.Filter = 'Aluda Models (*.aluda;*.toml;*.json)|*.aluda;*.toml;*.json'; \
             if ($d.ShowDialog() -eq 'OK') {{ Write-Output $d.FileName }}"
        ))
    }

    #[cfg(target_os = "windows")]
    fn run_powershell(script: &str) -> Result<Option<PathBuf>, String> {
        let out = std::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", script])
            .output()
            .map_err(|e| format!("powershell failed: {e}"))?;
        if !out.status.success() {
            return Ok(None);
        }
        let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        Ok((!text.is_empty()).then(|| PathBuf::from(text)))
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    fn pick_open_file() -> Result<Option<PathBuf>, String> {
        Err("File dialog is not supported on this platform".to_owned())
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    fn pick_save_file(_suggested: &str, _kind: SaveKind) -> Result<Option<PathBuf>, String> {
        Err("File dialog is not supported on this platform".to_owned())
    }
}

#[cfg(target_arch = "wasm32")]
mod web {
    use std::cell::RefCell;
    use std::rc::Rc;

    use wasm_bindgen::JsCast as _;
    use wasm_bindgen::prelude::Closure;

    use super::{FileIo, FileIoEvent, SaveKind, egui, ensure_default_extension};

    type DomClosure = Closure<dyn FnMut(web_sys::Event)>;
    type DomClosureList = Rc<RefCell<Vec<DomClosure>>>;

    /// Browser file I/O using a hidden `<input type="file">` for Open and a
    /// `Blob` + `<a download>` link for Save / Export.
    pub struct WebFileIo {
        events: Rc<RefCell<Vec<FileIoEvent>>>,
        // Retain active DOM closures until replaced so event callbacks stay live.
        active_closures: DomClosureList,
    }

    impl WebFileIo {
        pub fn new() -> Self {
            Self {
                events: Rc::new(RefCell::new(Vec::new())),
                active_closures: Rc::new(RefCell::new(Vec::new())),
            }
        }
    }

    impl FileIo for WebFileIo {
        fn open(&mut self, ctx: &egui::Context) {
            if let Err(msg) = trigger_browser_open(&self.events, &self.active_closures, ctx.clone())
            {
                self.events.borrow_mut().push(FileIoEvent::Failed(msg));
                ctx.request_repaint();
            }
        }

        fn save(
            &mut self,
            _path: Option<&str>,
            suggested_name: &str,
            contents: &str,
            kind: SaveKind,
            ctx: &egui::Context,
        ) {
            let filename = ensure_default_extension(suggested_name);
            let event = match trigger_browser_download(&filename, contents) {
                Ok(()) => FileIoEvent::Saved {
                    name: filename,
                    path: None,
                    contents: contents.to_owned(),
                    kind,
                },
                Err(msg) => FileIoEvent::Failed(msg),
            };
            self.events.borrow_mut().push(event);
            ctx.request_repaint();
        }

        fn poll(&mut self) -> Vec<FileIoEvent> {
            std::mem::take(&mut self.events.borrow_mut())
        }
    }

    fn trigger_browser_open(
        events: &Rc<RefCell<Vec<FileIoEvent>>>,
        closures: &DomClosureList,
        ctx: egui::Context,
    ) -> Result<(), String> {
        let document = web_sys::window()
            .and_then(|w| w.document())
            .ok_or_else(|| "Browser document unavailable".to_owned())?;
        let input = document
            .create_element("input")
            .map_err(|_| "Could not create file input".to_owned())?
            .dyn_into::<web_sys::HtmlInputElement>()
            .map_err(|_| "Element is not an HtmlInputElement".to_owned())?;
        input.set_type("file");
        input.set_accept(".aluda,.toml,.json");

        let events_cb = Rc::clone(events);
        let closures_cb = Rc::clone(closures);
        let input_cb = input.clone();
        let onchange = Closure::<dyn FnMut(web_sys::Event)>::new(move |_ev: web_sys::Event| {
            let Some(file) = input_cb.files().and_then(|list| list.get(0)) else {
                events_cb.borrow_mut().push(FileIoEvent::Cancelled);
                ctx.request_repaint();
                return;
            };
            read_browser_file(&file, &events_cb, &closures_cb, ctx.clone());
        });
        input
            .add_event_listener_with_callback("change", onchange.as_ref().unchecked_ref())
            .map_err(|_| "Could not attach file picker listener".to_owned())?;
        closures.borrow_mut().clear();
        closures.borrow_mut().push(onchange);
        input.click();
        Ok(())
    }

    fn read_browser_file(
        file: &web_sys::File,
        events: &Rc<RefCell<Vec<FileIoEvent>>>,
        closures: &DomClosureList,
        ctx: egui::Context,
    ) {
        let Ok(reader) = web_sys::FileReader::new() else {
            events.borrow_mut().push(FileIoEvent::Failed(
                "Browser FileReader unavailable".to_owned(),
            ));
            ctx.request_repaint();
            return;
        };
        let file_name = file.name();
        let reader_cb = reader.clone();
        let events_cb = Rc::clone(events);
        let ctx_cb = ctx.clone();
        let onload = Closure::<dyn FnMut(web_sys::Event)>::new(move |_ev: web_sys::Event| {
            let event = match reader_cb.result().ok().and_then(|v| v.as_string()) {
                Some(contents) => FileIoEvent::Opened {
                    name: file_name.clone(),
                    path: None,
                    contents,
                },
                None => FileIoEvent::Failed("Could not decode file as UTF-8 text".to_owned()),
            };
            events_cb.borrow_mut().push(event);
            ctx_cb.request_repaint();
        });
        let _ = reader.add_event_listener_with_callback("loadend", onload.as_ref().unchecked_ref());
        closures.borrow_mut().push(onload);
        if reader.read_as_text(file).is_err() {
            events.borrow_mut().push(FileIoEvent::Failed(
                "Could not read selected file".to_owned(),
            ));
            ctx.request_repaint();
        }
    }

    fn trigger_browser_download(filename: &str, contents: &str) -> Result<(), String> {
        let document = web_sys::window()
            .and_then(|w| w.document())
            .ok_or_else(|| "Browser document unavailable".to_owned())?;
        let parts = js_sys::Array::of1(&wasm_bindgen::JsValue::from_str(contents));
        let bag = web_sys::BlobPropertyBag::new();
        bag.set_type("text/plain;charset=utf-8");
        let blob = web_sys::Blob::new_with_str_sequence_and_options(&parts, &bag)
            .map_err(|_| "Could not create download Blob".to_owned())?;
        let url = web_sys::Url::create_object_url_with_blob(&blob)
            .map_err(|_| "Could not create object URL".to_owned())?;
        let anchor = document
            .create_element("a")
            .map_err(|_| "Could not create download link".to_owned())?
            .dyn_into::<web_sys::HtmlAnchorElement>()
            .map_err(|_| "Element is not an HtmlAnchorElement".to_owned())?;
        anchor.set_href(&url);
        anchor.set_download(filename);
        anchor.click();
        let _ = web_sys::Url::revoke_object_url(&url);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    #[test]
    fn ensure_default_extension_adds_aluda_only_when_missing() {
        assert_eq!(ensure_default_extension("robot"), "robot.aluda");
        assert_eq!(ensure_default_extension("robot.aluda"), "robot.aluda");
        assert_eq!(ensure_default_extension("robot.toml"), "robot.toml");
        assert_eq!(ensure_default_extension("robot.json"), "robot.json");
        assert_eq!(ensure_default_extension("   "), "untitled.aluda");
    }

    #[test]
    fn file_uri_to_path_decodes_percent_encoding() {
        assert_eq!(
            file_uri_to_path("file:///tmp/my%20model.aluda").as_deref(),
            Some("/tmp/my model.aluda")
        );
        assert_eq!(
            file_uri_to_path("file://localhost/home/user/a%2Bb.toml").as_deref(),
            Some("/home/user/a+b.toml")
        );
        assert_eq!(file_uri_to_path("https://example.com/a.toml"), None);
    }

    #[test]
    fn file_display_name_handles_unix_and_windows_paths() {
        assert_eq!(file_display_name("/a/b/robot.aluda"), "robot.aluda");
        assert_eq!(file_display_name(r"C:\models\robot.toml"), "robot.toml");
        assert_eq!(file_display_name("robot.aluda"), "robot.aluda");
    }
}
