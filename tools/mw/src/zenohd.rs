//! `mw zenohd`: a Zenoh router in this process.
//!
//! The pinned upstream zenohd is its own cargo workspace
//! (nix/linux-none.nix builds it for the cluster image), so it cannot be
//! linked in here. A router-mode session of the same zenoh version the
//! workspace pins covers the LAN case: listen endpoints on the command
//! line, or a full JSON5 config file. Plugins of the standalone zenohd
//! (REST, storages) are not loaded.

use std::process::ExitCode;

/// Usage text.
pub const HELP: &str = "\
mw zenohd - a Zenoh router in this process

USAGE:
    mw zenohd [-l <ENDPOINT>]... [-c <FILE>]

OPTIONS:
    -l, --listen <ENDPOINT>   listen endpoint, repeatable
                              [default: tcp/[::]:7447 when no config file]
    -c, --config <FILE>       a zenoh JSON5 config file, applied first;
                              -l endpoints replace its listen list
    -h, --help                print this help

The router runs until the process is stopped. The standalone zenohd's
plugins (REST, storages) are not available here; the flake's `zenohd`
package and `localhost/mw/zenohd` image carry the real one.
";

/// What the arguments ask for (pure; the session comes later).
#[derive(Debug, PartialEq, Eq)]
enum Parsed {
    /// Print [`HELP`].
    Help,
    /// Run a router.
    Run {
        /// `-l` endpoints, in order.
        listen: Vec<String>,
        /// `-c` config file, when given.
        config: Option<String>,
    },
}

/// Parses the arguments after `mw zenohd`.
fn parse(args: &[String]) -> Result<Parsed, String> {
    let mut listen = Vec::new();
    let mut config = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "-h" | "--help" => return Ok(Parsed::Help),
            "-l" | "--listen" => {
                let v = it.next().ok_or_else(|| format!("{a} needs an endpoint"))?;
                listen.push(v.clone());
            }
            "-c" | "--config" => {
                let v = it.next().ok_or_else(|| format!("{a} needs a file"))?;
                if config.replace(v.clone()).is_some() {
                    return Err(format!("{a} given twice"));
                }
            }
            other => return Err(format!("unknown argument '{other}'")),
        }
    }
    Ok(Parsed::Run { listen, config })
}

/// The endpoints as a JSON array for `listen/endpoints`.
fn json_endpoints(listen: &[String]) -> Result<String, String> {
    let mut parts = Vec::with_capacity(listen.len());
    for e in listen {
        // Endpoints are locator syntax (proto/address); a quote or
        // backslash cannot be part of one and would break the JSON below.
        if e.contains(['"', '\\']) {
            return Err(format!("endpoint '{e}' contains a quote or backslash"));
        }
        parts.push(format!("\"{e}\""));
    }
    Ok(format!("[{}]", parts.join(",")))
}

/// Opens the router and parks forever; returns only on failure.
fn serve(listen: Vec<String>, config_path: Option<String>) -> Result<(), String> {
    use zenoh::Wait as _;
    let mut config = match &config_path {
        Some(p) => zenoh::Config::from_file(p).map_err(|e| format!("config {p}: {e}"))?,
        None => zenoh::Config::default(),
    };
    let set = |c: &mut zenoh::Config, k: &str, v: &str| {
        c.insert_json5(k, v).map_err(|e| format!("{k}: {e}"))
    };
    set(&mut config, "mode", r#""router""#)?;
    if !listen.is_empty() {
        set(&mut config, "listen/endpoints", &json_endpoints(&listen)?)?;
    } else if config_path.is_none() {
        set(&mut config, "listen/endpoints", r#"["tcp/[::]:7447"]"#)?;
    }
    let session = zenoh::open(config).wait().map_err(|e| e.to_string())?;
    // The line a caller (or a test) waits for before connecting.
    println!("mw zenohd: router {} up", session.zid());
    for e in &listen {
        println!("mw zenohd: listening on {e}");
    }
    loop {
        std::thread::park();
    }
}

/// The `mw zenohd` entry: the arguments after the command.
pub fn cli_main(args: Vec<String>) -> ExitCode {
    let (listen, config) = match parse(&args) {
        Ok(Parsed::Help) => {
            print!("{HELP}");
            return ExitCode::SUCCESS;
        }
        Ok(Parsed::Run { listen, config }) => (listen, config),
        Err(e) => {
            eprintln!("mw zenohd: {e}\n\n{HELP}");
            return ExitCode::from(2);
        }
    };
    // Zenoh's config handling measures the running thread's stack, which
    // the main thread of a *-linux-none binary cannot provide (design.md
    // MS57, as in posix-node and the gateway): run on a spawned thread.
    let worker = std::thread::spawn(move || serve(listen, config));
    match worker.join() {
        Ok(Ok(())) => ExitCode::SUCCESS,
        Ok(Err(e)) => {
            eprintln!("mw zenohd: {e}");
            ExitCode::from(1)
        }
        Err(_) => {
            eprintln!("mw zenohd: the router thread panicked");
            ExitCode::from(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(args: &[&str]) -> Vec<String> {
        args.iter().map(|a| (*a).to_owned()).collect()
    }

    #[test]
    fn parse_help_run_and_errors() {
        assert_eq!(parse(&s(&["--help"])), Ok(Parsed::Help));
        assert_eq!(parse(&s(&["-h"])), Ok(Parsed::Help));
        assert_eq!(
            parse(&s(&["-l", "tcp/127.0.0.1:7447", "-c", "f.json5"])),
            Ok(Parsed::Run {
                listen: vec!["tcp/127.0.0.1:7447".into()],
                config: Some("f.json5".into()),
            })
        );
        assert_eq!(
            parse(&s(&[])),
            Ok(Parsed::Run {
                listen: vec![],
                config: None
            })
        );
        assert!(parse(&s(&["-l"])).is_err());
        assert!(parse(&s(&["-c"])).is_err());
        assert!(parse(&s(&["-c", "a", "--config", "b"])).is_err());
        assert!(parse(&s(&["--bogus"])).is_err());
        assert!(parse(&s(&["positional"])).is_err());
    }

    #[test]
    fn endpoints_become_a_json_array() {
        assert_eq!(
            json_endpoints(&s(&["tcp/[::]:7447", "udp/0.0.0.0:7447"])),
            Ok(r#"["tcp/[::]:7447","udp/0.0.0.0:7447"]"#.into())
        );
        assert!(json_endpoints(&s(&["tcp/\"x"])).is_err());
    }

    #[test]
    fn a_bad_config_file_fails_cleanly() {
        // Through serve() so the error path (not the park loop) runs.
        let err = serve(vec![], Some("/nonexistent/zenohd.json5".into())).unwrap_err();
        assert!(err.contains("/nonexistent/zenohd.json5"), "{err}");
    }
}
