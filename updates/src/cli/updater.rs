//! `mw-updater`: pulls releases from the updates channel into the serial
//! devices it is given ([`crate::run`]). Settings are environment
//! variables ([`crate::config`]); a pass runs at start, every
//! `MW_UPDATES_POLL` seconds, and whenever a release is published on the
//! channel.

use std::process::ExitCode;
use std::time::Duration;

use crate::client::Client;
use crate::config::{UpdaterConfig, credentials};
use crate::run::{FW_COME_BACK, pass};
use crate::updater::Opener;
use mwctl::device::Device;
use mwctl::error::Error;
use mwctl::link::{Link, Timeouts};
use mwctl::port::SerialTransport;

/// The environment [`UpdaterConfig::from_env`] and the entry itself read,
/// shown on `-h`/`--help`: the binary takes no arguments.
const HELP: &str = "usage: mw-updater
  No arguments; the settings are environment variables (crate mw_updates, module config):
    MW_UPDATES_HOST        the channel's host, e.g. updates.example.com: wss://<host>/zenoh
    MW_UPDATES_ADDR        ip:port to dial instead of resolving the host
    MW_UPDATES_ENDPOINT    a Zenoh locator to connect to directly instead of the host
    MW_UPDATES_CHANNEL     the channel (stable)
    MW_UPDATES_ROOT_KEY    the root public key, hex; required
    MW_ZENOH_CREDENTIALS   a file holding one line <user>:<password>
    MW_UPDATER_DEVICES     serial ports, comma-separated; required
    MW_UPDATER_BAUD        their baud rate (115200)
    MW_UPDATES_POLL        seconds between passes (3600)
    MW_UPDATER_NODE        the status name (the credentials' user, else /etc/hostname)
";

/// What the argument vector asks for. Pure, so the gate has a unit test.
#[derive(Debug, PartialEq, Eq)]
enum Invocation {
    /// `-h` or `--help` first: print [`HELP`], succeed.
    Help,
    /// No arguments: run.
    Run,
    /// Anything else, refused: the settings are the environment, and an
    /// argument that is accepted and ignored means values nobody chose.
    Rejected(String),
}

fn invocation(args: &[String]) -> Invocation {
    match args.first().map(String::as_str) {
        Some("-h" | "--help") => Invocation::Help,
        Some(other) => Invocation::Rejected(other.to_owned()),
        None => Invocation::Run,
    }
}

/// `mw-updater`'s entry: argv after the program name, the process's exit
/// code.
pub fn updater_cli_main(args: Vec<String>) -> ExitCode {
    match invocation(&args) {
        Invocation::Help => {
            print!("{HELP}");
            ExitCode::SUCCESS
        }
        Invocation::Rejected(arg) => {
            eprintln!("mw-updater: unexpected argument {arg}\n\n{HELP}");
            ExitCode::from(2)
        }
        Invocation::Run => super::runtime().block_on(run()),
    }
}

/// A serial port, opened afresh for every use (it may come and go with
/// the board's resets).
struct Serial {
    path: String,
    baud: u32,
}

impl Opener for Serial {
    type Link = Link<SerialTransport>;

    fn open(&mut self) -> Result<Device<Self::Link>, Error> {
        let t = SerialTransport::open(&self.path, self.baud)?;
        Ok(Device::new(Link::new(t, Timeouts::default())))
    }
}

fn log(line: &str) {
    eprintln!("mw-updater: {line}");
}

async fn run() -> ExitCode {
    let env = |k: &str| std::env::var(k).ok();
    let hostname = tokio::fs::read_to_string("/etc/hostname")
        .await
        .unwrap_or_default();
    let cfg = match UpdaterConfig::from_env(&env, &hostname) {
        Ok(c) => c,
        Err(e) => {
            log(&e.to_string());
            return ExitCode::from(2);
        }
    };
    let creds = match credentials(&env, &|p| std::fs::read_to_string(p)) {
        Ok(c) => c,
        Err(e) => {
            log(&e.to_string());
            return ExitCode::from(2);
        }
    };
    // The router lets an updater report only under its own username.
    let node = match (&creds, env("MW_UPDATER_NODE")) {
        (Some((user, _)), None) => user.clone(),
        _ => cfg.node.clone(),
    };
    let mut devices: Vec<(String, Serial)> = cfg
        .devices
        .iter()
        .map(|p| {
            (
                p.clone(),
                Serial {
                    path: p.clone(),
                    baud: cfg.baud,
                },
            )
        })
        .collect();
    log(&format!(
        "channel {}, {} device(s), every {} s",
        cfg.channel,
        devices.len(),
        cfg.poll.as_secs()
    ));
    loop {
        let client = match Client::connect(&cfg.route, creds.as_ref()).await {
            Ok(c) => c,
            Err(e) => {
                log(&format!("connect: {e}; retrying in 30 s"));
                tokio::time::sleep(Duration::from_secs(30)).await;
                continue;
            }
        };
        let watch = match client.watch(&cfg.channel).await {
            Ok(w) => w,
            Err(e) => {
                log(&format!("watch: {e}; retrying in 30 s"));
                tokio::time::sleep(Duration::from_secs(30)).await;
                continue;
            }
        };
        loop {
            for r in pass(
                &client,
                &cfg.channel,
                &cfg.root,
                &mut devices,
                &node,
                FW_COME_BACK,
            )
            .await
            {
                let version = r.version.map(|v| format!(" {v}")).unwrap_or_default();
                log(&format!("{} {}{version}: {}", r.device, r.kind, r.result));
            }
            tokio::select! {
                _ = tokio::time::sleep(cfg.poll) => {}
                s = watch.recv_async() => {
                    if s.is_err() {
                        break;
                    }
                    // Let a burst of publishes settle into one pass.
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    while watch.try_recv().ok().flatten().is_some() {}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(args: &[&str]) -> Vec<String> {
        args.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn only_help_or_nothing_is_accepted() {
        assert_eq!(invocation(&v(&[])), Invocation::Run);
        assert_eq!(invocation(&v(&["-h"])), Invocation::Help);
        assert_eq!(invocation(&v(&["--help"])), Invocation::Help);
        assert_eq!(
            invocation(&v(&["--poll", "60"])),
            Invocation::Rejected("--poll".into())
        );
        assert_eq!(
            invocation(&v(&["serve", "--help"])),
            Invocation::Rejected("serve".into())
        );
    }

    #[test]
    fn help_names_every_variable_the_config_reads() {
        assert!(HELP.starts_with("usage:"));
        for var in [
            "MW_UPDATES_HOST",
            "MW_UPDATES_ADDR",
            "MW_UPDATES_ENDPOINT",
            "MW_UPDATES_CHANNEL",
            "MW_UPDATES_ROOT_KEY",
            "MW_ZENOH_CREDENTIALS",
            "MW_UPDATER_DEVICES",
            "MW_UPDATER_BAUD",
            "MW_UPDATES_POLL",
            "MW_UPDATER_NODE",
        ] {
            assert!(HELP.contains(var), "{var}");
        }
    }
}
