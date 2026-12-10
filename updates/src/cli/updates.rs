//! `mw-updates`: the updates channel's server ([`crate::server`]), and
//! the config of its zenohd.
//!
//! ```text
//! mw-updates [serve]
//! mw-updates router-config --server <user> --publishers <u,..> --updaters <u,..> [--dictionary <path>]
//! ```

use std::process::ExitCode;
use std::sync::Arc;

use crate::client::session_config;
use crate::config::{ServerConfig, credentials};
use crate::router::{Users, render};
use crate::server::serve;
use crate::store::Store;

const HELP: &str = "usage:
  mw-updates [serve]
      env: MW_UPDATES_DATA (/data), MW_UPDATES_ROOT_KEY, MW_ZENOH_ROUTER
           (tcp/127.0.0.1:7447), MW_ZENOH_CREDENTIALS
  mw-updates router-config --server <user> --publishers <u,..> --updaters <u,..>
                           [--dictionary /etc/zenoh/auth/dictionary]
";

fn list(s: &str) -> Vec<String> {
    s.split(',')
        .map(|x| x.trim().to_owned())
        .filter(|x| !x.is_empty())
        .collect()
}

fn router_config(args: &[String]) -> Result<String, String> {
    let mut users = Users {
        server: vec![],
        publishers: vec![],
        updaters: vec![],
    };
    let mut dictionary = "/etc/zenoh/auth/dictionary".to_owned();
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        let value = it.next().ok_or(format!("{flag} needs a value"))?;
        match flag.as_str() {
            "--server" => users.server = list(value),
            "--publishers" => users.publishers = list(value),
            "--updaters" => users.updaters = list(value),
            "--dictionary" => dictionary = value.clone(),
            _ => return Err(format!("unknown flag {flag}")),
        }
    }
    if users.server.is_empty() {
        return Err("--server is required".into());
    }
    Ok(render(&users, &dictionary))
}

/// `mw-updates`' entry: argv after the program name, the process's exit
/// code. `-h`/`--help` as the first argument prints [`HELP`] to stdout
/// and succeeds; everything else is the binary's behavior unchanged.
pub fn updates_cli_main(args: Vec<String>) -> ExitCode {
    match args.first().map(String::as_str) {
        Some("router-config") => {
            return match router_config(&args[1..]) {
                Ok(c) => {
                    print!("{c}");
                    ExitCode::SUCCESS
                }
                Err(e) => {
                    eprintln!("mw-updates: {e}\n\n{HELP}");
                    ExitCode::from(2)
                }
            };
        }
        None | Some("serve") => {}
        Some("-h" | "--help") => {
            print!("{HELP}");
            return ExitCode::SUCCESS;
        }
        Some(other) => {
            eprintln!("mw-updates: unknown command {other}\n\n{HELP}");
            return ExitCode::from(2);
        }
    }
    super::runtime().block_on(serve_cmd())
}

/// `serve`: the store over a Zenoh session, until the session ends.
async fn serve_cmd() -> ExitCode {
    let env = |k: &str| std::env::var(k).ok();
    let (cfg, creds) = match ServerConfig::from_env(&env)
        .and_then(|c| Ok((c, credentials(&env, &|p| std::fs::read_to_string(p))?)))
    {
        Ok(x) => x,
        Err(e) => {
            eprintln!("mw-updates: {e}");
            return ExitCode::from(2);
        }
    };
    let store = match Store::open(&cfg.data, cfg.root) {
        Ok(s) => Arc::new(s),
        Err(e) => {
            eprintln!("mw-updates: {}: {e}", cfg.data.display());
            return ExitCode::FAILURE;
        }
    };
    let session = match session_config(&cfg.router, creds.as_ref()) {
        Ok(c) => zenoh::open(c).await,
        Err(e) => {
            eprintln!("mw-updates: {e}");
            return ExitCode::FAILURE;
        }
    };
    let session = match session {
        Ok(s) => s,
        Err(e) => {
            eprintln!("mw-updates: zenoh {}: {e}", cfg.router);
            return ExitCode::FAILURE;
        }
    };
    eprintln!(
        "mw-updates: store {}, router {}",
        cfg.data.display(),
        cfg.router
    );
    match serve(session, store).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("mw-updates: {e}");
            ExitCode::FAILURE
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
    fn router_config_requires_server_and_knows_its_flags() {
        let ok = router_config(&v(&[
            "--server",
            "srv",
            "--publishers",
            " a , b ",
            "--updaters",
            "",
        ]))
        .unwrap();
        assert!(ok.contains("srv") && ok.contains('a') && ok.contains('b'));
        assert!(router_config(&v(&[])).unwrap_err().contains("--server"));
        assert!(
            router_config(&v(&["--bogus", "x"]))
                .unwrap_err()
                .contains("unknown flag --bogus")
        );
        assert!(
            router_config(&v(&["--server"]))
                .unwrap_err()
                .contains("--server needs a value")
        );
    }

    #[test]
    fn help_names_the_commands_and_the_environment() {
        assert!(HELP.starts_with("usage:"));
        for name in [
            "serve",
            "router-config",
            "MW_UPDATES_DATA",
            "MW_UPDATES_ROOT_KEY",
            "MW_ZENOH_ROUTER",
            "MW_ZENOH_CREDENTIALS",
        ] {
            assert!(HELP.contains(name), "{name}");
        }
    }
}
