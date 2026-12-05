//! Nested builds of the WASM payloads, shared by the tests that need a
//! real payload image (`abi8`, `bench`, `heap`, `ov2640`, `periph_demo`,
//! `r14`).

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The payload workspace, `payloads/`.
pub fn payload_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../payloads")
}

/// A build command in `payloads/`, with this build's environment stripped
/// out of it.
///
/// `payloads/` is a workspace of its own, for `wasm32-unknown-unknown`:
/// its `.cargo/config.toml` sets the target and the wasm link arguments,
/// and `scripts/build-byte-pages.sh` sets the rest. Nothing from the
/// build running the test may override those — and under coverage
/// nothing may instrument the child either.
///
/// cargo-llvm-cov injects `-C instrument-coverage` through a rustc
/// wrapper: `RUSTC_WRAPPER` points at cargo-llvm-cov itself and
/// `__CARGO_LLVM_COV_RUSTC_WRAPPER_RUSTFLAGS` and
/// `..._CRATE_NAMES` say what to add and to which crates (it sets no
/// `RUSTFLAGS` at all). The names are ours, `middleware` among them, and
/// the payload SDK depends on `middleware` by path, so a nested cargo
/// that inherits the wrapper rebuilds it for wasm32 with
/// `-C instrument-coverage` — where there is no `profiler_builtins`, and
/// the build dies with E0463. So the child gets no coverage at all; it
/// produces a `.wasm` image, not coverage data.
///
/// (The opposite holds for a spawned *host* binary of ours, e.g.
/// `payload-sim` or `mw`: there the coverage environment must be kept so
/// the child's profile lands in the same run.)
pub fn payload_build(program: impl AsRef<OsStr>) -> Command {
    let mut cmd = Command::new(program);
    cmd.current_dir(payload_dir());
    for var in [
        // The flags, target and output directory of this build.
        "RUSTFLAGS",
        "CARGO_ENCODED_RUSTFLAGS",
        "CARGO_BUILD_RUSTFLAGS",
        "CARGO_BUILD_TARGET",
        "CARGO_TARGET_DIR",
        "CARGO_BUILD_TARGET_DIR",
        // The byte-page script's inputs: its defaults, or the package's.
        "MEMORY_BYTES",
        "STACK_BYTES",
        // Coverage: the wrapper that adds the instrumentation, and the
        // profile the instrumented code would write.
        "RUSTC_WRAPPER",
        "RUSTC_WORKSPACE_WRAPPER",
        "CARGO_LLVM_COV",
        "CARGO_LLVM_COV_TARGET_DIR",
        "LLVM_PROFILE_FILE",
    ] {
        cmd.env_remove(var);
    }
    // The wrapper's own variables, and any per-target flags (cargo reads
    // `CARGO_TARGET_<TRIPLE>_RUSTFLAGS`, which would replace the payload
    // workspace's wasm32 link arguments).
    for (name, _) in std::env::vars_os() {
        let n = name.to_string_lossy();
        if n.starts_with("__CARGO_LLVM_COV")
            || (n.starts_with("CARGO_TARGET_") && n.ends_with("_RUSTFLAGS"))
        {
            cmd.env_remove(&name);
        }
    }
    cmd
}
