//! The node binary's body, as a library function: `mw-posix-node` calls it
//! with no extra drivers; a lathe's binary calls it with its own (see
//! `driver::NamedDrivers`).

use std::process::ExitCode;

use crate::config::{NodeIdSource, gateway_state_dir};
use crate::{
    DeviceParts, GatewayParts, PosixNodeConfig, control_floor, node_id, open_state_flash, start,
    wall_clock_ms,
};
use middleware::zenoh::{SessionConfig, ZenohTransport};
use mw_gateway::config::DEFAULT_BAUD;
use mw_gateway::config::ENV_STATE as GW_ENV_STATE;
use mw_gateway::state::ControlStore;
use mw_gateway::{GatewayConfig, SysForward, io, service};
use mw_service::run::{USAGE, terminate_signal};
use mw_service::{Command, Config, Parsed};

/// The text `-h`/`--help` prints: the node is configured from the
/// environment, so the command line is only the service print commands
/// (`mw_service::run::USAGE`, embedded so the two never diverge) and the
/// `trust` subcommand (`mw_gateway::provision::TRUST_USAGE`).
pub fn help() -> String {
    format!(
        "mw-posix-node - a Linux node that runs WASM payloads and joins the cluster\n\
         \n\
         The node is configured from the environment (MW_POSIX_NODE_*, MW_GATEWAY_*\n\
         and the runner's MW_* variables; see the crate docs), not from arguments.\n\
         Besides serving, it takes the service print commands and one subcommand:\n\
         \n\
         \x20   {USAGE}\n\
         \x20   (where <service> is mw-posix-node)\n\
         \n\
         \x20   {}\n\
         \x20   (the SSH claim's second step, run as root on the machine)\n\
         \n\
         OPTIONS:\n\
         \x20   -h, --help    Print this help\n",
        mw_gateway::provision::TRUST_USAGE
    )
}

/// The `mw-posix-node` binary's body (no extra drivers), `args` as
/// `std::env::args().skip(1)`: `trust` goes to the provisioning CLI
/// ([`crate::provision`]), everything else — serving, the print commands
/// and `-h`/`--help` — to [`main_with_drivers_args`].
pub fn cli_main(args: Vec<String>) -> ExitCode {
    // `mw-posix-node trust pending|accept <fingerprint>|clear`: the SSH
    // claim's second step, as root on the machine (crate::provision).
    if args.first().map(String::as_str) == Some("trust") {
        let state = std::env::var_os("MW_POSIX_NODE_STATE")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| crate::config::DEFAULT_STATE.into());
        return crate::provision::cli(&state, &args[1..]);
    }
    main_with_drivers_args(&[], args)
}

/// The node binary, with the drivers the embedding binary supplies by name
/// (`MW_POSIX_NODE_DRIVER=<name>`). `mw-posix-node` itself supplies none.
pub fn main_with_drivers(named: crate::driver::NamedDrivers<'_>) -> ExitCode {
    main_with_drivers_args(named, std::env::args().skip(1).collect())
}

/// [`main_with_drivers`] with the arguments given rather than read from the
/// process, for the multicall binary ([`cli_main`]).
pub fn main_with_drivers_args(
    named: crate::driver::NamedDrivers<'_>,
    args: Vec<String>,
) -> ExitCode {
    let command = match Command::parse(args) {
        Ok(Parsed::Command(c)) => c,
        // Help before the environment: it must work on a bare machine.
        Ok(Parsed::Help) => {
            print!("{}", help());
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("{e}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let configs = GatewayConfig::from_process_env()
        .map_err(|e| e.to_string())
        .and_then(|g| {
            PosixNodeConfig::from_process_env()
                .map(|n| (g, n))
                .map_err(|e| e.to_string())
        });
    let (mut gateway, node) = match configs {
        Ok(c) => c,
        Err(e) => {
            eprintln!("invalid environment: {e}");
            return ExitCode::FAILURE;
        }
    };
    for old in &node.deprecated {
        eprintln!(
            "warning: {old} is the name from before mw-pi-node became mw-posix-node; it still works, but rename it"
        );
    }
    // The gateway's state lives under the node's unless set explicitly.
    gateway.state_dir = gateway_state_dir(std::env::var(GW_ENV_STATE).ok().as_deref(), &node.state);
    if command != Command::Run {
        let result = service(&gateway, SysForward::detached())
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
    let result = mw_service::block_on_thread(&runtime, run(gateway, node, named))
        .unwrap_or_else(|e| Err(format!("main thread: {e}")));
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("mw-posix-node: {e}");
            ExitCode::FAILURE
        }
    }
}

async fn run(
    gateway: GatewayConfig,
    node: PosixNodeConfig,
    named: crate::driver::NamedDrivers<'_>,
) -> Result<(), String> {
    let runner_config =
        Config::from_process_env().map_err(|e| format!("invalid environment: {e}"))?;
    let router = runner_config
        .zenoh_router
        .clone()
        .ok_or("MW_ZENOH_ROUTER is required (the Zenoh router the node publishes to)")?;
    let id = match &node.node_id {
        NodeIdSource::Configured(id) => *id,
        NodeIdSource::MachineId(path) => {
            let contents = tokio::fs::read_to_string(path).await.map_err(|e| {
                format!(
                    "{}: {e} (set MW_POSIX_NODE_NODE_ID instead)",
                    path.display()
                )
            })?;
            node_id::from_machine_id(&contents).map_err(|e| format!("{}: {e}", path.display()))?
        }
    };
    let flash = open_state_flash(&node.state)
        .map_err(|e| format!("state {}: {e}", node.state.display()))?;
    let local = match &node.local_serial {
        // A gadget port or a PTY ignores the rate; 115200 suits a UART.
        Some(path) => {
            Some(io::open_serial(path, DEFAULT_BAUD).map_err(|e| format!("local serial: {e}"))?)
        }
        None => None,
    };
    // The Zenoh listener (`MW_ZENOH_LISTEN`, e.g. `tcp/0.0.0.0:7447`) is the
    // endpoint the node binds for peers; DNS-SD advertises its port.
    let listen = std::env::var("MW_ZENOH_LISTEN")
        .ok()
        .filter(|s| !s.is_empty());
    if listen.is_some() {
        // Zenoh joins the multicast scouting group on the interfaces that have
        // an IPv4 address when the session opens; a node started with the
        // network (before DHCP answers) would otherwise never be scouted.
        // Bounded: a node on a link without IPv4 still starts.
        for _ in 0..60 {
            if crate::dnssd::link_address().is_some() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
    }
    // The links this process scouts and announces on (crate::ifaces): Zenoh
    // reads the host's interfaces once, so when they change the node ends
    // and is started again (MW_POSIX_NODE_IFACE_WATCH=0: it keeps running).
    let ignore = crate::ifaces::Ignore::from_env();
    let links = crate::ifaces::scan(&ignore);
    let watch_links =
        listen.is_some() && std::env::var("MW_POSIX_NODE_IFACE_WATCH").map_or(true, |v| v != "0");
    let mut zenoh_config = SessionConfig::new().connect(router);
    // MW_ZENOH_TLS_DIR: the node's mutual-TLS files (ca, cert, key) for a
    // `tls/` router (deploy/zenoh, MESH.md). Unset: plain TCP, as before.
    if let Some(dir) = std::env::var_os("MW_ZENOH_TLS_DIR").filter(|d| !d.is_empty()) {
        let dir = std::path::PathBuf::from(dir);
        zenoh_config = zenoh_config.client_tls(middleware::zenoh::ClientTls {
            ca: dir.join("ca"),
            cert: dir.join("cert"),
            key: dir.join("key"),
        });
    }
    if let Some(endpoint) = &listen {
        // A node that listens also answers multicast scouts, so `mwctl scout`
        // (`just discover lan`) lists it; it never auto-connects to what it hears.
        zenoh_config = zenoh_config.listen(endpoint.clone()).answer_scouts();
    }
    let zenoh = zenoh_config
        .build()
        .map_err(|e| format!("zenoh config: {e}"))?;
    // The per-node queryables are declared under the node's own id: the id
    // `sys/info` reports and `mwctl --node` names.
    let session = ZenohTransport::open(zenoh)
        .await
        .map_err(|e| format!("zenoh: {e}"))?
        .with_sender(id);
    eprintln!(
        "mw-posix-node: node {} ({}), state {}",
        node_id::hex(id),
        crate::service::CHIP,
        node.state.display()
    );
    let store = ControlStore::in_dir(&gateway.state_dir);
    let floor = control_floor(&store, wall_clock_ms());
    if floor.is_none() {
        eprintln!(
            "mw-posix-node: no control counter floor in {} and no synced clock; signed start/stop through gw/sys refused",
            gateway.state_dir.display()
        );
    }
    let driver = node.driver.open(named)?;
    // The Linux A/B root (MW_POSIX_NODE_OS_*): the slots and the boot state
    // are opened now, the record of the floor is read from the state
    // directory. A root that cannot be read leaves sys/os/* refused.
    let os = match &node.os {
        Some(c) => {
            let dev = crate::os::FileDevice::open(&c.slots, &c.state, &c.cmdline, c.reboot.clone())
                .map_err(|e| format!("os: {e}"))?;
            let updates = crate::os::OsUpdates::open(
                Box::new(dev),
                node.state.join(crate::os::RECORD_FILE),
                id,
            )
            .map_err(|e| format!("os: {e}"))?;
            eprintln!(
                "mw-posix-node: linux root A/B on {} and {}, boot state {}",
                c.slots[0].display(),
                c.slots[1].display(),
                c.state.display()
            );
            Some(updates)
        }
        None => None,
    };
    // Native payloads (MW_POSIX_NODE_NATIVE=1): the store under the node's
    // state. A store that cannot be opened ends the start: a node that was
    // asked to run native payloads and cannot say what it holds is not up.
    let native = match &node.native {
        Some(n) => {
            let host = crate::native::NativeHost::open(
                &node.state,
                crate::native::NativeConfig {
                    capacity: n.capacity,
                    env: crate::native::passed_env(&n.pass, |k| std::env::var_os(k)),
                    ..crate::native::NativeConfig::default()
                },
                crate::service::CHIP,
                id,
            )
            .map_err(|e| format!("native: {e}"))?;
            eprintln!(
                "mw-posix-node: native payloads up to {} bytes in {}",
                n.capacity,
                node.state.join(crate::native::SUBDIR).display()
            );
            Some(host)
        }
        None => None,
    };
    let native_served = native.is_some();
    let os_served = os.is_some();
    let os_activity = os.as_ref().map(crate::os::OsUpdates::activity);
    eprintln!(
        "mw-posix-node: driver {} ({} control-module points)",
        driver.name(),
        driver.points().len()
    );
    let device = DeviceParts {
        flash,
        facts: crate::facts_with_driver(id, driver.as_ref()),
        limits: crate::limits_with_fuel(node.memory_bytes, node.fuel_per_call),
        local,
        driver,
        os,
        provision: Some(crate::provision::Provision::new(&node.state)),
        certs: Some(crate::cert::CertStore::from_env(
            node.state.join("tls"),
            id,
            |k| std::env::var(k).ok(),
        )),
        native,
    };
    let parts = GatewayParts {
        bridge: gateway.bridge_with_floor(floor),
        options: gateway.shell_options(),
        store,
    };
    let raw_session = session.session().clone();
    let (mut pi, sys) = start(device, parts, session)
        .await
        .map_err(|e| e.to_string())?;
    // The node's own sys keys (`sys/info`...) per node id, for `mwctl
    // --zenoh --node` and the HIL discovery.
    let sys_keys = crate::sysnode::keys_served(
        gateway.sys_allow.keys().map(|k| k.as_str().to_owned()),
        os_served,
        native_served,
    );
    let sys_tasks = crate::sysnode::serve(
        &ZenohTransport::new(raw_session).with_sender(id),
        &sys,
        &pi.direct(),
        sys_keys,
    )
    .await?;
    // The service mesh side (MW_ZENOH_ROUTER): kept running, and started
    // again when it ends, so a node whose router is not there yet (a robot
    // not provisioned, a router still starting) still serves the LAN.
    service(&gateway, sys.clone()).map_err(|e| e.to_string())?;
    let (stop_runner, runner_stopped) = tokio::sync::watch::channel(false);
    let mut runner = tokio::spawn(supervise_runner(
        gateway.clone(),
        sys.clone(),
        runner_config,
        runner_stopped,
    ));
    // DNS-SD on the local link, for the node's Zenoh listener. A failure
    // here does not stop the node; it is reported.
    let announcement = match listen.as_deref().map(listen_port) {
        Some(Ok(port)) => {
            let host = tokio::fs::read_to_string("/etc/hostname")
                .await
                .ok()
                .map(|h| h.trim().to_owned())
                .filter(|h| !h.is_empty())
                .unwrap_or_else(|| "mw-node".to_owned());
            // The NIC may not be up yet (a node that starts with the network):
            // retry for a while before giving up.
            let mut tries = 0;
            let started = loop {
                let on = crate::ifaces::per_subnet(&links, crate::dnssd::link_address());
                match crate::dnssd::start(host.clone(), node_id::hex(id), port, &on).await {
                    Err(_) if tries < 10 => {
                        tries += 1;
                        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                    }
                    other => break other,
                }
            };
            match started {
                Ok(a) => {
                    eprintln!(
                        "mw-posix-node: dns-sd {} on port {port} on {}",
                        crate::dnssd::KIND,
                        a.on.join(", ")
                    );
                    Some(a)
                }
                Err(e) => {
                    eprintln!("mw-posix-node: dns-sd not started: {e}");
                    None
                }
            }
        }
        Some(Err(e)) => {
            eprintln!("mw-posix-node: dns-sd not started: {e}");
            None
        }
        None => None,
    };
    if watch_links {
        let names: Vec<String> = links
            .iter()
            .map(|l| format!("{} {}", l.name, l.addr))
            .collect();
        eprintln!(
            "mw-posix-node: links {}; watching for changes",
            if names.is_empty() {
                "none".to_owned()
            } else {
                names.join(", ")
            }
        );
    }
    let links_changed = async {
        if watch_links {
            crate::ifaces::watch(links.clone(), ignore.clone(), os_activity).await
        } else {
            std::future::pending().await
        }
    };
    let outcome = tokio::select! {
        _ = terminate_signal() => Ok(()),
        change = links_changed => Err(format!(
            "links changed ({change}); ending so the service manager starts the node on them"
        )),
        _ = pi.device_ended() => Err("the device thread ended".to_owned()),
        r = &mut runner => Err(match r {
            Ok(Ok(())) => "the runner stopped".to_owned(),
            Ok(Err(e)) => format!("runner: {e}"),
            Err(e) => format!("runner: {e}"),
        }),
    };
    let _ = stop_runner.send(true);
    let _ = tokio::time::timeout(std::time::Duration::from_secs(10), runner).await;
    for t in sys_tasks {
        t.abort();
    }
    if let Some(a) = announcement {
        a.stop().await;
    }
    let report = pi.stop().await;
    eprintln!("mw-posix-node: {report:?}");
    outcome
}

/// The first wait before the runner is started again, and the longest.
pub const RUNNER_RETRY: (std::time::Duration, std::time::Duration) = (
    std::time::Duration::from_secs(2),
    std::time::Duration::from_secs(60),
);

/// The wait after a run of the runner that lasted `ran`, the last wait
/// having been `last`: doubled up to the longest, back to the first after a
/// run of a minute or more (it was up; this is a new outage).
pub fn runner_backoff(
    last: Option<std::time::Duration>,
    ran: std::time::Duration,
) -> std::time::Duration {
    let (first, most) = RUNNER_RETRY;
    match last {
        Some(d) if ran < most => (d * 2).min(most),
        _ => first,
    }
}

/// Runs the gateway's service (the mesh side, through `MW_ZENOH_ROUTER`)
/// until `stop` turns true, starting it again after [`runner_backoff`]
/// whenever it ends by itself: a router that is not reachable (a robot not
/// provisioned yet, Envoy with nothing behind it) ends a run, and the node's
/// LAN side (listener, scouting, DNS-SD, `sys/*`) keeps serving meanwhile.
async fn supervise_runner(
    gateway: GatewayConfig,
    sys: SysForward,
    config: Config,
    mut stop: tokio::sync::watch::Receiver<bool>,
) -> Result<(), String> {
    let mut wait = None;
    loop {
        let svc = service(&gateway, sys.clone()).map_err(|e| e.to_string())?;
        let mut until = stop.clone();
        let started = std::time::Instant::now();
        let r = svc
            .run_with(config.clone(), async move {
                let _ = until.wait_for(|s| *s).await;
            })
            .await;
        if *stop.borrow() {
            return Ok(());
        }
        let next = runner_backoff(wait, started.elapsed());
        match r {
            Ok(()) => eprintln!("mw-posix-node: the runner stopped; again in {next:?}"),
            Err(e) => eprintln!(
                "mw-posix-node: runner: {e}; the LAN side keeps serving, again in {next:?}"
            ),
        }
        wait = Some(next);
        tokio::select! {
            () = tokio::time::sleep(next) => {}
            _ = stop.wait_for(|s| *s) => return Ok(()),
        }
    }
}

/// The port of a Zenoh endpoint such as `tcp/0.0.0.0:7447`.
fn listen_port(endpoint: &str) -> Result<u16, String> {
    let (_, addr) = endpoint
        .split_once('/')
        .ok_or_else(|| format!("MW_ZENOH_LISTEN {endpoint:?}: expected proto/host:port"))?;
    addr.rsplit_once(':')
        .and_then(|(_, port)| port.parse().ok())
        .ok_or_else(|| format!("MW_ZENOH_LISTEN {endpoint:?}: no port"))
}

#[cfg(test)]
mod runner_tests {
    #[test]
    fn the_runner_waits_longer_each_time_and_starts_over_after_a_long_run() {
        use super::{RUNNER_RETRY, runner_backoff};
        use std::time::Duration;
        let (first, most) = RUNNER_RETRY;
        let quick = Duration::from_millis(100);
        assert_eq!(runner_backoff(None, quick), first);
        assert_eq!(runner_backoff(Some(first), quick), first * 2);
        assert_eq!(runner_backoff(Some(most), quick), most, "capped");
        assert_eq!(
            runner_backoff(Some(most), most),
            first,
            "it was up: start over"
        );
    }
}
