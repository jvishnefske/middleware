//! The pure layers through the public API: config parsing, mount option
//! mapping, the three argument parsers and the respawn state machine.
//! (The process-level help tests — stdout capture of the real multicall
//! binary — live in tools/mw/tests once the integrator wires the applets
//! in; this crate has no bin, so here the parsers' `Help` results and the
//! usage consts stand in.)

use mw_init::config::{self, Respawn};
use mw_init::init::{InitCmd, parse_init};
use mw_init::mount::{MountCmd, MountOpts, UmountCmd, map_options, parse_mount, parse_umount};
use mw_init::supervise::{BACKOFF_MS, Decision, Policy, QUICK_EXIT_LIMIT, ServiceState};
use mw_init::{INIT_USAGE, MOUNT_USAGE, UMOUNT_USAGE};

fn s(args: &[&str]) -> Vec<String> {
    args.iter().map(|a| a.to_string()).collect()
}

#[test]
fn usage_consts_are_printable_usage_text() {
    for (usage, name) in [
        (INIT_USAGE, "mw init"),
        (MOUNT_USAGE, "mw mount"),
        (UMOUNT_USAGE, "mw umount"),
    ] {
        assert!(usage.starts_with("Usage:"), "{name}");
        assert!(usage.contains(name), "{name}");
        assert!(usage.ends_with('\n'), "{name}: print! needs the newline");
    }
    assert!(INIT_USAGE.contains("--config"));
    assert!(MOUNT_USAGE.contains("-t") && MOUNT_USAGE.contains("-o"));
    assert!(UMOUNT_USAGE.contains("-l"));
}

#[test]
fn every_parser_answers_help() {
    for flag in ["-h", "--help"] {
        assert_eq!(parse_init(&s(&[flag])).unwrap(), InitCmd::Help);
        assert_eq!(parse_mount(&s(&[flag])).unwrap(), MountCmd::Help);
        assert_eq!(parse_umount(&s(&[flag])).unwrap(), UmountCmd::Help);
    }
}

#[test]
fn config_round_trip_of_a_realistic_file() {
    let text = "\
# appliance services
run=node --role sensor
run=/opt/vendor/agentd --foreground

respawn=always
respawn_delay_ms=2500
";
    let cfg = config::parse(text).unwrap();
    assert_eq!(cfg.services.len(), 2);
    assert!(!cfg.services[0].is_external());
    assert!(cfg.services[1].is_external());
    assert_eq!(cfg.respawn, Respawn::Always);
    assert_eq!(cfg.respawn_delay_ms, 2500);
}

#[test]
fn config_refuses_what_it_cannot_honour() {
    assert!(config::parse("run=\n").is_err());
    assert!(config::parse("respawn=maybe\n").is_err());
    assert!(config::parse("respawn_delay_ms=-1\n").is_err());
    assert!(config::parse("just words\n").is_err());
}

#[test]
fn mount_option_words_split_between_flags_and_data() {
    let opts = map_options("noexec,uid=1000,ro,gid=100");
    assert_eq!(opts.flags, libc::MS_NOEXEC | libc::MS_RDONLY);
    assert_eq!(opts.data, "uid=1000,gid=100");
    assert_eq!(map_options(""), MountOpts::default());
}

#[test]
fn a_bind_mount_command_line_parses() {
    let cmd = parse_mount(&s(&["-o", "rbind", "/a", "/b"])).unwrap();
    assert_eq!(
        cmd,
        MountCmd::Mount {
            source: "/a".into(),
            target: "/b".into(),
            fstype: None,
            opts: MountOpts {
                flags: libc::MS_BIND | libc::MS_REC,
                data: String::new()
            },
        }
    );
}

#[test]
fn umount_lazy_parses() {
    assert_eq!(
        parse_umount(&s(&["-l", "/mnt/stale"])).unwrap(),
        UmountCmd::Umount {
            target: "/mnt/stale".into(),
            detach: true
        }
    );
}

#[test]
fn the_state_machine_backs_off_a_crash_loop_and_recovers() {
    let policy = Policy {
        respawn: Respawn::Always,
        delay_ms: 1000,
    };
    let mut state = ServiceState::default();
    for _ in 1..QUICK_EXIT_LIMIT {
        assert_eq!(state.on_exit(0, 1, &policy), Decision::RespawnAfterMs(1000));
    }
    assert_eq!(
        state.on_exit(0, 1, &policy),
        Decision::RespawnAfterMs(BACKOFF_MS)
    );
    // A healthy 60 s run clears the streak.
    assert_eq!(
        state.on_exit(0, 60_000, &policy),
        Decision::RespawnAfterMs(1000)
    );
    // respawn=never overrides everything.
    let never = Policy {
        respawn: Respawn::Never,
        delay_ms: 1000,
    };
    assert_eq!(state.on_exit(0, 1, &never), Decision::GiveUp);
}
