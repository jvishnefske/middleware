//! `aluda check`, `sim`, `build` and `deploy` on models written in
//! equations, through the binary.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::Command;

const SPEED: &str = include_str!("../../../models/speed_control.toml");

fn aluda(args: &[&str]) -> (bool, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_aluda"))
        .args(args)
        .output()
        .expect("aluda runs");
    let text = [out.stdout, out.stderr].map(|b| String::from_utf8_lossy(&b).into_owned());
    (out.status.success(), text.concat())
}

fn scratch(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn model(dir: &Path, text: &str) -> String {
    let path = dir.join("model.toml");
    std::fs::write(&path, text).unwrap();
    path.display().to_string()
}

/// AL-MDL-02.
#[test]
fn sim_with_sil_compares_the_payload() {
    let path = model(&scratch("sil"), SPEED);
    let (ok, text) = aluda(&["sim", &path, "--sil", "--scenario", "step_to_120"]);
    assert!(ok, "{text}");
    assert!(text.contains("same   controller:"), "{text}");
}

/// AL-MDL-03.
#[test]
fn build_writes_image_binding_and_manifest() {
    let dir = scratch("build");
    let path = model(&dir, SPEED);
    let out = dir.display().to_string();
    let (ok, text) = aluda(&["build", &path, "--component", "controller", "-o", &out]);
    assert!(ok, "{text}");
    let read = |name: &str| std::fs::read(dir.join("controller").join(name)).unwrap();
    assert!(read("payload.wasm").starts_with(b"\0asm"));
    assert!(!read("binding.bin").is_empty());
    let manifest = String::from_utf8(read("manifest.json")).unwrap();
    for part in [
        "app/speed_control/motor",
        "motor.speed",
        "\"period_ms\": 10",
    ] {
        assert!(manifest.contains(part), "{manifest}");
    }
    let (ok, text) = aluda(&["build", &path, "--component", "motor", "-o", &out]);
    assert!(
        !ok && text.contains("sample_ms") && text.contains("controller"),
        "{text}"
    );
}

/// AL-MDL-06. A model that misses a check, or that a proof breaks, is not
/// deployed: it stops before the port is even looked at.
#[cfg(feature = "deploy")]
#[test]
fn a_model_that_does_not_hold_is_not_deployed() {
    let dir = scratch("refuse");
    let port = dir.join("no-such-port").display().to_string();
    let deploy = |text: &str| {
        let path = model(&dir, text);
        aluda(&[
            "deploy",
            &path,
            "--component",
            "controller",
            "--port",
            &port,
            "--key",
            "k",
        ])
    };
    let weak = SPEED.replace("range = [-400.0, 400.0]", "range = [-50.0, 50.0]");
    assert_ne!(weak, SPEED);
    let (ok, text) = deploy(&weak);
    assert!(!ok && text.contains("not deployed"), "{text}");
    assert!(!text.contains("no such device"), "{text}");

    // The same command with the model as it is gets as far as the port.
    let (ok, text) = deploy(SPEED);
    assert!(!ok && text.contains("no such device"), "{text}");
    assert!(!text.contains("not deployed"), "{text}");
}

/// AL-MDL-06.
#[cfg(feature = "deploy")]
#[test]
fn a_component_goes_to_one_node() {
    let path = model(&scratch("one"), SPEED);
    let both = "3d7c6d3c1795cd3f,3d7c6d3c1795cd40";
    let (ok, text) = aluda(&[
        "deploy",
        &path,
        "--component",
        "controller",
        "--node",
        both,
        "--creds",
        "c",
        "--router",
        "tls/router:7447",
    ]);
    assert!(!ok && text.contains("one --node"), "{text}");
    let (ok, text) = aluda(&["deploy", &path, "--port", "p"]);
    assert!(!ok && text.contains("--component"), "{text}");
}
