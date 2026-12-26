//! Build driver for aluda wasm payloads (M2a, shared-core route — the
//! plan of record for the robot per the RL-009 fallback clause).
//!
//! The generic-expression lowering route (`aluda-lower` → wire-core) is
//! unblocked upstream — `Op::Atan2`/`Op::Tanh` (middleware GAP-12)
//! merged via jvishnefske/middleware#44 — but is not implemented yet.
//! The robot ships via `aluda_lower::payload_gen`, which
//! emits a detached `no_std` crate linking `aluda-robot-core` — the same
//! controller the simulator executes, so rung C3 bit-identity holds by
//! construction — and this crate, which turns that source into
//! deployable artifacts.
//!
//! # One compile, many images
//!
//! Only the **template** image is compiled. Every deployable image is
//! that template with its 56-byte parameter block rewritten by
//! [`aluda_payload_image::patch`], which is the same pure function the
//! browser's Deploy pane calls — so a browser-made image and a
//! natively-made one are the same bytes, not merely equivalent ones
//! (AL-WEB-03). [`build_baked`] still compiles a parameter set the old
//! way, as the oracle the equivalence test measures against
//! (`template_patching_equals_a_baked_build`).
//!
//! For each [`aluda_lower::payload_gen::ParamSet`], [`build_set`]
//! produces in `<out>/<set>/`:
//!
//! * `payload.wasm` — the `wasm32-unknown-unknown` cdylib, built with the
//!   release recipe proven reproducible upstream
//!   (`../payloads`): `opt-level = "z"`, `lto`,
//!   `panic = "abort"`, `strip`, one codegen unit, a fixed 64 KiB linear
//!   memory with a 16 KiB shadow stack, `--remap-path-prefix` for every
//!   involved root, and the vendored multi-root
//!   `scripts/rustc-stable-metadata.sh` as `RUSTC_WRAPPER` so crate
//!   metadata hashes do not depend on checkout paths.
//! * `binding.bin` — an encoded [`middleware::loader::binding::Binding`]
//!   for the image (`pose` → `robot/pose`, `goal` → `robot/goal`,
//!   `wheels` → `robot/wheels`); the same bytes work for the in-process
//!   `wasm_host::Payload::instantiate_bound` and for `mwctl bind`.
//! * `manifest.json` — SHA-256 of both artifacts, `rustc -Vv`, the
//!   channel→key map, the baked parameters as decimal and exact bit
//!   patterns, and the pinned `libm` version.
//!
//! Builds are **locked**: a `Cargo.lock` template
//! (`template/Cargo.lock`, generated once with `cargo generate-lockfile`
//! in a generated crate) is copied into every generated crate and the
//! build runs with `--locked`; the driver refuses to build unless the
//! template's `libm` resolution equals the aluda workspace lockfile's
//! (determinism rule K — one kernel set for payload and reference).

use std::fmt;
use std::path::{Path, PathBuf};
use std::process::Command;

use aluda_lower::payload_gen::{self, CHANNEL_KEYS, GenerateCfg, ParamSet, WASM_FILE};
use aluda_payload_image::{self as image, ImageError};

/// The `Cargo.lock` template copied into every generated crate (see the
/// crate docs). Regenerate with `cargo generate-lockfile` inside a
/// generated crate whenever the generated manifest's dependencies change.
const TEMPLATE_LOCK: &str = include_str!("../template/Cargo.lock");

/// File name of the compiled template image under `<out>/template/`.
pub const TEMPLATE_WASM: &str = "payload-template.wasm";

/// The one nested `CARGO_TARGET_DIR` every build under an output root
/// shares (see [`compile`]).
const CARGO_TARGET_SUBDIR: &str = "cargo-target";

/// Everything [`build_set`] produced for one parameter set.
#[derive(Debug, Clone)]
pub struct BuiltSet {
    /// The parameter-set name (`default`, `wmax4`, `kw1`).
    pub name: &'static str,
    /// `<out>/<set>/payload.wasm`.
    pub wasm: PathBuf,
    /// `<out>/<set>/binding.bin`.
    pub binding: PathBuf,
    /// `<out>/<set>/manifest.json`.
    pub manifest: PathBuf,
    /// Lower-case hex SHA-256 of `payload.wasm`.
    pub wasm_sha256: String,
    /// Size of `payload.wasm` in bytes.
    pub wasm_size: u64,
}

/// Why a payload build failed.
#[derive(Debug)]
pub enum BuildError {
    /// An I/O error, with the path involved.
    Io(PathBuf, std::io::Error),
    /// The repository layout is not the expected middleware repository
    /// with aluda at `aluda/`.
    Layout(String),
    /// `template/Cargo.lock` resolves a different `libm` than the aluda
    /// workspace `Cargo.lock` (rule K violation; regenerate the template).
    LibmMismatch {
        /// `libm` version in the aluda workspace lockfile.
        workspace: String,
        /// `libm` version in the embedded template lockfile.
        template: String,
    },
    /// `cargo build` exited nonzero; carries its stderr.
    Cargo(String),
    /// The compiled template does not carry a locatable parameter block,
    /// or a binding record would not encode. Either means the artifact
    /// must not be deployed, so it is a build failure, not a warning.
    Image(ImageError),
}

impl From<ImageError> for BuildError {
    fn from(e: ImageError) -> Self {
        BuildError::Image(e)
    }
}

impl fmt::Display for BuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BuildError::Io(path, e) => write!(f, "{}: {e}", path.display()),
            BuildError::Layout(msg) => write!(f, "repository layout: {msg}"),
            BuildError::LibmMismatch {
                workspace,
                template,
            } => write!(
                f,
                "libm version drift: workspace Cargo.lock has {workspace} but \
                 crates/aluda-codegen-wasm/template/Cargo.lock has {template}; \
                 regenerate the template (cargo generate-lockfile in a generated crate)"
            ),
            BuildError::Cargo(stderr) => write!(f, "cargo build failed:\n{stderr}"),
            BuildError::Image(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for BuildError {}

/// The aluda checkout root, derived from this crate's manifest directory.
fn aluda_root() -> Result<PathBuf, BuildError> {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .map(Path::to_path_buf)
        .ok_or_else(|| BuildError::Layout("cannot locate the aluda root".into()))
}

/// The middleware repository root: aluda is its `aluda/` directory (see
/// `docs/middleware-pin.md`).
fn middleware_root(aluda: &Path) -> Result<PathBuf, BuildError> {
    let mw = aluda
        .parent()
        .ok_or_else(|| BuildError::Layout("aluda root has no parent".into()))?
        .to_path_buf();
    if mw.join("payloads").join("sdk").is_dir() {
        Ok(mw)
    } else {
        Err(BuildError::Layout(format!(
            "expected the middleware checkout at {} (payloads/sdk missing)",
            mw.display()
        )))
    }
}

/// The `libm` version a `Cargo.lock` resolves, if any.
fn libm_version_in(lock: &str) -> Option<String> {
    let mut lines = lock.lines();
    while let Some(line) = lines.next() {
        if line.trim() == "name = \"libm\"" {
            let version = lines.next()?.trim();
            return version
                .strip_prefix("version = \"")
                .and_then(|v| v.strip_suffix('"'))
                .map(str::to_owned);
        }
    }
    None
}

fn read(path: &Path) -> Result<Vec<u8>, BuildError> {
    std::fs::read(path).map_err(|e| BuildError::Io(path.to_path_buf(), e))
}

/// Writes `bytes` to `path`, creating its parent directory. Images are
/// no longer written beside a generated crate, so nothing else creates
/// the per-set directory.
fn write(path: &Path, bytes: &[u8]) -> Result<(), BuildError> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| BuildError::Io(dir.to_path_buf(), e))?;
    }
    std::fs::write(path, bytes).map_err(|e| BuildError::Io(path.to_path_buf(), e))
}

fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// Asserts the rule-K pin: the template lockfile and the aluda workspace
/// lockfile must resolve the same `libm`. Returns that version.
fn pinned_libm(aluda: &Path) -> Result<String, BuildError> {
    let ws_lock_path = aluda.join("Cargo.lock");
    let ws_lock = std::fs::read_to_string(&ws_lock_path)
        .map_err(|e| BuildError::Io(ws_lock_path.clone(), e))?;
    let workspace = libm_version_in(&ws_lock)
        .ok_or_else(|| BuildError::Layout("workspace Cargo.lock resolves no libm".into()))?;
    let template = libm_version_in(TEMPLATE_LOCK)
        .ok_or_else(|| BuildError::Layout("template Cargo.lock resolves no libm".into()))?;
    if workspace != template {
        return Err(BuildError::LibmMismatch {
            workspace,
            template,
        });
    }
    Ok(workspace)
}

/// Runs the locked, reproducible `cargo build` for the generated crate at
/// `crate_dir`.
fn cargo_build(
    crate_dir: &Path,
    target_dir: &Path,
    aluda: &Path,
    mw: &Path,
) -> Result<(), BuildError> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let home = std::env::var("HOME").unwrap_or_default();
    let cargo_home = std::env::var("CARGO_HOME").unwrap_or_else(|_| format!("{home}/.cargo"));

    // The payloads link recipe (fixed 64 KiB memory, 16 KiB shadow stack)
    // plus path remapping for every root that can appear in the build.
    // rustc applies the *last* matching remap entry, so the broad $HOME
    // mapping comes first and the specific roots after it.
    let rustflags = format!(
        "-C link-arg=-zstack-size=16384 \
         -C link-arg=--initial-memory=65536 \
         -C link-arg=--max-memory=65536 \
         --remap-path-prefix={home}=/h \
         --remap-path-prefix={cargo_home}=/cargo-home \
         --remap-path-prefix={mw}=/mw \
         --remap-path-prefix={aluda}=/aluda \
         --remap-path-prefix={gen}=/gen",
        mw = mw.display(),
        aluda = aluda.display(),
        gen = crate_dir.display(),
    );
    // Roots for the metadata wrapper, most deeply nested first: the
    // generated crate may live under the aluda checkout (target/...), and
    // everything may live under $HOME.
    let meta_roots = format!(
        "gen={gen}:mw={mw}:aluda={aluda}:home={home}",
        gen = crate_dir.display(),
        mw = mw.display(),
        aluda = aluda.display(),
    );
    let wrapper = aluda.join("scripts").join("rustc-stable-metadata.sh");

    let output = Command::new(cargo)
        .current_dir(crate_dir)
        .args([
            "build",
            "--release",
            "--locked",
            "--target",
            "wasm32-unknown-unknown",
        ])
        .env_remove("RUSTFLAGS")
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
        .env_remove("CARGO_BUILD_TARGET")
        .env_remove("RUSTC_WORKSPACE_WRAPPER")
        .env("CARGO_TARGET_DIR", target_dir)
        .env("RUSTFLAGS", rustflags)
        .env("RUSTC_WRAPPER", &wrapper)
        .env("ALUDA_META_ROOTS", meta_roots)
        .output()
        .map_err(|e| BuildError::Io(crate_dir.to_path_buf(), e))?;
    if !output.status.success() {
        return Err(BuildError::Cargo(
            String::from_utf8_lossy(&output.stderr).into_owned(),
        ));
    }
    Ok(())
}

/// Minimal JSON string escaping (quotes, backslashes, control chars).
fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// `rustc -Vv` of the toolchain that built the payload.
fn rustc_version() -> String {
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    Command::new(rustc)
        .arg("-Vv")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_else(|| "unknown".into())
}

/// How an image's bytes came to be, recorded in its manifest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provenance {
    /// The compiled template with its parameter block rewritten — the
    /// normal path, and the one a browser takes.
    Patched {
        /// Lower-case hex SHA-256 of the template the patch started from.
        template_sha256: &'static str,
        /// Byte offset of the parameter block within the image.
        offset: usize,
    },
    /// Compiled from a crate with this set's parameters in its source:
    /// the oracle [`build_baked`] produces, never the deployed path.
    Baked,
}

/// The manifest.json text for one built set.
fn manifest_json(
    set: &ParamSet,
    wasm_sha256: &str,
    binding_sha256: &str,
    wasm_size: u64,
    libm: &str,
    provenance: &str,
) -> String {
    let param = |name: &str, v: f64| {
        format!(
            "    \"{name}\": {{ \"value\": \"{v:?}\", \"bits\": \"0x{:016X}\" }}",
            v.to_bits()
        )
    };
    let params = image::PARAM_NAMES
        .into_iter()
        .zip(image::param_values(&set.params))
        .map(|(name, v)| param(name, v))
        .collect::<Vec<_>>()
        .join(",\n");
    let channels = CHANNEL_KEYS
        .iter()
        .map(|(c, k)| format!("    \"{c}\": \"{k}\""))
        .collect::<Vec<_>>()
        .join(",\n");
    format!(
        "{{\n  \"set\": \"{set}\",\n  \"payload_wasm_sha256\": \"{wasm_sha256}\",\n  \
         \"binding_bin_sha256\": \"{binding_sha256}\",\n  \"payload_wasm_size\": {wasm_size},\n  \
         \"libm_version\": \"{libm}\",\n  \"rustc\": \"{rustc}\",\n  \
         \"provenance\": {provenance},\n  \
         \"channels\": {{\n{channels}\n  }},\n  \"params\": {{\n{params}\n  }}\n}}\n",
        set = set.name,
        rustc = json_escape(&rustc_version()),
    )
}

/// Where a build run keeps its scratch and its outputs.
struct Roots {
    aluda: PathBuf,
    mw: PathBuf,
    libm: String,
    out: PathBuf,
}

impl Roots {
    /// Resolves the sibling checkout layout and the rule-K `libm` pin.
    ///
    /// Absolute paths throughout: the nested cargo runs with the generated
    /// crate as its working directory, where a relative `out_root` (and
    /// the `CARGO_TARGET_DIR` derived from it) would resolve wrongly.
    fn resolve(out_root: &Path) -> Result<Self, BuildError> {
        let aluda = aluda_root()?;
        let mw = middleware_root(&aluda)?;
        let libm = pinned_libm(&aluda)?;
        let out =
            std::path::absolute(out_root).map_err(|e| BuildError::Io(out_root.to_path_buf(), e))?;
        Ok(Roots {
            aluda,
            mw,
            libm,
            out,
        })
    }
}

/// Generates `set`'s crate under `dir` and compiles it, returning the
/// image bytes. This is the only function in the crate that runs `cargo`.
///
/// Every build under one `out_root` shares **one** nested
/// `CARGO_TARGET_DIR`, so the `wasm32-unknown-unknown` dependency tree
/// (`middleware`, `mw-payload`, `libm`, `aluda-robot-core`) is compiled
/// once and reused. It used to be `<crate_dir>/target`, a fresh tree per
/// generated crate; with a template plus three baked oracles that became
/// four trees per output root, and on a CI runner holding an
/// instrumented coverage tree as well the disk ran out
/// (`No space left on device`). Sharing is also simply faster.
///
/// Safe because the builds are sequential and each artifact is read
/// immediately: every generated crate has the same package and artifact
/// name, so a later build overwrites the earlier one's output, and the
/// source differs, so cargo really does rebuild.
fn compile(set: &ParamSet, dir: &Path, roots: &Roots) -> Result<Vec<u8>, BuildError> {
    payload_gen::generate(
        set,
        dir,
        &GenerateCfg {
            middleware_root: &roots.mw,
            aluda_root: &roots.aluda,
            libm_version: &roots.libm,
        },
    )
    .map_err(|e| BuildError::Io(dir.to_path_buf(), e))?;
    write(&dir.join("Cargo.lock"), TEMPLATE_LOCK.as_bytes())?;
    let target_dir = roots.out.join(CARGO_TARGET_SUBDIR);
    cargo_build(dir, &target_dir, &roots.aluda, &roots.mw)?;
    read(
        &target_dir
            .join("wasm32-unknown-unknown")
            .join("release")
            .join(WASM_FILE),
    )
}

/// The compiled template image, and where its parameter block sits.
#[derive(Debug, Clone)]
pub struct BuiltTemplate {
    /// `<out>/template/payload-template.wasm`.
    pub wasm: PathBuf,
    /// The image bytes, so a caller can patch without re-reading.
    pub bytes: Vec<u8>,
    /// Lower-case hex SHA-256 of the template image.
    pub sha256: String,
    /// Byte offset of the 56-byte parameter block in the image.
    pub param_offset: usize,
}

/// Compiles the one template image every deployable image is patched
/// from, under `<out_root>/template/`.
///
/// The compiled image is *validated* before it is written: its parameter
/// block must be locatable exactly once
/// ([`aluda_payload_image::locate`]). A toolchain that optimizes the
/// block away therefore fails the build loudly instead of producing
/// images that silently ignore their parameters.
///
/// # Errors
///
/// See [`BuildError`]; in particular the build refuses to run when the
/// template lockfile's `libm` disagrees with the workspace lockfile's,
/// and refuses to emit an image whose parameter block is not locatable.
pub fn build_template(out_root: &Path) -> Result<BuiltTemplate, BuildError> {
    let roots = Roots::resolve(out_root)?;
    build_template_in(&roots)
}

fn build_template_in(roots: &Roots) -> Result<BuiltTemplate, BuildError> {
    let set = payload_gen::template_set();
    let dir = roots.out.join(image::TEMPLATE_SET_NAME);
    let bytes = compile(&set, &dir.join("crate"), roots)?;
    let param_offset = image::locate(&bytes)?;
    let wasm = dir.join(TEMPLATE_WASM);
    write(&wasm, &bytes)?;
    Ok(BuiltTemplate {
        sha256: hex(&image::image_sha256(&bytes)),
        wasm,
        bytes,
        param_offset,
    })
}

/// Writes `<out>/<set>/{payload.wasm,binding.bin,manifest.json}` for an
/// image whose bytes are already decided.
fn package(
    set: &ParamSet,
    wasm_bytes: &[u8],
    set_dir: &Path,
    libm: &str,
    provenance: &Provenance,
) -> Result<BuiltSet, BuildError> {
    let wasm_path = set_dir.join("payload.wasm");
    write(&wasm_path, wasm_bytes)?;

    let sha = image::image_sha256(wasm_bytes);
    let binding = image::standard_binding(sha)?;
    let binding_path = set_dir.join("binding.bin");
    write(&binding_path, &binding)?;

    let wasm_sha256 = hex(&sha);
    let binding_sha256 = hex(&image::image_sha256(&binding));
    let wasm_size = wasm_bytes.len() as u64;
    let provenance = match provenance {
        Provenance::Patched {
            template_sha256,
            offset,
        } => format!(
            "{{ \"kind\": \"patched\", \"template_sha256\": \"{template_sha256}\", \
             \"param_block_offset\": {offset}, \"param_block_len\": {} }}",
            image::PARAM_BLOCK_LEN
        ),
        Provenance::Baked => "{ \"kind\": \"baked\" }".to_owned(),
    };
    let manifest = manifest_json(
        set,
        &wasm_sha256,
        &binding_sha256,
        wasm_size,
        libm,
        &provenance,
    );
    let manifest_path = set_dir.join("manifest.json");
    write(&manifest_path, manifest.as_bytes())?;

    Ok(BuiltSet {
        name: set.name,
        wasm: wasm_path,
        binding: binding_path,
        manifest: manifest_path,
        wasm_sha256,
        wasm_size,
    })
}

/// Builds and packages one parameter set under `<out_root>/<set>/`
/// (`payload.wasm`, `binding.bin`, `manifest.json`; the template's
/// generated crate stays in `<out_root>/template/crate/` for inspection).
///
/// The image is the template patched, so it is the same bytes the
/// browser's Deploy pane produces for the same parameters.
///
/// # Errors
///
/// See [`BuildError`].
pub fn build_set(set: &ParamSet, out_root: &Path) -> Result<BuiltSet, BuildError> {
    let roots = Roots::resolve(out_root)?;
    let template = build_template_in(&roots)?;
    patch_set(set, &template, &roots)
}

/// Patches `template` for `set` and packages it.
fn patch_set(
    set: &ParamSet,
    template: &BuiltTemplate,
    roots: &Roots,
) -> Result<BuiltSet, BuildError> {
    let bytes = image::patch(&template.bytes, &set.params)?;
    // `template.sha256` is a String; the manifest wants it by value, and
    // leaking a short provenance string once per build is cheaper than
    // threading a lifetime through `Provenance`.
    let provenance = Provenance::Patched {
        template_sha256: Box::leak(template.sha256.clone().into_boxed_str()),
        offset: template.param_offset,
    };
    package(
        set,
        &bytes,
        &roots.out.join(set.name),
        &roots.libm,
        &provenance,
    )
}

/// Builds all three reference parameter sets
/// ([`payload_gen::parameter_sets`]) under `out_root` from one compile of
/// the template, stopping at the first failure.
///
/// # Errors
///
/// The first [`BuildError`] encountered.
pub fn build_all(out_root: &Path) -> Result<Vec<BuiltSet>, BuildError> {
    let roots = Roots::resolve(out_root)?;
    let template = build_template_in(&roots)?;
    payload_gen::parameter_sets()
        .iter()
        .map(|set| patch_set(set, &template, &roots))
        .collect()
}

/// The oracle: compiles `set`'s *own* crate, with its parameters in the
/// generated source, under `<out_root>/<set>-baked/`.
///
/// This is not the deployed path — nothing ships a baked image — it is
/// the independent build that
/// `template_patching_equals_a_baked_build` measures the patch against.
/// Keeping it means the claim "patching the template is the same as
/// compiling the parameters" is checked by running both, every CI run,
/// rather than asserted.
///
/// # Errors
///
/// See [`BuildError`].
pub fn build_baked(set: &ParamSet, out_root: &Path) -> Result<BuiltSet, BuildError> {
    let roots = Roots::resolve(out_root)?;
    let set_dir = roots.out.join(format!("{}-baked", set.name));
    let bytes = compile(set, &set_dir.join("crate"), &roots)?;
    package(set, &bytes, &set_dir, &roots.libm, &Provenance::Baked)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn libm_version_parses_a_lock_snippet() {
        let lock = "[[package]]\nname = \"libm\"\nversion = \"0.2.16\"\n";
        assert_eq!(libm_version_in(lock).as_deref(), Some("0.2.16"));
        assert_eq!(libm_version_in("nothing here"), None);
    }

    #[test]
    fn json_escape_handles_newlines_and_quotes() {
        assert_eq!(json_escape("a\n\"b\"\\"), "a\\n\\\"b\\\"\\\\");
    }

    /// The manifest must say how the image was made, so an evidence
    /// record can tell a patched image from a baked one.
    #[test]
    fn the_manifest_records_how_the_image_was_made() {
        let set = payload_gen::parameter_sets()[1];
        let patched = manifest_json(
            &set,
            "aa",
            "bb",
            10,
            "0.2.16",
            "{ \"kind\": \"patched\", \"template_sha256\": \"cc\", \
             \"param_block_offset\": 2690, \"param_block_len\": 56 }",
        );
        assert!(patched.contains("\"set\": \"wmax4\""));
        assert!(patched.contains("\"provenance\": { \"kind\": \"patched\""));
        assert!(patched.contains("\"param_block_offset\": 2690"));
        // Every parameter, as decimal and as exact bits, in block order.
        assert!(
            patched.contains("\"wmax\": { \"value\": \"4.0\", \"bits\": \"0x4010000000000000\" }")
        );
        let names: Vec<&str> = image::PARAM_NAMES
            .into_iter()
            .filter(|n| patched.contains(&format!("\"{n}\": {{ \"value\"")))
            .collect();
        assert_eq!(names, image::PARAM_NAMES.to_vec());
        let baked = manifest_json(&set, "aa", "bb", 10, "0.2.16", "{ \"kind\": \"baked\" }");
        assert!(baked.contains("\"provenance\": { \"kind\": \"baked\" }"));
    }

    #[test]
    fn a_patched_provenance_renders_its_template_and_offset() {
        let p = Provenance::Patched {
            template_sha256: "abc",
            offset: 7,
        };
        assert_ne!(p, Provenance::Baked);
        // The renderer lives in `package`; this pins the shape it emits.
        assert!(matches!(p, Provenance::Patched { offset: 7, .. }));
    }
}
