//! The two binaries' bodies, as library functions (the imperative shells;
//! every decision they act on is in the pure modules): [`cli_main`] is
//! `mw-gateway`, [`update_cli_main`] is `mw-update`. Each takes the
//! arguments after the program name, so a thin `main` and a multicall
//! binary call them alike, and returns the process exit code.
//!
//! `mw-gateway` prints its spec or manifests like every `mw-service`
//! binary (`--print-spec`, `--print-manifests`), prints
//! [`USAGE`](mw_service::run::USAGE) on `-h`/`--help` (stdout, exit 0);
//! otherwise it opens the serial port, connects to the Zenoh router and
//! runs until SIGTERM/SIGINT, the device stream closing, or the runner
//! failing (exit 1).
//!
//! `mw-update` sends signed payload uploads and RP2350 firmware updates
//! through a gateway's `gw/sys` (see [`crate::remote`]). The shell only
//! reads the environment, the files and the clock, opens a PKCS#11 token
//! key for `--pkcs11` (PIN from `PKCS11_PIN` or `~/.env`, as mwctl), opens
//! the mesh client and prints; every decision is in [`crate::remote`].

use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use middleware::zenoh::{SessionConfig, ZenohTransport};
use mw_service::run::{USAGE, terminate_signal};
use mw_service::{Command, Config, Parsed};
use mwctl::device::Device;
use mwctl::error::Error;
use mwctl::pkcs11::{self, Location, Pkcs11Signer};
use mwctl::sign::Signer;

use crate::remote::mesh::MeshSysCall;
use crate::remote::{GwEndpoint, RETRY_PAUSE, RequestIds, execute, job};
use crate::state::{ControlStore, floor_at_start};
use crate::{GatewayConfig, SysForward, io, remote, service, start_with_store};

/// The `mw-gateway` binary (module docs), `args` as `std::env::args().skip(1)`.
pub fn cli_main(args: Vec<String>) -> ExitCode {
    let command = match Command::parse(args) {
        Ok(Parsed::Command(c)) => c,
        // Help before the environment: it must work on a bare machine.
        Ok(Parsed::Help) => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("{e}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let config = match GatewayConfig::from_process_env() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("invalid environment: {e}");
            return ExitCode::FAILURE;
        }
    };
    if command != Command::Run {
        let result = service(&config, SysForward::detached())
            .map_err(|e| e.to_string())
            .and_then(|s| {
                s.execute(&command, &mut std::io::stdout().lock())
                    .map_err(|e| e.to_string())
            });
        return match result {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("{e}");
                ExitCode::FAILURE
            }
        };
    }
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(e) => {
            eprintln!("tokio: {e}");
            return ExitCode::FAILURE;
        }
    };
    // Off the main thread: a static musl binary cannot measure the main
    // thread's stack, and the Zenoh configuration parse refuses to run
    // there (mw_service::stack, MS57).
    let result = mw_service::block_on_thread(&runtime, run(config))
        .unwrap_or_else(|e| Err(format!("main thread: {e}")));
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}

async fn run(config: GatewayConfig) -> Result<(), String> {
    let runner_config =
        Config::from_process_env().map_err(|e| format!("invalid environment: {e}"))?;
    let router = runner_config
        .zenoh_router
        .clone()
        .ok_or("MW_ZENOH_ROUTER is required (the Zenoh router the gateway publishes to)")?;
    let zenoh = SessionConfig::new()
        .connect(router)
        .build()
        .map_err(|e| format!("zenoh config: {e}"))?;
    let session = ZenohTransport::open(zenoh)
        .await
        .map_err(|e| format!("zenoh: {e}"))?;
    let stream =
        io::open_serial(&config.serial, config.baud).map_err(|e| format!("serial: {e}"))?;
    // The control counter floor: the persisted counter and the clock,
    // which counts only once it is past 2026-01-01 (no RTC on a Pi before
    // NTP); with neither, signed start/stop stay refused (fail closed).
    let store = ControlStore::in_dir(&config.state_dir);
    let persisted = store.load();
    let clock_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok());
    let floor = floor_at_start(persisted, clock_ms);
    if floor.is_none() {
        eprintln!(
            "mw-gateway: no control counter floor ({persisted:?} in {}, clock {clock_ms:?}); signed start/stop refused",
            config.state_dir.display()
        );
    }
    let (mut gateway, sys) = start_with_store(
        stream,
        session,
        config.bridge_with_floor(floor),
        config.shell_options(),
        store,
    )
    .await
    .map_err(|e| format!("zenoh: {e}"))?;
    let svc = service(&config, sys).map_err(|e| e.to_string())?;
    let (stop_runner, runner_stopped) = tokio::sync::oneshot::channel::<()>();
    let mut runner = tokio::spawn(svc.run_with(runner_config, async {
        let _ = runner_stopped.await;
    }));
    let outcome = tokio::select! {
        _ = terminate_signal() => Ok(()),
        _ = gateway.link_closed() => Err("the device stream closed".to_owned()),
        r = &mut runner => Err(match r {
            Ok(Ok(())) => "the runner stopped".to_owned(),
            Ok(Err(e)) => format!("runner: {e}"),
            Err(e) => format!("runner: {e}"),
        }),
    };
    let _ = stop_runner.send(());
    let report = gateway.stop().await;
    eprintln!("mw-gateway: {report:?}");
    outcome
}

/// Opens the token key `label` (as `mwctl --pkcs11`).
fn open_token(label: &str) -> Result<Box<dyn Signer + Send>, Error> {
    let at = Location::from_settings();
    let pin = pkcs11::pin(pkcs11::ENV_PIN)?;
    let signer = Pkcs11Signer::open(&at, label, &pin)?;
    eprintln!("signing with {signer:?} via {}", at.module.display());
    Ok(Box::new(signer))
}

/// The `mw-update` binary (module docs), `args` as `std::env::args().skip(1)`.
pub fn update_cli_main(args: Vec<String>) -> ExitCode {
    let env = std::env::var("MW_STATIC_ENDPOINTS").ok();
    let cli = match remote::cli::parse(args, env.as_deref()) {
        Ok(remote::cli::Parsed::Run(c)) => c,
        Ok(remote::cli::Parsed::Help) => {
            print!("{}", remote::cli::HELP);
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("mw-update: {e}\n\n{}", remote::cli::HELP);
            return ExitCode::from(2);
        }
    };
    let now = SystemTime::now();
    let work = match job(&cli.cmd, |p| std::fs::read(p), open_token, now) {
        Ok(w) => w,
        Err(e) => {
            eprintln!("mw-update: {e}");
            return ExitCode::FAILURE;
        }
    };
    let call = match MeshSysCall::new(&cli.endpoint, RETRY_PAUSE) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("mw-update: runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    let nanos = now
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    let session = (nanos as u64) ^ (u64::from(std::process::id()) << 40);
    let endpoint = GwEndpoint::new(call, RequestIds::new(session), cli.timeout, cli.attempts);
    let mut device = Device::new(endpoint);
    match execute(work, &mut device, || std::thread::sleep(RETRY_PAUSE)) {
        Ok(text) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("mw-update: {e}");
            ExitCode::FAILURE
        }
    }
}
