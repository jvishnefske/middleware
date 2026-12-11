//! The POSIX daemon's settings and the two binaries as processes.

use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::process::Command;

use middleware::clock::Clock;
use middleware::codec::prost::Prost;
use mw_example_thermostat::app::SET_POINT;
use mw_example_thermostat::mesh;
use mw_example_thermostat::posix::{
    DEFAULT_SENSOR, Link, Settings, TokioClock, daemon, millikelvin,
};

const OPERATOR: &str = "spiffe://cluster.local/ns/apps/sa/thermostat-operator";

fn settings(pairs: &[(&str, &str)]) -> Result<Settings, String> {
    let env: HashMap<String, String> = pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    Settings::from_env(&|name| env.get(name).cloned())
}

/// A directory of this test's own under the temporary directory.
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("mw-thermostat-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create directory");
    dir
}

/// A free loopback TCP port: bound on port 0 and released, never probed.
fn free_port() -> u16 {
    let l = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
    l.local_addr().expect("local addr").port()
}

#[test]
fn thermal_zone_text_is_millidegrees_celsius() {
    assert_eq!(millikelvin("20850\n"), Some(294_000));
    assert_eq!(millikelvin("-273150"), Some(0));
    assert_eq!(millikelvin("-273151"), None);
    assert_eq!(millikelvin("warm"), None);
    assert_eq!(millikelvin(&i64::MAX.to_string()), None);
}

#[test]
fn settings_come_from_the_environment() {
    let minimal = settings(&[
        ("MW_ZENOH_ROUTER", "tcp/192.0.2.10:7447"),
        ("THERMOSTAT_STATE", "/var/lib/thermostat/kv"),
    ])
    .expect("valid");
    assert_eq!(
        minimal,
        Settings {
            link: Link::Connect("tcp/192.0.2.10:7447".into()),
            state: "/var/lib/thermostat/kv".into(),
            sensor: DEFAULT_SENSOR.into(),
            instance: "thermostat".into(),
            period_ms: 1_000,
            run_ms: None,
        }
    );
    let full = settings(&[
        ("THERMOSTAT_LISTEN", "tcp/127.0.0.1:7447"),
        ("THERMOSTAT_STATE", "kv"),
        ("THERMOSTAT_SENSOR", "temp"),
        ("THERMOSTAT_INSTANCE", "hall"),
        ("THERMOSTAT_PERIOD_MS", "250"),
        ("THERMOSTAT_RUN_MS", "5000"),
    ])
    .expect("valid");
    assert_eq!(
        full,
        Settings {
            link: Link::Listen("tcp/127.0.0.1:7447".into()),
            state: "kv".into(),
            sensor: "temp".into(),
            instance: "hall".into(),
            period_ms: 250,
            run_ms: Some(5_000),
        }
    );

    let state = ("THERMOSTAT_STATE", "kv");
    let router = ("MW_ZENOH_ROUTER", "tcp/192.0.2.10:7447");
    let listen = ("THERMOSTAT_LISTEN", "tcp/127.0.0.1:7447");
    for (bad, names) in [
        (settings(&[state]), "MW_ZENOH_ROUTER"),
        (settings(&[state, router, listen]), "not both"),
        (settings(&[router]), "THERMOSTAT_STATE"),
        // An empty value counts as unset.
        (
            settings(&[router, ("THERMOSTAT_STATE", "")]),
            "THERMOSTAT_STATE",
        ),
        (
            settings(&[router, state, ("THERMOSTAT_PERIOD_MS", "soon")]),
            "THERMOSTAT_PERIOD_MS",
        ),
        (
            settings(&[router, state, ("THERMOSTAT_RUN_MS", "-1")]),
            "THERMOSTAT_RUN_MS",
        ),
    ] {
        let message = bad.expect_err("refused");
        assert!(message.contains(names), "{message}");
    }
}

#[tokio::test]
async fn tokio_clock_counts_and_sleeps() {
    let mut clock = TokioClock::default();
    let start = clock.now_ms();
    clock.sleep_until_ms(start + 20).await;
    assert!(clock.now_ms() >= start + 20);
    // A deadline in the past completes at once.
    clock.sleep_until_ms(0).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn daemon_says_what_it_could_not_open() {
    let dir = scratch("daemon");
    let base = Settings {
        link: Link::Listen(format!("tcp/127.0.0.1:{}", free_port())),
        state: dir.join("kv"),
        sensor: dir.join("no-such-sensor"),
        instance: "thermostat".into(),
        period_ms: 20,
        run_ms: Some(200),
    };

    // The state path is a directory.
    let no_store = Settings {
        state: dir.clone(),
        ..base.clone()
    };
    let message = daemon(no_store, Prost).await.expect_err("no store");
    assert!(message.contains(&dir.display().to_string()), "{message}");

    let no_link = Settings {
        link: Link::Listen("not an endpoint".into()),
        ..base.clone()
    };
    let message = daemon(no_link, Prost).await.expect_err("no session");
    assert!(message.starts_with("zenoh: "), "{message}");

    // An instance name Zenoh cannot carry ends the run with the reason.
    let bad_instance = Settings {
        instance: "a/b".into(),
        ..base.clone()
    };
    let message = daemon(bad_instance, Prost)
        .await
        .expect_err("no announcement");
    assert!(message.starts_with("thermostat: "), "{message}");

    // With everything in place it runs for `run_ms` and stops cleanly; the
    // unreadable sensor is reported as 0 K rather than ending the run.
    assert_eq!(daemon(base, Prost).await, Ok(()));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn mesh_declaration_serves_the_request_key_for_the_operator_alone() {
    let service = mesh::service(Prost, OPERATOR).expect("valid");
    let spec = service.spec();
    assert_eq!(spec.name, "thermostat");
    assert_eq!(spec.serves, [SET_POINT.as_str()]);
    assert_eq!(spec.allow_callers, [OPERATOR]);
    assert!(spec.calls.is_empty() && spec.publishes.is_empty());
}

#[test]
fn mesh_binary_prints_its_manifests() {
    let output = Command::new(env!("CARGO_BIN_EXE_thermostat-mesh"))
        .arg("--print-manifests")
        .output()
        .expect("runs");
    assert!(output.status.success(), "{output:?}");
    let yaml = String::from_utf8(output.stdout).expect("utf-8");
    for kind in [
        "kind: Deployment",
        "kind: Service",
        "kind: AuthorizationPolicy",
    ] {
        assert!(yaml.contains(kind), "no {kind} in:\n{yaml}");
    }
    // Istio names a principal without the `spiffe://` scheme.
    let principal = OPERATOR.trim_start_matches("spiffe://");
    assert!(yaml.contains(&format!("- {principal}\n")), "{yaml}");
}

#[test]
fn posix_binary_runs_for_the_time_it_is_given() {
    let dir = scratch("bin");
    let state = dir.join("kv");
    let output = Command::new(env!("CARGO_BIN_EXE_thermostat-posix"))
        .env_remove("MW_ZENOH_ROUTER")
        .env(
            "THERMOSTAT_LISTEN",
            format!("tcp/127.0.0.1:{}", free_port()),
        )
        .env("THERMOSTAT_STATE", &state)
        .env("THERMOSTAT_SENSOR", dir.join("no-such-sensor"))
        .env("THERMOSTAT_PERIOD_MS", "20")
        .env("THERMOSTAT_RUN_MS", "200")
        .output()
        .expect("runs");
    assert!(output.status.success(), "{output:?}");
    assert!(state.exists(), "the store was not created");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn posix_binary_names_the_missing_setting() {
    let output = Command::new(env!("CARGO_BIN_EXE_thermostat-posix"))
        .env_remove("MW_ZENOH_ROUTER")
        .env_remove("THERMOSTAT_LISTEN")
        .env_remove("THERMOSTAT_STATE")
        .output()
        .expect("runs");
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("thermostat-posix: set MW_ZENOH_ROUTER"),
        "{stderr}"
    );
}
