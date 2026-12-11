//! One executable, every host program.
//!
//! The applet is chosen by argv[0]'s basename when that names one — a
//! symlink `mw-posix-node -> mw` behaves as `mw node`, so existing images,
//! systemd units and scripts keep working — and otherwise by the first
//! argument. Each applet is the library entry (`cli_main`) of the crate
//! that used to ship the binary; flags, behaviour and exit codes are each
//! applet's own. The root itself answers `--help`, `--version`, an unknown
//! command (exit 2), and the planned-but-unbuilt commands (exit 2 with a
//! pointer to docs/home-infra.md).

use std::process::ExitCode;

/// An applet entry: the arguments after the command name.
type Applet = fn(Vec<String>) -> ExitCode;

/// Subcommand name, argv[0] aliases (the old binary names), entry.
///
/// `mw-otel-bridge` was the mw-otel crate's bin name; `mw-otel` is taken
/// too so a rename of that symlink keeps working.
const APPLETS: &[(&str, &[&str], Applet)] = &[
    ("node", &["mw-posix-node"], mw_posix_node::cli_main),
    ("gateway", &["mw-gateway"], mw_gateway::cli_main),
    ("update", &["mw-update"], mw_gateway::update_cli_main),
    ("wsgw", &["mw-wsgw"], mw_wsgw::cli_main),
    ("updates", &["mw-updates"], mw_updates::updates_cli_main),
    ("updater", &["mw-updater"], mw_updates::updater_cli_main),
    ("release", &["mw-release"], mw_updates::release_cli_main),
    ("robot", &["mw-robot"], mw_robot::cli_main),
    ("key", &["mw-key"], mw_key::cli_main),
    ("pki", &["mw-pki"], mw_pki::cli_main),
    ("otel", &["mw-otel-bridge", "mw-otel"], mw_otel::cli_main),
    ("scraper", &["mw-scraper"], mw_scraper::cli_main),
    ("ctl", &["mwctl"], mwctl::cli_main),
    ("cluster", &[], crate::cluster::cli_main),
    // The device lifecycle, and its three verbs at the top level.
    ("fleet", &[], crate::fleet::cli_main),
    ("discover", &[], crate::fleet::discover_cli_main),
    ("flash", &[], crate::fleet::flash_cli_main),
    ("provision", &[], crate::fleet::provision_cli_main),
    ("zenohd", &["zenohd"], crate::zenohd::cli_main),
    // The appliance set: PID 1, a shell, and the mount pair (mw-init holds
    // the raw syscalls; the shell is pure std). The coreutils applets are
    // a table of their own (crate::applets).
    ("init", &["init"], mw_init::init_cli_main),
    ("sh", &["sh"], crate::sh::cli_main),
    ("mount", &["mount"], mw_init::mount_cli_main),
    ("umount", &["umount"], mw_init::umount_cli_main),
];

/// Commands the CLI owes but does not have yet (docs/home-infra.md): each
/// exits 2 with the pointer, and answers `--help` with the same.
const PLANNED: &[(&str, &str)] = &[(
    "daemon",
    "the home server: USB/LAN bridge and software signer in one systemd unit (phase 4)",
)];

/// Usage text.
pub const HELP: &str = "\
mw - the middleware multicall binary: every host program in one executable

USAGE:
    mw <COMMAND> [ARGS]...
    <old-name> [ARGS]...       argv[0] dispatch: a symlink named after an
                               old binary (mw-posix-node, mwctl, zenohd, ...)
                               behaves as that command

SERVICES:
    node        the Linux payload host (was mw-posix-node)
    gateway     the serial/ESP-NOW to Zenoh bridge (was mw-gateway)
    wsgw        the browsers' WebSocket mesh gateway (was mw-wsgw)
    updates     the updates-channel server (was mw-updates)
    updater     the updates-channel client on a host (was mw-updater)
    otel        the Zenoh to OpenTelemetry bridge (was mw-otel-bridge)
    robot       the robot app (was mw-robot)
    zenohd      a Zenoh router in this process

TOOLS:
    ctl         device commands over serial, UDP, ESP-NOW or Zenoh (was mwctl)
    update      install a release on a board over the mesh (was mw-update)
    release     sign and publish to the updates channel (was mw-release)
    key         keys in an HSM or PKCS#11 token, WebCrypto-style (was mw-key)
    pki         the mesh CA: issue client and router certificates (was mw-pki)
    cluster     cluster ops: build, load, apply, status, logs, down, trace
    scraper     WebDriver scraping for firmware and spec sheets (was mw-scraper)

DEVICES (the lifecycle of a board; `mw fleet --help`):
    discover    the boards on USB, numbered, each with its next step
    flash       a first firmware through a ROM bootloader (ESP ROM, RP
                BOOTSEL, STM32 DFU) or a debug probe (SWD)
    provision   claim a microcontroller (pin its signing key) or enrol a
                Linux board (a mesh certificate from the enrolment server)
    fleet       the three above as `mw fleet <command>`, and
                `mw fleet fetch` (a GitHub release, verified) and
                `mw fleet update` (new firmware over USB or the LAN)

APPLIANCE (the binary as a whole userland; see docs/home-infra.md):
    init        PID 1: mount /proc /sys /dev /run, supervise the configured
                services (/etc/mw-init.conf), reap zombies, reboot on signals
    sh          a minimal shell: pipes, redirects, variables, cd/exec/exit,
                -c and script files
    mount       mount a filesystem, or list /proc/mounts
    umount      unmount a filesystem

COREUTILS (embedded uutils; `mw <applet>` or an argv[0] symlink):
    basename cat chmod chown cp cut date df dirname du echo env false head
    hostname id kill ln ls mkdir mktemp mv nproc printf pwd readlink
    realpath rm rmdir seq sleep sort stat sync tail tee touch tr true
    uname uniq wc whoami yes

PLANNED (not yet implemented; the design is in docs/home-infra.md):
    daemon      the home server: bridge and software signer, one systemd unit

OPTIONS:
    -h, --help     print this help
    -V, --version  print the version

Every command answers `mw <COMMAND> --help` with its own usage. PKCS#11
operations (key, pki, --pkcs11) need `dlopen` and therefore the dynamic
glibc build (`cargo build -p mw`, flake `mw-gnu`); in the static release
binary they fail with an error saying so.
";

/// The applet a subcommand names.
fn by_command(name: &str) -> Option<Applet> {
    APPLETS
        .iter()
        .find(|(cmd, _, _)| *cmd == name)
        .map(|&(_, _, f)| f)
}

/// Whether `name` is a subcommand that runs something: a service, tool
/// or appliance applet, or an embedded coreutil (not a planned stub).
pub fn is_command(name: &str) -> bool {
    by_command(name).is_some() || crate::applets::CORE_APPLETS.iter().any(|(n, _)| *n == name)
}

/// The applet an argv[0] basename names: an old binary's name, or a
/// coreutils name (`ln -s mw ls`). `mw` itself (and any unknown name,
/// e.g. a renamed download) falls through to subcommand dispatch.
fn by_argv0(argv0: &str) -> Option<Applet> {
    let base = argv0.rsplit('/').next().unwrap_or(argv0);
    APPLETS
        .iter()
        .find(|(_, aliases, _)| aliases.contains(&base))
        .map(|&(_, _, f)| f)
}

/// The coreutils applet an argv[0] basename names.
fn coreutil_by_argv0(argv0: &str) -> Option<&'static str> {
    let base = argv0.rsplit('/').next().unwrap_or(argv0);
    crate::applets::CORE_APPLETS
        .iter()
        .map(|(n, _)| *n)
        .find(|n| *n == base)
}

/// A planned command: `--help` says what it will be, anything else exits 2
/// pointing at the plan. Honest by construction: it can do nothing else.
fn planned(name: &str, about: &str, args: &[String]) -> ExitCode {
    if matches!(args.first().map(String::as_str), Some("-h" | "--help")) {
        println!(
            "mw {name} - planned: {about}\n\nNot implemented yet; \
             the design and phase plan are in docs/home-infra.md."
        );
        return ExitCode::SUCCESS;
    }
    eprintln!("mw {name}: not yet implemented, see docs/home-infra.md");
    ExitCode::from(2)
}

/// The whole binary: argv[0] (as invoked) and the arguments after it.
pub fn run(argv0: Option<&str>, args: Vec<String>) -> ExitCode {
    if let Some(applet) = argv0.and_then(by_argv0) {
        return applet(args);
    }
    if let Some(name) = argv0.and_then(coreutil_by_argv0) {
        return crate::applets::run(name, args).expect("the name came from the table");
    }
    let mut args = args.into_iter();
    let Some(first) = args.next() else {
        eprintln!("mw: no command given\n\n{HELP}");
        return ExitCode::from(2);
    };
    match first.as_str() {
        "-h" | "--help" | "help" => {
            print!("{HELP}");
            ExitCode::SUCCESS
        }
        "-V" | "--version" => {
            println!("mw {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        sub => {
            let rest: Vec<String> = args.collect();
            if let Some(applet) = by_command(sub) {
                return applet(rest);
            }
            if crate::applets::CORE_APPLETS.iter().any(|(n, _)| *n == sub) {
                return crate::applets::run(sub, rest).expect("the name is in the table");
            }
            if let Some((name, about)) = PLANNED.iter().find(|(n, _)| *n == sub) {
                return planned(name, about, &rest);
            }
            eprintln!("mw: unknown command '{sub}'\n\n{HELP}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_applet_and_alias_is_unique() {
        let mut names: Vec<&str> = APPLETS.iter().map(|(n, _, _)| *n).collect();
        names.extend(PLANNED.iter().map(|(n, _)| *n));
        names.extend(crate::applets::CORE_APPLETS.iter().map(|(n, _)| *n));
        // Aliases may repeat a subcommand's own name (init, sh, mount,
        // umount, zenohd dispatch to themselves); they must not collide
        // with each other or with another command.
        let mut aliases: Vec<&str> = APPLETS
            .iter()
            .flat_map(|(_, a, _)| a.iter().copied())
            .collect();
        let mut sorted = names.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), names.len(), "duplicate command name");
        aliases.sort_unstable();
        let before = aliases.len();
        aliases.dedup();
        assert_eq!(aliases.len(), before, "duplicate argv[0] alias");
        for a in &aliases {
            // An alias equal to a *different* command's name would shadow
            // it; equal to its own command's name it is just argv[0] parity.
            if let Some((cmd, _, _)) = APPLETS.iter().find(|(_, als, _)| als.contains(a))
                && names.contains(a)
            {
                assert_eq!(cmd, a, "alias {a} shadows another command");
            }
        }
        // `mw` must never be an alias: argv[0] `mw` is the dispatcher.
        assert!(!aliases.contains(&"mw") && !names.contains(&"mw"));
        // Coreutils names must not shadow an argv[0] alias either.
        for (n, _) in crate::applets::CORE_APPLETS {
            assert!(!aliases.contains(n), "coreutils {n} shadows an alias");
        }
    }

    #[test]
    fn help_lists_every_command() {
        for (name, _, _) in APPLETS {
            assert!(HELP.contains(name), "HELP misses {name}");
        }
        for (name, _) in PLANNED {
            assert!(HELP.contains(name), "HELP misses planned {name}");
        }
        for (name, _) in crate::applets::CORE_APPLETS {
            assert!(HELP.contains(name), "HELP misses coreutils {name}");
        }
    }

    #[test]
    fn coreutils_dispatch_by_argv0_and_subcommand() {
        assert_eq!(coreutil_by_argv0("/some/path/ls"), Some("ls"));
        assert_eq!(coreutil_by_argv0("ls"), Some("ls"));
        assert_eq!(coreutil_by_argv0("mw"), None);
        // `true` through the full dispatcher, both ways.
        let dbg = |c: ExitCode| format!("{c:?}");
        assert_eq!(dbg(run(Some("/bin/true"), vec![])), dbg(ExitCode::SUCCESS));
        assert_eq!(
            dbg(run(Some("mw"), vec!["true".into()])),
            dbg(ExitCode::SUCCESS)
        );
    }

    #[test]
    fn argv0_lookup_takes_the_basename() {
        // A store path or symlink's full path names the applet.
        assert!(by_argv0("/nix/store/abc/bin/mw-gateway").is_some());
        assert!(by_argv0("mwctl").is_some());
        assert!(by_argv0("zenohd").is_some());
        // The dispatcher itself and unknown names fall through.
        assert!(by_argv0("/usr/local/bin/mw").is_none());
        assert!(by_argv0("mw-x86_64-linux").is_none());
    }
}
