//! `mw mount` and `mw umount`: just enough of util-linux for the
//! appliance (list the mount table, mount one filesystem, unmount one
//! target). The option parsing and the `-o` flag mapping are pure and
//! unit-tested; only [`mount_cli_main`]/[`umount_cli_main`] touch the
//! kernel, through [`crate::sys`].

use crate::sys;
use std::process::ExitCode;

/// `mw mount` usage, printed on stdout for `-h`/`--help` (exit 0) and on
/// stderr after a usage error (exit 2).
pub const MOUNT_USAGE: &str = "\
Usage: mw mount [-t <type>] [-o <opt,...>] [<source> <target>]

Without arguments, prints the mount table (/proc/self/mounts).
With <source> and <target>, mounts source on target via mount(2).

  -t <type>     filesystem type (proc, sysfs, tmpfs, ext4, ...)
  -o <opt,...>  ro, nosuid, nodev, noexec, remount, bind, rbind map to
                mount flags; anything else is passed to the filesystem
                as mount data verbatim
";

/// `mw umount` usage, printed on stdout for `-h`/`--help` (exit 0) and on
/// stderr after a usage error (exit 2).
pub const UMOUNT_USAGE: &str = "\
Usage: mw umount [-l] <target>

Unmounts <target> via umount2(2).

  -l  lazy (MNT_DETACH): detach now, clean up once no longer busy
";

/// Mapped `-o` options: the accumulated `MS_*` flags and the leftover
/// comma-joined data string for the filesystem.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MountOpts {
    /// `MS_*` flags for mount(2).
    pub flags: libc::c_ulong,
    /// Unrecognised options, comma-joined, passed as mount(2) data.
    pub data: String,
}

/// Maps a comma-separated `-o` list to flags and data: `ro`, `nosuid`,
/// `nodev`, `noexec`, `remount`, `bind` and `rbind` (`MS_BIND|MS_REC`)
/// become flags; every other word (including `nosymfollow`, whose `MS_*`
/// constant libc does not export everywhere) goes into the data string
/// verbatim for the filesystem to interpret. Pure; empty words vanish.
pub fn map_options(opts: &str) -> MountOpts {
    let mut flags: libc::c_ulong = 0;
    let mut data: Vec<&str> = Vec::new();
    for opt in opts.split(',').filter(|o| !o.is_empty()) {
        match opt {
            "ro" => flags |= libc::MS_RDONLY,
            "nosuid" => flags |= libc::MS_NOSUID,
            "nodev" => flags |= libc::MS_NODEV,
            "noexec" => flags |= libc::MS_NOEXEC,
            "remount" => flags |= libc::MS_REMOUNT,
            "bind" => flags |= libc::MS_BIND,
            "rbind" => flags |= libc::MS_BIND | libc::MS_REC,
            other => data.push(other),
        }
    }
    MountOpts {
        flags,
        data: data.join(","),
    }
}

/// A parsed `mw mount` command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MountCmd {
    /// `-h`/`--help`: usage on stdout, exit 0.
    Help,
    /// No arguments: print the mount table.
    List,
    /// `<source> <target>`: one mount(2) call.
    Mount {
        /// What to mount (a device, a fs name like `tmpfs`, a bind source).
        source: String,
        /// Where to mount it.
        target: String,
        /// `-t`, or `None` (bind mounts and remounts need no type).
        fstype: Option<String>,
        /// The mapped `-o` options.
        opts: MountOpts,
    },
}

/// Parses `mw mount` arguments (argv after the applet name). Pure.
pub fn parse_mount(args: &[String]) -> Result<MountCmd, String> {
    let mut fstype: Option<String> = None;
    let mut optlists: Vec<String> = Vec::new();
    let mut positional: Vec<String> = Vec::new();
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "-h" | "--help" => return Ok(MountCmd::Help),
            "-t" => {
                fstype = Some(it.next().ok_or("-t needs a filesystem type")?.clone());
            }
            "-o" => optlists.push(it.next().ok_or("-o needs an option list")?.clone()),
            s if s.starts_with('-') => return Err(format!("unknown option {s:?}")),
            _ => positional.push(arg.clone()),
        }
    }
    match positional.len() {
        0 if fstype.is_none() && optlists.is_empty() => Ok(MountCmd::List),
        0 => Err("-t/-o need a <source> and a <target>".to_string()),
        2 => {
            let mut p = positional.into_iter();
            Ok(MountCmd::Mount {
                source: p.next().expect("len checked"),
                target: p.next().expect("len checked"),
                fstype,
                opts: map_options(&optlists.join(",")),
            })
        }
        _ => Err("expected exactly <source> <target>".to_string()),
    }
}

/// A parsed `mw umount` command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UmountCmd {
    /// `-h`/`--help`: usage on stdout, exit 0.
    Help,
    /// One umount2(2) call.
    Umount {
        /// The mount point (or, lazily, the detached tree's root).
        target: String,
        /// `-l`: `MNT_DETACH`.
        detach: bool,
    },
}

/// Parses `mw umount` arguments (argv after the applet name). Pure.
pub fn parse_umount(args: &[String]) -> Result<UmountCmd, String> {
    let mut detach = false;
    let mut positional: Vec<String> = Vec::new();
    for arg in args {
        match arg.as_str() {
            "-h" | "--help" => return Ok(UmountCmd::Help),
            "-l" => detach = true,
            s if s.starts_with('-') => return Err(format!("unknown option {s:?}")),
            _ => positional.push(arg.clone()),
        }
    }
    match positional.len() {
        1 => Ok(UmountCmd::Umount {
            target: positional.remove(0),
            detach,
        }),
        0 => Err("expected a <target>".to_string()),
        _ => Err("expected exactly one <target>".to_string()),
    }
}

/// The mount table as text: /proc/self/mounts, falling back to
/// /proc/mounts (identical on Linux; the fallback covers an odd chroot).
fn mounts_text() -> std::io::Result<String> {
    std::fs::read_to_string("/proc/self/mounts")
        .or_else(|_| std::fs::read_to_string("/proc/mounts"))
}

/// Runs `mw mount` with `args` (argv after the applet name): help exit 0,
/// the mount table with no arguments, mount(2) with two. A mount(2) or
/// read error is `mw mount: <errno message>` on stderr, exit 1; a usage
/// error prints the usage on stderr, exit 2.
pub fn mount_cli_main(args: Vec<String>) -> ExitCode {
    match parse_mount(&args) {
        Ok(MountCmd::Help) => {
            print!("{MOUNT_USAGE}");
            ExitCode::SUCCESS
        }
        Ok(MountCmd::List) => match mounts_text() {
            Ok(text) => {
                print!("{text}");
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("mw mount: {e}");
                ExitCode::from(1)
            }
        },
        Ok(MountCmd::Mount {
            source,
            target,
            fstype,
            opts,
        }) => match sys::mount(&source, &target, fstype.as_deref(), opts.flags, &opts.data) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("mw mount: {e}");
                ExitCode::from(1)
            }
        },
        Err(e) => {
            eprintln!("mw mount: {e}");
            eprint!("{MOUNT_USAGE}");
            ExitCode::from(2)
        }
    }
}

/// Runs `mw umount` with `args` (argv after the applet name). An
/// umount2(2) error is `mw umount: <errno message>` on stderr, exit 1; a
/// usage error prints the usage on stderr, exit 2.
pub fn umount_cli_main(args: Vec<String>) -> ExitCode {
    match parse_umount(&args) {
        Ok(UmountCmd::Help) => {
            print!("{UMOUNT_USAGE}");
            ExitCode::SUCCESS
        }
        Ok(UmountCmd::Umount { target, detach }) => {
            let flags = if detach { libc::MNT_DETACH } else { 0 };
            match sys::umount2(&target, flags) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("mw umount: {e}");
                    ExitCode::from(1)
                }
            }
        }
        Err(e) => {
            eprintln!("mw umount: {e}");
            eprint!("{UMOUNT_USAGE}");
            ExitCode::from(2)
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
    fn options_map_to_flags_and_leftovers_to_data() {
        let o = map_options("ro,nosuid,nodev,noexec");
        assert_eq!(
            o.flags,
            libc::MS_RDONLY | libc::MS_NOSUID | libc::MS_NODEV | libc::MS_NOEXEC
        );
        assert_eq!(o.data, "");
        let o = map_options("remount,ro");
        assert_eq!(o.flags, libc::MS_REMOUNT | libc::MS_RDONLY);
        let o = map_options("bind");
        assert_eq!(o.flags, libc::MS_BIND);
        let o = map_options("rbind");
        assert_eq!(o.flags, libc::MS_BIND | libc::MS_REC);
        // Unrecognised words (nosymfollow included: libc exports no
        // portable MS_NOSYMFOLLOW) pass through as data, order kept.
        let o = map_options("ro,size=64m,nosymfollow,mode=0755");
        assert_eq!(o.flags, libc::MS_RDONLY);
        assert_eq!(o.data, "size=64m,nosymfollow,mode=0755");
        // Empty list and stray commas: no flags, no data.
        assert_eq!(map_options(""), MountOpts::default());
        assert_eq!(map_options(",,"), MountOpts::default());
    }

    #[test]
    fn mount_parses_list_help_and_a_full_mount() {
        assert_eq!(parse_mount(&[]).unwrap(), MountCmd::List);
        assert_eq!(parse_mount(&s(&["-h"])).unwrap(), MountCmd::Help);
        assert_eq!(parse_mount(&s(&["--help"])).unwrap(), MountCmd::Help);
        // --help wins even in a bad command line.
        assert_eq!(parse_mount(&s(&["--help", "x"])).unwrap(), MountCmd::Help);
        let cmd = parse_mount(&s(&["-t", "tmpfs", "-o", "ro,size=1m", "tmpfs", "/mnt"])).unwrap();
        assert_eq!(
            cmd,
            MountCmd::Mount {
                source: "tmpfs".into(),
                target: "/mnt".into(),
                fstype: Some("tmpfs".into()),
                opts: MountOpts {
                    flags: libc::MS_RDONLY,
                    data: "size=1m".into()
                },
            }
        );
        // Repeated -o lists accumulate.
        let cmd = parse_mount(&s(&["-o", "ro", "-o", "size=1m", "a", "b"])).unwrap();
        match cmd {
            MountCmd::Mount { opts, .. } => {
                assert_eq!(opts.flags, libc::MS_RDONLY);
                assert_eq!(opts.data, "size=1m");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn mount_usage_errors() {
        assert!(parse_mount(&s(&["-t"])).is_err());
        assert!(parse_mount(&s(&["-o"])).is_err());
        assert!(parse_mount(&s(&["-x"])).is_err());
        assert!(parse_mount(&s(&["onlyone"])).is_err());
        assert!(parse_mount(&s(&["a", "b", "c"])).is_err());
        assert!(
            parse_mount(&s(&["-t", "tmpfs"])).is_err(),
            "-t without source/target"
        );
    }

    #[test]
    fn umount_parses_and_refuses() {
        assert_eq!(parse_umount(&s(&["-h"])).unwrap(), UmountCmd::Help);
        assert_eq!(parse_umount(&s(&["--help"])).unwrap(), UmountCmd::Help);
        assert_eq!(
            parse_umount(&s(&["/mnt"])).unwrap(),
            UmountCmd::Umount {
                target: "/mnt".into(),
                detach: false
            }
        );
        assert_eq!(
            parse_umount(&s(&["-l", "/mnt"])).unwrap(),
            UmountCmd::Umount {
                target: "/mnt".into(),
                detach: true
            }
        );
        assert!(parse_umount(&[]).is_err());
        assert!(parse_umount(&s(&["a", "b"])).is_err());
        assert!(parse_umount(&s(&["-x", "/mnt"])).is_err());
    }

    #[test]
    fn mounts_text_reads_the_proc_table() {
        let text = mounts_text().expect("/proc is mounted on any Linux test host");
        assert!(text.contains(" / "), "the root mount is listed: {text:?}");
    }
}
