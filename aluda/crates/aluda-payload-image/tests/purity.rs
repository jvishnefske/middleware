//! The two structural properties the browser deploy path needs from this
//! crate, checked rather than claimed.
//!
//! `aluda-payload-image` is the whole of payload production that runs in
//! a page. It must not reach for a filesystem or a subprocess — not
//! "should not", *cannot* — and it must build for the browser's target.
//! Both are easy to break by accident with one convenient `use`, and
//! neither is visible in a behavioural test, so each gets a guard here.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::Command;

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn aluda_root() -> PathBuf {
    crate_dir().join("../..").canonicalize().unwrap()
}

/// AL-WEB-01. Producing a deployable image runs with no filesystem and
/// no subprocess.
///
/// This is enforced structurally, by `#![no_std]`: a crate without
/// `std` has no `std::fs` and no `std::process` to call. The guard below
/// is what keeps that true — a single `use std::fs` would both break the
/// `no_std` build *and* be caught here with a message saying why it
/// matters, which a linker error would not.
///
/// The dependency list is checked for the same reason. `aluda-lower`'s
/// `payload_gen::generate` writes a crate to disk and
/// `aluda-codegen-wasm` runs `cargo`; neither may become reachable from
/// here, or the "pure" half stops being pure by inheritance.
#[test]
fn image_production_is_pure() {
    let src = std::fs::read_to_string(crate_dir().join("src/lib.rs")).unwrap();
    assert!(
        src.contains("#![no_std]"),
        "aluda-payload-image must stay no_std: that is what makes a \
         filesystem and a subprocess unreachable rather than merely unused"
    );
    for forbidden in [
        "std::fs",
        "std::process",
        "std::env",
        "std::io",
        "std::path",
        "extern crate std",
    ] {
        assert!(
            !src.contains(forbidden),
            "{forbidden} must not appear in aluda-payload-image: it is the \
             code that runs in a page (AL-WEB-01)"
        );
    }

    let manifest = std::fs::read_to_string(crate_dir().join("Cargo.toml")).unwrap();
    // Only the normal dependency table is constrained; dev-dependencies
    // are test-only and never reach the browser build.
    let deps = manifest
        .split("[dev-dependencies]")
        .next()
        .expect("the manifest has a dependency section");
    for banned in [
        "aluda-lower",
        "aluda-codegen-wasm",
        "aluda-sil",
        "aluda-hil",
    ] {
        assert!(
            !deps.contains(banned),
            "aluda-payload-image must not depend on {banned}: it writes \
             files, spawns cargo, or hosts payloads"
        );
    }
    for allowed in ["aluda-robot-core", "middleware"] {
        assert!(deps.contains(allowed), "expected a {allowed} dependency");
    }
}

/// Strips everything the enclosing `cargo test` (and `cargo llvm-cov`)
/// puts in the environment that a nested build must not inherit.
///
/// Coverage injects `-C instrument-coverage` through a rustc wrapper and
/// `__CARGO_LLVM_COV_*`; an instrumented `wasm32-unknown-unknown` build
/// fails outright, because that target has no `profiler_builtins`. The
/// payload build driver scrubs the same variables for the same reason.
fn clean_cargo(root: &Path, target_dir: &Path) -> Command {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut cmd = Command::new(cargo);
    cmd.current_dir(root)
        .env_remove("RUSTFLAGS")
        .env_remove("CARGO_ENCODED_RUSTFLAGS")
        .env_remove("CARGO_BUILD_TARGET")
        .env_remove("RUSTC_WRAPPER")
        .env_remove("RUSTC_WORKSPACE_WRAPPER")
        .env_remove("LLVM_PROFILE_FILE")
        .env("CARGO_TARGET_DIR", target_dir);
    for (key, _) in std::env::vars_os().filter_map(|(k, v)| {
        k.to_str()
            .is_some_and(|k| k.starts_with("__CARGO_LLVM_COV") || k.starts_with("CARGO_LLVM_COV"))
            .then_some((k, v))
    }) {
        cmd.env_remove(key);
    }
    cmd
}

/// Env var that opts this check in; see
/// [`payload_image_builds_for_wasm32`].
const OPT_IN: &str = "ALUDA_WASM32_CHECK";

/// AL-WEB-02. The pure half of the payload pipeline builds for
/// `wasm32-unknown-unknown`, the target the browser app is compiled to.
///
/// Run rather than asserted: "it is `no_std`, so it must build for wasm"
/// is exactly the kind of inference that is wrong the one time it
/// matters — a dependency that is `no_std` but not portable compiles on
/// the host and fails here.
///
/// **Opt-in, and it says so when it skips.** A nested build needs its own
/// target directory, and a third dependency tree is what broke the CI
/// coverage job: that job already holds an instrumented tree beside two
/// checkouts, and the runner ran out of disk mid-build
/// (`No space left on device`). Rather than make the check cheaper and
/// weaker, it runs where a wasm32 build belongs — the `Wasm + app` CI
/// job, which sets `ALUDA_WASM32_CHECK=1` — and prints why it did
/// nothing elsewhere. That is the same shape as the C6 mesh tests, which
/// skip with a printed reason when no container runtime is there rather
/// than failing a job that could never have passed.
///
/// A skip is never silent: the reason goes to stdout, and
/// `cargo test -- --nocapture` or a CI log shows it.
#[test]
fn payload_image_builds_for_wasm32() {
    if std::env::var_os(OPT_IN).is_none() {
        println!(
            "skipping the wasm32 build check: {OPT_IN} is unset. It needs a \
             third target directory, which does not fit beside an \
             instrumented coverage tree on a CI runner. The `Wasm + app` \
             job sets it; locally run \
             `{OPT_IN}=1 cargo test -p aluda-payload-image --test purity`."
        );
        return;
    }
    let root = aluda_root();
    let target_dir = root.join("target/aluda-wasm32-check");
    let out = clean_cargo(&root, &target_dir)
        .args([
            "build",
            "--target",
            "wasm32-unknown-unknown",
            "-p",
            "aluda-payload-image",
        ])
        .output()
        .expect("cargo must be on PATH (these tests run under `nix develop -c cargo test`)");
    assert!(
        out.status.success(),
        "aluda-payload-image must build for wasm32-unknown-unknown:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let lib = target_dir.join("wasm32-unknown-unknown/debug/libaluda_payload_image.rlib");
    assert!(
        lib.exists(),
        "expected the wasm32 rlib at {}",
        lib.display()
    );
}
