//! The systemd unit `mw daemon install` writes.
//!
//! One unit, `mw-daemon.service`: by default a **user** unit (the owner's
//! own session manager, no root), with `--system` a system unit for a
//! dedicated box. Its command line is the one `install` was given, so
//! `systemctl cat mw-daemon` shows the whole configuration; secrets (the
//! token PIN, the introspection client's secret) are not on it — they
//! come from an environment file only the owner can read.

use std::path::PathBuf;

/// The unit's name.
pub const UNIT: &str = "mw-daemon.service";

/// Where the unit file goes.
pub fn unit_path(system: bool, var: &dyn Fn(&str) -> Option<String>) -> Result<PathBuf, String> {
    if system {
        return Ok(PathBuf::from("/etc/systemd/system").join(UNIT));
    }
    Ok(config_home(var)?.join("systemd/user").join(UNIT))
}

/// Where the unit reads its secrets from.
pub fn env_path(system: bool, var: &dyn Fn(&str) -> Option<String>) -> Result<PathBuf, String> {
    if system {
        return Ok(PathBuf::from("/etc/mw/daemon.env"));
    }
    Ok(config_home(var)?.join("mw/daemon.env"))
}

fn config_home(var: &dyn Fn(&str) -> Option<String>) -> Result<PathBuf, String> {
    let set = |k: &str| var(k).filter(|v| v.starts_with('/'));
    set("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| set("HOME").map(|h| PathBuf::from(h).join(".config")))
        .ok_or_else(|| {
            "no home directory: set HOME or XDG_CONFIG_HOME, or use --system".to_string()
        })
}

/// One word of an `ExecStart=` line. systemd splits on whitespace, reads
/// `"..."` with C escapes, and expands `%` specifiers and `$VARS`: so a
/// word that is not plain is double-quoted, and `%` and `$` are doubled.
pub fn word(arg: &str) -> String {
    let plain = !arg.is_empty()
        && arg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./:=,@+".contains(c));
    if plain {
        return arg.to_string();
    }
    let mut out = String::from("\"");
    for c in arg.chars() {
        match c {
            '"' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            '%' => out.push_str("%%"),
            '$' => out.push_str("$$"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The unit file: `exe daemon run args...`.
pub fn text(exe: &str, args: &[String], env_file: &str, system: bool) -> String {
    let command: Vec<String> = [exe, "daemon", "run"]
        .into_iter()
        .map(word)
        .chain(args.iter().map(|a| word(a)))
        .collect();
    // A user manager has no network-online.target; the daemon listens on
    // loopback and its bridges retry, so it does not need one.
    let (order, wanted_by) = if system {
        (
            "After=network-online.target\nWants=network-online.target\n",
            "multi-user.target",
        )
    } else {
        ("", "default.target")
    };
    format!(
        "# Written by `mw daemon install`; `mw daemon uninstall` removes it.\n\
         [Unit]\n\
         Description=mw daemon: device bridge and software signer\n\
         Documentation=https://github.com/jvishnefske/middleware/blob/main/docs/home-infra.md\n\
         {order}\n\
         [Service]\n\
         ExecStart={}\n\
         EnvironmentFile=-{}\n\
         Restart=on-failure\n\
         RestartSec=5\n\
         NoNewPrivileges=true\n\
         \n\
         [Install]\n\
         WantedBy={wanted_by}\n",
        command.join(" "),
        word(env_file),
    )
}

/// The `systemctl` words for this kind of unit.
pub fn systemctl(system: bool, words: &[&str]) -> Vec<String> {
    let scope = if system { None } else { Some("--user") };
    scope
        .into_iter()
        .chain(words.iter().copied())
        .map(str::to_string)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_follow_xdg_then_home() {
        let xdg = |k: &str| (k == "XDG_CONFIG_HOME").then(|| "/x".to_string());
        assert_eq!(
            unit_path(false, &xdg).unwrap(),
            PathBuf::from("/x/systemd/user/mw-daemon.service")
        );
        assert_eq!(
            env_path(false, &xdg).unwrap(),
            PathBuf::from("/x/mw/daemon.env")
        );
        // A relative or empty XDG_CONFIG_HOME is not a place: HOME is used.
        let home = |k: &str| match k {
            "HOME" => Some("/home/owner".to_string()),
            "XDG_CONFIG_HOME" => Some("relative".to_string()),
            _ => None,
        };
        assert_eq!(
            unit_path(false, &home).unwrap(),
            PathBuf::from("/home/owner/.config/systemd/user/mw-daemon.service")
        );
        assert_eq!(
            env_path(false, &home).unwrap(),
            PathBuf::from("/home/owner/.config/mw/daemon.env")
        );
        let none = |_: &str| None;
        assert!(
            unit_path(false, &none)
                .unwrap_err()
                .starts_with("no home directory")
        );
        assert!(env_path(false, &none).is_err());
        assert_eq!(
            unit_path(true, &none).unwrap(),
            PathBuf::from("/etc/systemd/system/mw-daemon.service")
        );
        assert_eq!(
            env_path(true, &none).unwrap(),
            PathBuf::from("/etc/mw/daemon.env")
        );
    }

    #[test]
    fn words_survive_systemd() {
        assert_eq!(word("--listen"), "--listen");
        assert_eq!(word("127.0.0.1:18081"), "127.0.0.1:18081");
        assert_eq!(word("owner@home.example"), "owner@home.example");
        assert_eq!(word(""), "\"\"");
        assert_eq!(
            word("gateway --port /dev/ttyACM0"),
            "\"gateway --port /dev/ttyACM0\""
        );
        assert_eq!(word("a\"b\\c"), "\"a\\\"b\\\\c\"");
        assert_eq!(word("100%"), "\"100%%\"");
        assert_eq!(word("$HOME"), "\"$$HOME\"");
        assert_eq!(word("a\nb\tc"), "\"a\\nb\\tc\"");
    }

    #[test]
    fn the_unit_runs_the_same_command_line() {
        let args: Vec<String> = [
            "--owner",
            "owner@home.example",
            "--bridge",
            "gateway --port /dev/ttyACM0",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let user = text(
            "/opt/mw/mw",
            &args,
            "/home/owner/.config/mw/daemon.env",
            false,
        );
        assert!(user.contains("\nExecStart=/opt/mw/mw daemon run --owner owner@home.example --bridge \"gateway --port /dev/ttyACM0\"\n"), "{user}");
        assert!(user.contains("\nEnvironmentFile=-/home/owner/.config/mw/daemon.env\n"));
        assert!(user.contains("\nWantedBy=default.target\n") && !user.contains("network-online"));
        assert!(
            user.contains("\nRestart=on-failure\n") && user.contains("\nNoNewPrivileges=true\n")
        );
        let system = text("/opt/my tools/mw", &[], "/etc/mw/daemon.env", true);
        assert!(
            system.contains("\nExecStart=\"/opt/my tools/mw\" daemon run\n"),
            "{system}"
        );
        assert!(system.contains("\nAfter=network-online.target\nWants=network-online.target\n"));
        assert!(system.contains("\nWantedBy=multi-user.target\n"));
        for unit in [&user, &system] {
            assert!(unit.starts_with("# Written by `mw daemon install`"));
            assert_eq!(
                unit.matches("[Unit]").count()
                    + unit.matches("[Service]").count()
                    + unit.matches("[Install]").count(),
                3
            );
        }
    }

    #[test]
    fn systemctl_is_scoped() {
        assert_eq!(
            systemctl(false, &["daemon-reload"]),
            ["--user", "daemon-reload"]
        );
        assert_eq!(
            systemctl(true, &["enable", "--now", UNIT]),
            ["enable", "--now", "mw-daemon.service"]
        );
    }
}
