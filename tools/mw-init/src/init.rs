//! `mw init`: the PID 1 applet. As PID 1 it mounts the base filesystems,
//! starts the configured services, respawns them per policy
//! ([`crate::supervise`]), reaps every orphan the kernel reparents to it,
//! and turns SIGTERM/SIGINT into a reboot, SIGUSR1 into a halt and
//! SIGUSR2 into a power-off. Not as PID 1 it skips the mounts and, with
//! `respawn=never`, exits with the last service's status — the
//! unprivileged test path; a failed reboot(2) (EPERM) likewise reports
//! what it would have done and exits 0.

use crate::config::{self, Config, Service};
use crate::supervise::{Decision, Policy, ServiceState};
use crate::sys;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::Instant;

/// Logging that cannot kill PID 1: `log!` panics when the write
/// fails, and stderr IS closed until [`sys::adopt_console`] runs (an
/// initramfs usually carries no /dev/console node) — a panic in PID 1 is
/// a kernel panic. Failures are dropped; with no console there is nowhere
/// to say so.
macro_rules! log {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stderr().lock(), $($arg)*);
    }};
}

/// `mw init` usage, printed on stdout for `-h`/`--help` (exit 0) and on
/// stderr after a usage error (exit 2).
pub const INIT_USAGE: &str = "\
Usage: mw init [--config <FILE>]

A minimal PID 1: mounts /proc, /sys, /dev, /dev/pts, /run and /tmp,
starts the services of <FILE> (default /etc/mw-init.conf), respawns
them per policy, reaps orphans, and shuts the machine down on a
signal: SIGTERM or SIGINT reboots, SIGUSR1 halts, SIGUSR2 powers off.

Config lines (`#` comments and blank lines ignored):
  run=<command line>       one supervised service (repeatable); a first
                           word starting with / is a program, anything
                           else is a subcommand of this binary
  respawn=always|never     default always
  respawn_delay_ms=<N>     default 1000
Default with no file or no run lines: one service, `node`.
";

/// The base filesystems PID 1 mounts before starting services:
/// (source, target, fstype). The target directory is created first;
/// EEXIST/EBUSY from mount(2) (already mounted, e.g. after a re-exec)
/// are ignored.
const BASE_MOUNTS: &[(&str, &str, &str)] = &[
    ("proc", "/proc", "proc"),
    ("sysfs", "/sys", "sysfs"),
    ("devtmpfs", "/dev", "devtmpfs"),
    ("devpts", "/dev/pts", "devpts"),
    ("tmpfs", "/run", "tmpfs"),
    ("tmpfs", "/tmp", "tmpfs"),
];

/// The supervision loop never sleeps longer than this, ms, even with no
/// respawn due. SIGCHLD coalesces, and a process-directed SIGCHLD can be
/// delivered to (and discarded by) a thread that does not block it when
/// the loop runs inside a threaded test process — waking once a second
/// for a `waitpid(-1, WNOHANG)` sweep makes the loop immune to both, and
/// costs PID 1 nothing.
const WAKE_MS: u64 = 1_000;

/// How long shutdown waits, ms, between the SIGTERM sweep and reboot(2).
/// 10 s: enough for a node to flush its state; short enough that one hung
/// service cannot stall a reboot.
const SHUTDOWN_GRACE_MS: u64 = 10_000;

/// A parsed `mw init` command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InitCmd {
    /// `-h`/`--help`: usage on stdout, exit 0.
    Help,
    /// Run the supervisor with this config file.
    Run {
        /// `--config`, or [`config::DEFAULT_CONFIG_PATH`].
        config: PathBuf,
    },
}

/// Parses `mw init` arguments (argv after the applet name). Pure.
pub fn parse_init(args: &[String]) -> Result<InitCmd, String> {
    let mut config = PathBuf::from(config::DEFAULT_CONFIG_PATH);
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(InitCmd::Help),
            "--config" => config = PathBuf::from(it.next().ok_or("--config needs a file")?),
            other => return Err(format!("unexpected argument {other:?}")),
        }
    }
    Ok(InitCmd::Run { config })
}

/// Runs `mw init` with `args` (argv after the applet name): help exit 0,
/// usage error exit 2, otherwise the supervisor (which, as PID 1, only
/// returns through reboot(2)).
pub fn init_cli_main(args: Vec<String>) -> ExitCode {
    match parse_init(&args) {
        Ok(InitCmd::Help) => {
            print!("{INIT_USAGE}");
            ExitCode::SUCCESS
        }
        Ok(InitCmd::Run { config }) => run(&config),
        Err(e) => {
            log!("mw init: {e}");
            log!("{}", INIT_USAGE.trim_end());
            ExitCode::from(2)
        }
    }
}

/// Reads and parses the config; a missing file is the built-in default
/// (one `node` service), any other read error or a parse error is `Err`.
fn load_config(path: &Path) -> Result<Config, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => config::parse(&text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
        Err(e) => Err(e.to_string()),
    }
}

/// Mounts [`BASE_MOUNTS`], creating each target directory first.
/// EEXIST and EBUSY mean "already mounted" (a re-exec, an initramfs that
/// mounted /proc) and are ignored; anything else is logged and skipped —
/// PID 1 keeps going with what it has rather than dying.
fn mount_base() {
    for &(source, target, fstype) in BASE_MOUNTS {
        let _ = std::fs::create_dir_all(target);
        if let Err(e) = sys::mount(source, target, Some(fstype), 0, "") {
            match e.raw_os_error() {
                Some(libc::EEXIST | libc::EBUSY) => {}
                _ => log!("mw init: mount {fstype} on {target}: {e}"),
            }
        }
    }
}

/// One service's runtime state around the pure [`ServiceState`].
struct Supervised {
    spec: Service,
    state: ServiceState,
    /// The running child, or `None` between runs / after giving up.
    pid: Option<i32>,
    started_at_ms: u64,
    /// When to (re)start it; `Some(0)` initially so the main loop's
    /// start-due step performs the first spawn too.
    respawn_at_ms: Option<u64>,
    gave_up: bool,
    last_status: i32,
}

impl Supervised {
    fn new(spec: Service) -> Self {
        Supervised {
            spec,
            state: ServiceState::default(),
            pid: None,
            started_at_ms: 0,
            respawn_at_ms: Some(0),
            gave_up: false,
            last_status: 0,
        }
    }

    fn name(&self) -> String {
        self.spec.words.join(" ")
    }
}

/// Spawns one service. An external spec (`/...`) executes that program;
/// anything else re-enters the mw multicall binary as
/// `/proc/self/exe <words>` (current_exe() when /proc is not mounted).
/// The `Child` is dropped undisturbed — reaping goes through
/// `waitpid(-1)`, because PID 1 must reap orphans anyway.
fn spawn(spec: &Service) -> std::io::Result<i32> {
    let mut cmd = if spec.is_external() {
        let mut c = Command::new(&spec.words[0]);
        c.args(&spec.words[1..]);
        c
    } else {
        let me = Path::new("/proc/self/exe");
        let exe = if me.exists() {
            me.to_path_buf()
        } else {
            std::env::current_exe()?
        };
        let mut c = Command::new(exe);
        c.args(&spec.words);
        c
    };
    let child = cmd.spawn()?;
    Ok(i32::try_from(child.id()).unwrap_or(-1))
}

/// Starts (or restarts) one service. A spawn failure (binary missing,
/// fork failed) counts as an instant exit with status 127 — the shell's
/// command-not-found convention — so the back-off applies to it too;
/// that instant status is returned so the caller's "last service
/// status" sees it (nothing will ever be reaped for it).
fn start(svc: &mut Supervised, policy: &Policy, now_ms: u64) -> Option<i32> {
    svc.respawn_at_ms = None;
    match spawn(&svc.spec) {
        Ok(pid) => {
            log!("mw init: service `{}` started pid {pid}", svc.name());
            svc.pid = Some(pid);
            svc.started_at_ms = now_ms;
            None
        }
        Err(e) => {
            log!("mw init: service `{}` failed to start: {e}", svc.name());
            svc.last_status = 127;
            decide(svc, now_ms, now_ms, policy);
            Some(127)
        }
    }
}

/// Applies the pure respawn decision to one exited (or unstartable)
/// service.
fn decide(svc: &mut Supervised, started_at_ms: u64, now_ms: u64, policy: &Policy) {
    match svc.state.on_exit(started_at_ms, now_ms, policy) {
        Decision::RespawnAfterMs(d) => {
            log!("mw init: respawning `{}` in {d} ms", svc.name());
            svc.respawn_at_ms = Some(now_ms + d);
        }
        Decision::GiveUp => {
            log!("mw init: service `{}` will not be respawned", svc.name());
            svc.gave_up = true;
        }
    }
}

/// Reaps every zombie (`waitpid(-1, WNOHANG)` until empty — PID 1
/// inherits orphans, which are reaped and otherwise ignored). A reaped
/// supervised service gets its respawn decision. Returns the exit code of
/// the last supervised service reaped, if any.
fn reap(services: &mut [Supervised], now_ms: u64, policy: &Policy) -> Option<i32> {
    let mut last = None;
    while let Some((pid, status)) = sys::reap_one() {
        let code = sys::exit_code(status);
        let Some(svc) = services.iter_mut().find(|s| s.pid == Some(pid)) else {
            continue; // an inherited orphan: reaped, nothing to supervise
        };
        log!(
            "mw init: service `{}` pid {pid} exited status {code}",
            svc.name()
        );
        svc.pid = None;
        svc.last_status = code;
        last = Some(code);
        decide(svc, svc.started_at_ms, now_ms, policy);
    }
    last
}

/// Orderly shutdown: SIGTERM to every running service, up to
/// [`SHUTDOWN_GRACE_MS`] of reaping, sync(2), then reboot(2) with `cmd`.
/// As PID 1 reboot(2) does not return; unprivileged it fails (EPERM — no
/// CAP_SYS_BOOT), and the applet reports what it would have done and
/// exits 0, which is what the tests exercise.
fn shutdown(
    set: &sys::SigSet,
    services: &mut [Supervised],
    cmd: libc::c_int,
    verb: &str,
) -> ExitCode {
    log!("mw init: shutting down ({verb})");
    for svc in services.iter() {
        if let Some(pid) = svc.pid {
            let _ = sys::kill(pid, libc::SIGTERM);
        }
    }
    let begun = Instant::now();
    while services.iter().any(|s| s.pid.is_some()) {
        let elapsed = u64::try_from(begun.elapsed().as_millis()).unwrap_or(u64::MAX);
        if elapsed >= SHUTDOWN_GRACE_MS {
            log!("mw init: grace period over, proceeding");
            break;
        }
        // Short sweeps: a missed/coalesced SIGCHLD cannot stall shutdown.
        let _ = sys::wait_signal(set, (SHUTDOWN_GRACE_MS - elapsed).min(100));
        while let Some((pid, _)) = sys::reap_one() {
            if let Some(svc) = services.iter_mut().find(|s| s.pid == Some(pid)) {
                svc.pid = None;
            }
        }
    }
    sys::sync();
    match sys::reboot(cmd) {
        // reboot(2) only returns on failure; Ok is for form's sake.
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            log!("mw init: would {verb} ({e})");
            ExitCode::SUCCESS
        }
    }
}

/// The supervisor: mounts (as PID 1), blocks the signals, spawns the
/// services and loops on sigtimedwait, reaping and respawning. Returns
/// only on shutdown or, not as PID 1 with `respawn=never`, when every
/// service has exited (with the last service's status).
fn run(config_path: &Path) -> ExitCode {
    let pid1 = sys::getpid() == 1;
    if pid1 {
        // Mounts and the console come before the first message: until
        // devtmpfs is on /dev and /dev/console adopted, PID 1 may have no
        // open descriptors at all (see the log! macro above).
        mount_base();
        sys::adopt_console();
        log!("mw init: base filesystems mounted, console adopted");
    } else {
        log!("mw init: not PID 1, skipping base mounts");
    }
    let cfg = match load_config(config_path) {
        Ok(cfg) => cfg,
        Err(e) => {
            log!("mw init: {}: {e}", config_path.display());
            if pid1 {
                // PID 1 must not die: fall back to the defaults.
                log!("mw init: using built-in defaults");
                Config::default()
            } else {
                return ExitCode::from(2);
            }
        }
    };
    let set = match sys::block_signals(&[
        libc::SIGTERM,
        libc::SIGINT,
        libc::SIGUSR1,
        libc::SIGUSR2,
        libc::SIGCHLD,
    ]) {
        Ok(set) => set,
        Err(e) => {
            log!("mw init: blocking signals: {e}");
            return ExitCode::from(1);
        }
    };
    let policy = Policy {
        respawn: cfg.respawn,
        delay_ms: cfg.respawn_delay_ms,
    };
    let mut services: Vec<Supervised> = cfg.services.into_iter().map(Supervised::new).collect();
    let mut last_status = 0;
    let epoch = Instant::now();
    let now_ms = || u64::try_from(epoch.elapsed().as_millis()).unwrap_or(u64::MAX);
    loop {
        // Start whatever is due (the first spawns included: respawn_at 0).
        let t = now_ms();
        for svc in &mut services {
            if svc.pid.is_none()
                && !svc.gave_up
                && svc.respawn_at_ms.is_some_and(|at| at <= t)
                && let Some(code) = start(svc, &policy, t)
            {
                last_status = code;
            }
        }
        if services.iter().all(|s| s.gave_up) && !pid1 {
            // respawn=never and everything exited: the integration-test
            // path. (PID 1 instead stays up, reaping orphans forever.)
            return ExitCode::from(u8::try_from(last_status).unwrap_or(1));
        }
        // Sleep until a signal, the next due respawn, or the WAKE_MS cap.
        let t = now_ms();
        let next_due = services
            .iter()
            .filter(|s| s.pid.is_none() && !s.gave_up)
            .filter_map(|s| s.respawn_at_ms)
            .min();
        let timeout = next_due.map_or(WAKE_MS, |at| at.saturating_sub(t).min(WAKE_MS));
        match sys::wait_signal(&set, timeout) {
            Ok(Some(libc::SIGTERM | libc::SIGINT)) => {
                return shutdown(&set, &mut services, libc::RB_AUTOBOOT, "reboot");
            }
            Ok(Some(libc::SIGUSR1)) => {
                return shutdown(&set, &mut services, libc::RB_HALT_SYSTEM, "halt");
            }
            Ok(Some(libc::SIGUSR2)) => {
                return shutdown(&set, &mut services, libc::RB_POWER_OFF, "power off");
            }
            // SIGCHLD, a timeout or EINTR: fall through to the sweep.
            Ok(_) => {}
            Err(e) => log!("mw init: sigtimedwait: {e}"),
        }
        if let Some(code) = reap(&mut services, now_ms(), &policy) {
            last_status = code;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(args: &[&str]) -> Vec<String> {
        args.iter().map(|a| a.to_string()).collect()
    }

    #[test]
    fn parse_init_help_default_and_config() {
        assert_eq!(parse_init(&s(&["-h"])).unwrap(), InitCmd::Help);
        assert_eq!(parse_init(&s(&["--help"])).unwrap(), InitCmd::Help);
        assert_eq!(
            parse_init(&[]).unwrap(),
            InitCmd::Run {
                config: PathBuf::from(config::DEFAULT_CONFIG_PATH)
            }
        );
        assert_eq!(
            parse_init(&s(&["--config", "/tmp/x.conf"])).unwrap(),
            InitCmd::Run {
                config: PathBuf::from("/tmp/x.conf")
            }
        );
        assert!(parse_init(&s(&["--config"])).is_err());
        assert!(parse_init(&s(&["--bogus"])).is_err());
        assert!(parse_init(&s(&["stray"])).is_err());
    }

    #[test]
    fn load_config_missing_file_is_the_default() {
        let cfg = load_config(Path::new("/nonexistent/mw-init.conf")).unwrap();
        assert_eq!(cfg, Config::default());
    }

    #[test]
    fn load_config_parse_error_propagates() {
        // A directory read fails with neither NotFound nor a parse: Err.
        assert!(load_config(Path::new("/")).is_err());
    }

    #[test]
    fn shutdown_without_privilege_reports_and_succeeds() {
        if sys::geteuid() == 0 {
            return; // as root, reboot(2) would really reboot the host
        }
        // Blocking SIGCHLD in this test thread only; no services, so the
        // grace loop and the waitpid sweep are skipped entirely.
        let set = sys::block_signals(&[libc::SIGCHLD]).unwrap();
        for (cmd, verb) in [
            (libc::RB_AUTOBOOT, "reboot"),
            (libc::RB_HALT_SYSTEM, "halt"),
            (libc::RB_POWER_OFF, "power off"),
        ] {
            let code = shutdown(&set, &mut [], cmd, verb);
            assert_eq!(
                format!("{code:?}"),
                format!("{:?}", ExitCode::SUCCESS),
                "{verb}: EPERM from reboot(2) is reported, not fatal"
            );
        }
    }

    #[test]
    fn mount_base_without_privilege_only_logs() {
        if sys::geteuid() == 0 {
            return; // as root this would really stack mounts on /run, /tmp
        }
        mount_base(); // every mount fails EPERM; the loop just logs
    }
}
