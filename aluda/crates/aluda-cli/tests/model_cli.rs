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

/// Scripts go by the exit code: a broken promise fails, and one that is
/// only open does not count as settled.
#[test]
fn verify_says_what_is_proved_open_and_broken() {
    let dir = scratch("verify");
    let path = model(&dir, SPEED);
    let (_, text) = aluda(&["verify", &path, "--no-solver"]);
    assert!(text.contains("proved  motor: `speed` never"), "{text}");
    assert!(text.contains("open    controller: abs(volts)"), "{text}");
    assert!(text.contains("watched motor: `speed` stays"), "{text}");
    assert!(text.contains("7 of 10 settled"), "{text}");

    let weak = SPEED.replace("range = [-400.0, 400.0]", "range = [-50.0, 50.0]");
    let path = model(&dir, &weak.replace("abs(volts) <= vmax", "abs(volts) < 1"));
    let (ok, text) = aluda(&["verify", &path, "--no-solver"]);
    assert!(!ok, "{text}");
    let broken = text.lines().find(|l| l.starts_with("BROKEN")).expect(&text);
    assert!(broken.contains("abs(volts) < 1 by ") && broken.contains("speed = "));
}

#[test]
fn a_mistake_is_reported_with_its_line_and_column() {
    let dir = scratch("check");
    let (ok, text) = aluda(&["check", &model(&dir, SPEED)]);
    assert!(ok && text.contains("model.toml: ok"), "{text}");

    let typo = SPEED.replace("target - speed", "target - sped");
    assert_ne!(typo, SPEED);
    let path = model(&dir, &typo);
    let line = 1 + typo[..typo.find("sped").unwrap()].matches('\n').count();
    for command in ["check", "sim", "verify", "build"] {
        let (ok, text) = aluda(&[command, &path]);
        assert!(!ok, "{command}: {text}");
        let at = format!("error[eq-unknown-name] line {line}, column ");
        assert!(text.contains(&at), "{command}: {text}");
    }
    let (ok, text) = aluda(&["check", &dir.join("none.toml").display().to_string()]);
    assert!(!ok && text.contains("cannot read"), "{text}");
}

#[test]
fn a_scenario_that_misses_its_check_fails_sim() {
    let dir = scratch("miss");
    let path = model(
        &dir,
        &SPEED.replace("abs(motor.speed - 120) < 1", "motor.speed > 500"),
    );
    let (ok, text) = aluda(&["sim", &path, "--scenario", "step_to_120"]);
    assert!(!ok && text.contains("motor.speed > 500"), "{text}");
    let (ok, text) = aluda(&["sim", &path, "--scenario", "weak_supply"]);
    assert!(ok, "{text}");
    let (ok, text) = aluda(&["sim", &path, "--scenario", "nowhere"]);
    assert!(!ok && text.contains("step_to_120"), "{text}");
}

#[test]
fn a_model_in_equations_can_be_swept() {
    let text = format!(
        "{SPEED}\n[[sweeps]]\nname = \"gains\"\nscenario = \"step_to_120\"\n\
         axes = [{{ param = \"controller.kp\", values = [0.05, 0.1] }}]\n"
    );
    let path = model(&scratch("sweep"), &text);
    let (ok, text) = aluda(&["sweep", &path, "--name", "gains"]);
    assert!(ok && text.contains("of 2 cells pass"), "{text}");
}
