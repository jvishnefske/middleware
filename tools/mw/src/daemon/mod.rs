//! `mw daemon`: the home server — device bridge and software signer in
//! one process under one systemd unit.
//!
//! * [`unit`] — the unit `install` writes (a user unit by default).
//! * [`bridge`] — the bridges it keeps running (this executable's own
//!   `gateway`, `wsgw`, `zenohd`, `node`).
//! * [`enroll`] — the enrolment API a node provisions to, for one owner.
//! * [`signer`] — an external issuer that vouches for the owner's token,
//!   and the issuing CA on a PKCS#11 token that signs.
//! * [`issuer`] — the built-in issuer when there is no external one: a
//!   device grant the owner approves with a passkey. No passwords.
//! * [`http`] — the small HTTP server under the API.

pub mod bridge;
pub mod enroll;
pub mod http;
pub mod issuer;
pub mod signer;
pub mod unit;

use crate::fleet::run::{Cmd, Runner, System, self_exe};
use crate::fleet::settings::url_ok;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;

/// Usage text.
pub const HELP: &str = "\
mw daemon - the home server: device bridge and software signer, one unit

USAGE:
    mw daemon install [--system] [-n] [RUN OPTIONS]
    mw daemon uninstall [--system] [-n]
    mw daemon status [--system]
    mw daemon run [RUN OPTIONS]

COMMANDS:
    install     Write the systemd unit mw-daemon.service and start it now
                and at every login (with --system: at boot). The unit runs
                `mw daemon run` with the RUN OPTIONS given here.
    uninstall   Stop the unit and remove it.
    status      `systemctl status` of the unit.
    run         The daemon itself, in the foreground: what the unit runs.

RUN OPTIONS:
    --bridge '<APPLET> [ARGS]...'
                       keep one of this executable's bridges running:
                       gateway (USB/serial to Zenoh), wsgw (WebSocket to
                       Zenoh), zenohd (a router) or node. Repeatable.
                       Words split at spaces; there is no quoting.
    --owner <EMAIL>    the one user who may enrol nodes: turns on the
                       signer (the enrolment API, POST /api/enroll)
    --issuer <URL>     an external OIDC issuer that vouches for the owner's
                       token (e.g. a Keycloak realm). Without it the daemon
                       is its own issuer: `mw ctl auth login` is approved
                       in a browser with a passkey; there are no passwords
    --url <URL>        built-in issuer: the URL the owner's browser and
                       `mw ctl` reach this server at (the passkey is bound
                       to it) [default: http://localhost:<port>]
    --state <FILE>     built-in issuer: where the passkey's public key is
                       kept [default: $XDG_STATE_HOME/mw/passkeys.json]
    --ca <FILE>        the issuing CA's certificate: the certificate of the
                       key --key names
    --root <FILE>      the root's certificate when the issuing CA is not
                       self-signed; nodes are given both
    --key <LABEL>      the issuing CA key's label on the PKCS#11 token
                       [default: mw-zenoh-ca]
    --listen <ADDR>    where the enrolment API listens; loopback only
                       [default: 127.0.0.1:18081]

OPTIONS:
    --system           a system unit (/etc/systemd/system; needs root)
                       instead of the owner's user unit
    -n, --dry-run      print the unit and the commands; change nothing
    -h, --help         print this help

ENVIRONMENT (the unit reads them from its environment file, mode 0600:
~/.config/mw/daemon.env, with --system /etc/mw/daemon.env):
    MW_DAEMON_CLIENT   <id>:<secret> of the OAuth client that may
                       introspect tokens: required with --issuer; with the
                       built-in issuer it is what another service (wsgw)
                       must present to ask. Never on the command line
    PKCS11_MODULE, PKCS11_TOKEN, MW_PKI_PIN
                       the token that holds the issuing CA key, as
                       `mw pki` reads them
    MW_SELF            the mw executable to run bridges and `pki` with
                       [default: this one]

The signer holds only an issuing CA, on a PKCS#11 token (SoftHSM, a TPM,
an HSM); the root stays offline (docs/pki-three-layer.md). The API is
plain HTTP on loopback: for nodes elsewhere on the LAN put a TLS
terminator in front of it. One owner, no groups (docs/home-infra.md).

With the built-in issuer, sign in with
    MW_AUTH_ISSUER=<url>/realms/home mw ctl auth login
The first time, the page asks for a one-time setup code from the daemon's
log (`journalctl --user -u mw-daemon`) and enrols the owner's passkey.
";

/// The signer's settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignerArgs {
    pub owner: String,
    /// The external issuer; `None` is the built-in one.
    pub issuer: Option<String>,
    /// Built-in issuer: the URL it is reached at.
    pub url: Option<String>,
    /// Built-in issuer: the passkey file.
    pub state: Option<PathBuf>,
    pub ca: PathBuf,
    pub root: Option<PathBuf>,
    pub key: String,
    pub listen: SocketAddr,
}

/// What `mw daemon run` runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunArgs {
    pub signer: Option<SignerArgs>,
    pub bridges: Vec<Vec<String>>,
}

/// One parsed invocation.
#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Help,
    Run(RunArgs),
    /// `args` are the RUN OPTIONS as given, for the unit's command line.
    Install {
        system: bool,
        dry_run: bool,
        args: Vec<String>,
    },
    Uninstall {
        system: bool,
        dry_run: bool,
    },
    Status {
        system: bool,
    },
}

/// The default listen address.
pub const LISTEN: &str = "127.0.0.1:18081";
/// The default CA key label (the one `scripts/zenoh-pki.sh` makes).
pub const KEY: &str = "mw-zenoh-ca";

/// Parses the RUN OPTIONS. `absolute` (for `install`) requires file paths
/// that mean the same wherever the unit runs.
pub fn parse_run(
    args: &[String],
    var: &dyn Fn(&str) -> Option<String>,
    absolute: bool,
) -> Result<RunArgs, String> {
    let (mut owner, mut issuer, mut ca, mut root, mut key, mut listen) =
        (None, None, None, None, None, None);
    let (mut url, mut state) = (None, None);
    let mut bridges = Vec::new();
    let mut it = args.iter().map(String::as_str);
    while let Some(arg) = it.next() {
        let mut value = |what: &str| {
            it.next()
                .map(str::to_string)
                .ok_or_else(|| format!("{arg} needs {what}"))
        };
        match arg {
            "--bridge" => bridges.push(bridge::parse(&value("an applet and its arguments")?)?),
            "--owner" => owner = Some(value("an email address")?),
            "--issuer" => issuer = Some(value("a URL")?),
            "--url" => url = Some(value("a URL")?),
            "--state" => state = Some(value("a file")?),
            "--ca" => ca = Some(value("a certificate file")?),
            "--root" => root = Some(value("a certificate file")?),
            "--key" => key = Some(value("a key label")?),
            "--listen" => listen = Some(value("an address")?),
            other => return Err(format!("unknown option '{other}'")),
        }
    }
    let signer_words = [
        ("--issuer", issuer.is_some()),
        ("--url", url.is_some()),
        ("--state", state.is_some()),
        ("--ca", ca.is_some()),
        ("--root", root.is_some()),
        ("--key", key.is_some()),
        ("--listen", listen.is_some()),
    ];
    let signer = match owner {
        None => {
            if let Some((word, _)) = signer_words.iter().find(|(_, given)| *given) {
                return Err(format!(
                    "{word} is the signer's: name its one user with --owner too"
                ));
            }
            None
        }
        Some(owner) => {
            if !owner.contains('@') || owner.contains(char::is_whitespace) {
                return Err(format!("--owner {owner}: not an email address"));
            }
            match &issuer {
                Some(issuer) if !url_ok(issuer) => {
                    return Err(format!(
                        "--issuer {issuer}: must be https, or http to this machine"
                    ));
                }
                Some(_) if url.is_some() || state.is_some() => {
                    return Err(
                        "--url and --state are the built-in issuer's: leave them out with --issuer"
                            .into(),
                    );
                }
                _ => {}
            }
            if let Some(u) = &url
                && (!url_ok(u)
                    || u.split_once("://")
                        .is_some_and(|(_, rest)| rest.trim_end_matches('/').contains('/')))
            {
                return Err(format!(
                    "--url {u}: must be https://host[:port], or http to this machine, without a path"
                ));
            }
            let state = match state {
                Some(f) => Some(PathBuf::from(f)),
                None if issuer.is_none() => Some(issuer::store_path(var).ok_or(
                    "no place for the passkey file: set HOME or XDG_STATE_HOME, or pass --state",
                )?),
                None => None,
            };
            let ca =
                PathBuf::from(ca.ok_or("the signer needs the issuing CA's certificate: --ca")?);
            let root = root.map(PathBuf::from);
            if absolute
                && let Some(p) = [Some(&ca), root.as_ref(), state.as_ref()]
                    .into_iter()
                    .flatten()
                    .find(|p| !p.is_absolute())
            {
                return Err(format!("{}: the unit needs an absolute path", p.display()));
            }
            let text = listen.unwrap_or_else(|| LISTEN.into());
            let listen: SocketAddr = text
                .parse()
                .map_err(|_| format!("--listen {text}: not an address (IP:PORT)"))?;
            if !listen.ip().is_loopback() {
                return Err(format!(
                    "--listen {text}: loopback only. The API is plain HTTP and carries the owner's token: \
                     for the LAN, put a TLS terminator in front of it"
                ));
            }
            Some(SignerArgs {
                owner,
                issuer: issuer.map(|i| i.trim_end_matches('/').to_string()),
                url: url.map(|u| u.trim_end_matches('/').to_string()),
                state,
                ca,
                root,
                key: key.unwrap_or_else(|| KEY.into()),
                listen,
            })
        }
    };
    if signer.is_none() && bridges.is_empty() {
        return Err("nothing to run: give --bridge, or --owner for the signer".into());
    }
    Ok(RunArgs { signer, bridges })
}

/// Parses the arguments after `mw daemon`.
pub fn parse(args: &[String], var: &dyn Fn(&str) -> Option<String>) -> Result<Command, String> {
    let Some((sub, rest)) = args.split_first() else {
        return Err("no command given".into());
    };
    if matches!(sub.as_str(), "-h" | "--help" | "help")
        || rest.iter().any(|a| a == "-h" || a == "--help")
    {
        return Ok(Command::Help);
    }
    let (mut system, mut dry_run) = (false, false);
    let mut run_args = Vec::new();
    for arg in rest {
        match arg.as_str() {
            "--system" if sub != "run" => system = true,
            "-n" | "--dry-run" if matches!(sub.as_str(), "install" | "uninstall") => dry_run = true,
            _ => run_args.push(arg.clone()),
        }
    }
    let none_left = |what: &str| match run_args.first() {
        None => Ok(()),
        Some(extra) => Err(format!("{extra} is not an option of `mw daemon {what}`")),
    };
    match sub.as_str() {
        "run" => Ok(Command::Run(parse_run(&run_args, var, false)?)),
        "install" => {
            parse_run(&run_args, var, true)?;
            Ok(Command::Install {
                system,
                dry_run,
                args: run_args,
            })
        }
        "uninstall" => none_left("uninstall").map(|()| Command::Uninstall { system, dry_run }),
        "status" => none_left("status").map(|()| Command::Status { system }),
        other => Err(format!("unknown command '{other}'")),
    }
}

/// Everything `mw daemon` touches outside its own logic.
pub struct Deps<'a> {
    pub var: &'a dyn Fn(&str) -> Option<String>,
    pub run: &'a mut dyn Runner,
    pub out: &'a mut dyn FnMut(String),
    pub err: &'a mut dyn FnMut(String),
    /// The daemon itself; returns when it ends.
    pub serve: &'a mut dyn FnMut(&RunArgs) -> u8,
}

fn systemctl(d: &mut Deps<'_>, system: bool, words: &[&str], dry_run: bool) -> Result<(), String> {
    let cmd = Cmd::new("systemctl", unit::systemctl(system, words));
    if dry_run {
        (d.out)(format!("would run: {}", cmd.line()));
        return Ok(());
    }
    let done = d.run.capture(&cmd, None)?;
    if done.code != 0 {
        return Err(format!(
            "{}: status {}: {}",
            cmd.line(),
            done.code,
            done.why()
        ));
    }
    Ok(())
}

fn install(d: &mut Deps<'_>, system: bool, dry_run: bool, args: &[String]) -> Result<(), String> {
    let exe = self_exe(d.var);
    if !exe.starts_with('/') {
        return Err(format!(
            "{exe}: the unit needs the executable's absolute path (MW_SELF)"
        ));
    }
    let path = unit::unit_path(system, d.var)?;
    let env_file = unit::env_path(system, d.var)?;
    let text = unit::text(&exe, args, &env_file.display().to_string(), system);
    if dry_run {
        (d.out)(format!("would write {}:", path.display()));
        (d.out)(text.trim_end().to_string());
    } else {
        let dir = path.parent().unwrap_or(&path);
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        std::fs::write(&path, &text).map_err(|e| format!("{}: {e}", path.display()))?;
        (d.out)(format!("wrote {}", path.display()));
    }
    systemctl(d, system, &["daemon-reload"], dry_run)?;
    systemctl(d, system, &["enable", "--now", unit::UNIT], dry_run)?;
    if dry_run {
        return Ok(());
    }
    (d.out)(format!(
        "{} is enabled and started; `mw daemon status` shows it",
        unit::UNIT
    ));
    (d.out)(format!(
        "secrets (MW_DAEMON_CLIENT, MW_PKI_PIN, PKCS11_MODULE, PKCS11_TOKEN) go in {}, mode 0600",
        env_file.display()
    ));
    if !system {
        (d.out)("to keep it running while you are logged out: loginctl enable-linger".into());
    }
    Ok(())
}

fn uninstall(d: &mut Deps<'_>, system: bool, dry_run: bool) -> Result<(), String> {
    let path = unit::unit_path(system, d.var)?;
    if !path.exists() {
        (d.out)(format!(
            "{} is not installed ({} is not there)",
            unit::UNIT,
            path.display()
        ));
        return Ok(());
    }
    systemctl(d, system, &["disable", "--now", unit::UNIT], dry_run)?;
    if dry_run {
        (d.out)(format!("would remove {}", path.display()));
    } else {
        std::fs::remove_file(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        (d.out)(format!("removed {}", path.display()));
    }
    systemctl(d, system, &["daemon-reload"], dry_run)
}

/// Runs `mw daemon ARGS`; the exit status.
pub fn run(args: &[String], d: &mut Deps<'_>) -> u8 {
    let command = match parse(args, d.var) {
        Ok(c) => c,
        Err(e) => {
            (d.err)(format!("mw daemon: {e}\n\n{HELP}"));
            return 2;
        }
    };
    let done = match command {
        Command::Help => {
            (d.out)(HELP.trim_end().to_string());
            Ok(())
        }
        Command::Run(a) => return (d.serve)(&a),
        Command::Install {
            system,
            dry_run,
            args,
        } => install(d, system, dry_run, &args),
        Command::Uninstall { system, dry_run } => uninstall(d, system, dry_run),
        Command::Status { system } => {
            let cmd = Cmd::new(
                "systemctl",
                unit::systemctl(system, &["status", "--no-pager", unit::UNIT]),
            );
            match d.run.run(&cmd) {
                Ok(code) => return u8::try_from(code).unwrap_or(1),
                Err(e) => Err(e),
            }
        }
    };
    match done {
        Ok(()) => 0,
        Err(e) => {
            (d.err)(format!("mw daemon: {e}"));
            1
        }
    }
}

/// Seconds since the Unix epoch.
fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The daemon: the enrolment API when there is a signer, and every
/// bridge, until the process is stopped. Returns only on a start-up error.
pub fn serve(
    a: &RunArgs,
    var: &dyn Fn(&str) -> Option<String>,
    log: &(dyn Fn(String) + Sync),
) -> u8 {
    let mw = self_exe(var);
    let began = std::time::Instant::now();
    let now = move || began.elapsed().as_secs();
    let random = |buf: &mut [u8]| getrandom::fill(buf).expect("the system's random source");
    // Everything that can be wrong is found before anything is started.
    let api = match &a.signer {
        None => None,
        Some(s) => {
            let client = var("MW_DAEMON_CLIENT").as_deref().and_then(signer::client);
            if s.issuer.is_some() && client.is_none() {
                log("MW_DAEMON_CLIENT is not set to <id>:<secret>: the client that may introspect tokens at the issuer".into());
                return 2;
            }
            let pki = signer::Pki {
                mw: mw.clone(),
                key: s.key.clone(),
                ca: s.ca.clone(),
                root: s.root.clone(),
                tmp: std::env::temp_dir(),
                lock: Mutex::new(()),
            };
            if let Err(e) = pki.chain() {
                log(e);
                return 2;
            }
            let listener = match std::net::TcpListener::bind(s.listen) {
                Ok(l) => l,
                Err(e) => {
                    log(format!("{}: {e}", s.listen));
                    return 2;
                }
            };
            let port = listener.local_addr().map_or(s.listen.port(), |a| a.port());
            let url = s
                .url
                .clone()
                .unwrap_or_else(|| format!("http://localhost:{port}"));
            let store = s.state.clone().map(issuer::FileStore);
            Some((s, pki, client, listener, url, store))
        }
    };
    // The built-in issuer reads its passkey file before a bridge starts.
    let own = match &api {
        Some((s, _, client, _, url, Some(store))) if s.issuer.is_none() => {
            match issuer::Issuer::open(
                url,
                &s.owner,
                client.clone(),
                store,
                log,
                &unix_now,
                &random,
            ) {
                Ok(i) => Some(i),
                Err(e) => {
                    log(e);
                    return 2;
                }
            }
        }
        _ => None,
    };
    std::thread::scope(|scope| {
        for words in &a.bridges {
            let mw = &mw;
            scope.spawn(move || {
                bridge::supervise(
                    &words[0],
                    &mut || bridge::run_child(mw, words),
                    &mut |d| std::thread::sleep(d),
                    log,
                    None,
                );
            });
        }
        let Some((s, pki, client, listener, ..)) = &api else {
            return;
        };
        let at = listener
            .local_addr()
            .map_or_else(|_| s.listen.to_string(), |a| a.to_string());
        let stop = AtomicBool::new(false);
        let listening = format!(
            "the enrolment API listens on {at}; {} may enrol nodes",
            s.owner
        );
        match (&own, &s.issuer) {
            (Some(own), _) => {
                let enrol = enroll::Enrol::new(&own.issuer(), &s.owner, own, pki, log, &now);
                log(listening);
                log(format!(
                    "its own issuer, no passwords: MW_AUTH_ISSUER={} mw ctl auth login",
                    own.issuer()
                ));
                http::serve(
                    listener,
                    &|req| own.handle(req).unwrap_or_else(|| enrol.handle(req)),
                    &stop,
                );
            }
            (None, Some(external)) => {
                let (client_id, secret) = client.clone().unwrap_or_default();
                let journal = |l: String| eprintln!("mw daemon: {l}");
                let asker = signer::Issuer {
                    url: external.clone(),
                    client_id,
                    secret,
                    log: Box::new(journal),
                };
                let enrol = enroll::Enrol::new(external, &s.owner, &asker, pki, log, &now);
                log(listening);
                http::serve(listener, &|req| enrol.handle(req), &stop);
            }
            // parse_run gives the built-in issuer a passkey file.
            (None, None) => log("the signer has no issuer".into()),
        }
    });
    0
}

/// The `mw daemon` entry: the arguments after the command name.
pub fn cli_main(args: Vec<String>) -> ExitCode {
    let var = |k: &str| std::env::var(k).ok();
    let mut deps = Deps {
        var: &var,
        run: &mut System,
        out: &mut |l| println!("{l}"),
        err: &mut |l| eprintln!("{l}"),
        serve: &mut |a| serve(a, &var, &|l| eprintln!("mw daemon: {l}")),
    };
    ExitCode::from(run(&args, &mut deps))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fleet::run::fake::Fake;

    fn args(words: &[&str]) -> Vec<String> {
        words.iter().map(|s| s.to_string()).collect()
    }

    fn no_env(_: &str) -> Option<String> {
        None
    }

    const SIGNER: &[&str] = &[
        "--owner",
        "owner@home.example",
        "--issuer",
        "https://id.home.example/realms/home/",
        "--ca",
        "/pki/issuing.crt",
    ];

    #[test]
    fn run_options_parse() {
        let a = parse_run(
            &args(&[
                "--bridge",
                "gateway --port /dev/ttyACM0",
                "--bridge",
                "zenohd",
            ]),
            &no_env,
            false,
        )
        .unwrap();
        assert_eq!(a.signer, None);
        assert_eq!(
            a.bridges,
            [
                args(&["gateway", "--port", "/dev/ttyACM0"]),
                args(&["zenohd"])
            ]
        );
        let a = parse_run(&args(SIGNER), &no_env, true).unwrap();
        assert_eq!(
            a.signer,
            Some(SignerArgs {
                owner: "owner@home.example".into(),
                issuer: Some("https://id.home.example/realms/home".into()),
                url: None,
                state: None,
                ca: "/pki/issuing.crt".into(),
                root: None,
                key: KEY.into(),
                listen: LISTEN.parse().unwrap(),
            })
        );
        let mut full = args(SIGNER);
        full.extend(args(&[
            "--root",
            "/pki/root.crt",
            "--key",
            "issuing",
            "--listen",
            "[::1]:9000",
        ]));
        let s = parse_run(&full, &no_env, true).unwrap().signer.unwrap();
        assert_eq!(
            (s.root, s.key.as_str(), s.listen.port()),
            (Some("/pki/root.crt".into()), "issuing", 9000)
        );
        // Without --issuer the daemon is its own: a passkey file, a URL.
        let home = |k: &str| (k == "HOME").then(|| "/home/owner".to_string());
        let s = parse_run(&args(&["--owner", "o@h", "--ca", "/ca.crt"]), &home, true)
            .unwrap()
            .signer
            .unwrap();
        assert_eq!(
            (s.issuer, s.url, s.state),
            (
                None,
                None,
                Some("/home/owner/.local/state/mw/passkeys.json".into())
            )
        );
        let s = parse_run(
            &args(&[
                "--owner",
                "o@h",
                "--ca",
                "ca.crt",
                "--url",
                "https://mw.home.example/",
                "--state",
                "keys.json",
            ]),
            &no_env,
            false,
        )
        .unwrap()
        .signer
        .unwrap();
        assert_eq!(
            (s.url.as_deref(), s.state),
            (Some("https://mw.home.example"), Some("keys.json".into()))
        );
    }

    #[test]
    fn run_options_are_checked() {
        let e = |words: &[&str]| parse_run(&args(words), &no_env, true).unwrap_err();
        assert_eq!(
            e(&[]),
            "nothing to run: give --bridge, or --owner for the signer"
        );
        assert_eq!(e(&["--frob"]), "unknown option '--frob'");
        assert_eq!(
            e(&["--bridge"]),
            "--bridge needs an applet and its arguments"
        );
        assert_eq!(
            e(&["--bridge", "sh"]),
            "--bridge sh: not a bridge (one of: gateway, wsgw, zenohd, node)"
        );
        for (word, what) in [
            ("--owner", "an email address"),
            ("--issuer", "a URL"),
            ("--url", "a URL"),
            ("--state", "a file"),
            ("--ca", "a certificate file"),
            ("--root", "a certificate file"),
            ("--key", "a key label"),
            ("--listen", "an address"),
        ] {
            assert_eq!(e(&[word]), format!("{word} needs {what}"));
        }
        for word in [
            "--issuer", "--url", "--state", "--ca", "--root", "--key", "--listen",
        ] {
            assert_eq!(
                e(&["--bridge", "zenohd", word, "x"]),
                format!("{word} is the signer's: name its one user with --owner too")
            );
        }
        assert_eq!(
            e(&["--owner", "nobody"]),
            "--owner nobody: not an email address"
        );
        assert_eq!(
            e(&["--owner", "a @b"]),
            "--owner a @b: not an email address"
        );
        assert!(e(&["--owner", "o@h", "--ca", "/c"]).starts_with("no place for the passkey file"));
        assert_eq!(
            e(&["--owner", "o@h", "--ca", "/c", "--state", "keys.json"]),
            "keys.json: the unit needs an absolute path"
        );
        assert_eq!(
            e(&[
                "--owner",
                "o@h",
                "--issuer",
                "https://id/r",
                "--ca",
                "/c",
                "--url",
                "https://x"
            ]),
            "--url and --state are the built-in issuer's: leave them out with --issuer"
        );
        assert_eq!(
            e(&[
                "--owner",
                "o@h",
                "--issuer",
                "https://id/r",
                "--ca",
                "/c",
                "--state",
                "/s"
            ]),
            "--url and --state are the built-in issuer's: leave them out with --issuer"
        );
        for bad in [
            "http://mw.lan:1",
            "https://mw.home.example/path",
            "mw.home.example",
        ] {
            assert!(
                e(&[
                    "--owner", "o@h", "--ca", "/c", "--state", "/s", "--url", bad
                ])
                .starts_with(&format!("--url {bad}: must be https://host[:port]")),
                "{bad}"
            );
        }
        assert_eq!(
            e(&[
                "--owner",
                "o@h",
                "--issuer",
                "http://id.lan/realms/x",
                "--ca",
                "/c"
            ]),
            "--issuer http://id.lan/realms/x: must be https, or http to this machine"
        );
        assert_eq!(
            e(&["--owner", "o@h", "--issuer", "https://id/r"]),
            "the signer needs the issuing CA's certificate: --ca"
        );
        assert_eq!(
            e(&[
                "--owner",
                "o@h",
                "--issuer",
                "https://id/r",
                "--ca",
                "ca.crt"
            ]),
            "ca.crt: the unit needs an absolute path"
        );
        assert_eq!(
            e(&[
                "--owner",
                "o@h",
                "--issuer",
                "https://id/r",
                "--ca",
                "/ca.crt",
                "--root",
                "root.crt"
            ]),
            "root.crt: the unit needs an absolute path"
        );
        // `run` in the foreground takes relative paths.
        assert!(
            parse_run(
                &args(&[
                    "--owner",
                    "o@h",
                    "--issuer",
                    "https://id/r",
                    "--ca",
                    "ca.crt"
                ]),
                &no_env,
                false
            )
            .is_ok()
        );
        let mut lan = args(SIGNER);
        lan.extend(args(&["--listen", "0.0.0.0:18081"]));
        assert!(
            parse_run(&lan, &no_env, true)
                .unwrap_err()
                .starts_with("--listen 0.0.0.0:18081: loopback only.")
        );
        let mut bad = args(SIGNER);
        bad.extend(args(&["--listen", "localhost"]));
        assert_eq!(
            parse_run(&bad, &no_env, true).unwrap_err(),
            "--listen localhost: not an address (IP:PORT)"
        );
    }

    #[test]
    fn commands_parse() {
        let p = |words: &[&str]| parse(&args(words), &no_env);
        assert_eq!(p(&[]).unwrap_err(), "no command given");
        assert_eq!(p(&["frob"]).unwrap_err(), "unknown command 'frob'");
        for help in [
            &["--help"][..],
            &["-h"],
            &["help"],
            &["install", "--help"],
            &["run", "--frob", "-h"],
        ] {
            assert_eq!(p(help).unwrap(), Command::Help);
        }
        assert_eq!(p(&["status"]).unwrap(), Command::Status { system: false });
        assert_eq!(
            p(&["status", "--system"]).unwrap(),
            Command::Status { system: true }
        );
        assert_eq!(
            p(&["status", "-n"]).unwrap_err(),
            "-n is not an option of `mw daemon status`"
        );
        assert_eq!(
            p(&["uninstall", "--system", "--dry-run"]).unwrap(),
            Command::Uninstall {
                system: true,
                dry_run: true
            }
        );
        assert_eq!(
            p(&["uninstall", "--owner"]).unwrap_err(),
            "--owner is not an option of `mw daemon uninstall`"
        );
        assert_eq!(
            p(&["install", "-n", "--bridge", "zenohd", "--system"]).unwrap(),
            Command::Install {
                system: true,
                dry_run: true,
                args: args(&["--bridge", "zenohd"])
            }
        );
        assert_eq!(
            p(&["install"]).unwrap_err(),
            "nothing to run: give --bridge, or --owner for the signer"
        );
        // `run` has no --system or --dry-run of its own.
        assert_eq!(
            p(&["run", "--bridge", "zenohd", "--system"]).unwrap_err(),
            "unknown option '--system'"
        );
        assert_eq!(
            p(&["run", "--bridge", "zenohd", "-n"]).unwrap_err(),
            "unknown option '-n'"
        );
        assert!(
            matches!(p(&["run", "--bridge", "wsgw"]).unwrap(), Command::Run(a) if a.bridges == [args(&["wsgw"])])
        );
    }

    /// Runs `mw daemon WORDS` with a config home of its own.
    fn go(tag: &str, words: &[&str], fake: &mut Fake, exe: &str) -> (u8, String, String, PathBuf) {
        let home = std::env::temp_dir().join(format!("mw-daemon-mod-{}-{tag}", std::process::id()));
        let xdg = home.display().to_string();
        let exe = exe.to_string();
        let var = move |k: &str| match k {
            "XDG_CONFIG_HOME" => Some(xdg.clone()),
            "MW_SELF" => Some(exe.clone()),
            _ => None,
        };
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run(
            &args(words),
            &mut Deps {
                var: &var,
                run: fake,
                out: &mut |l| out.push(l),
                err: &mut |l| err.push(l),
                serve: &mut |a| u8::try_from(a.bridges.len()).unwrap() + 40,
            },
        );
        (code, out.join("\n"), err.join("\n"), home)
    }

    #[test]
    fn install_writes_the_unit_and_starts_it() {
        let mut fake = Fake::default();
        let words = [
            "install",
            "--bridge",
            "gateway --port /dev/ttyACM0",
            "--owner",
            "owner@home.example",
            "--issuer",
            "https://id/r",
            "--ca",
            "/pki/ca.crt",
        ];
        let (code, out, err, home) = go("install", &words, &mut fake, "/opt/mw");
        assert_eq!((code, err.as_str()), (0, ""), "{out}");
        let path = home.join("systemd/user/mw-daemon.service");
        let unit = std::fs::read_to_string(&path).unwrap();
        assert!(unit.contains("\nExecStart=/opt/mw daemon run --bridge \"gateway --port /dev/ttyACM0\" --owner owner@home.example --issuer https://id/r --ca /pki/ca.crt\n"), "{unit}");
        assert!(unit.contains(&format!(
            "\nEnvironmentFile=-{}\n",
            home.join("mw/daemon.env").display()
        )));
        assert_eq!(
            fake.seen,
            [
                "systemctl --user daemon-reload",
                "systemctl --user enable --now mw-daemon.service"
            ]
        );
        assert!(
            out.starts_with(&format!("wrote {}\n", path.display())),
            "{out}"
        );
        assert!(
            out.contains("mode 0600") && out.contains("loginctl enable-linger"),
            "{out}"
        );

        // Uninstall: stopped, removed, reloaded; a second time is a no-op.
        let mut fake = Fake::default();
        let (code, out, _, _) = go("install", &["uninstall"], &mut fake, "/opt/mw");
        assert_eq!(code, 0);
        assert_eq!(
            fake.seen,
            [
                "systemctl --user disable --now mw-daemon.service",
                "systemctl --user daemon-reload"
            ]
        );
        assert!(!path.exists() && out.contains("removed "), "{out}");
        let mut fake = Fake::default();
        let (code, out, _, _) = go("install", &["uninstall"], &mut fake, "/opt/mw");
        assert_eq!(code, 0);
        assert!(
            fake.seen.is_empty() && out.contains("is not installed"),
            "{out}"
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_dry_run_changes_nothing() {
        let mut fake = Fake::default();
        let (code, out, _, home) = go(
            "dry",
            &["install", "-n", "--bridge", "zenohd"],
            &mut fake,
            "/opt/mw",
        );
        assert_eq!(code, 0);
        assert!(fake.seen.is_empty() && !home.exists());
        assert!(
            out.contains("would write ")
                && out.contains("\nExecStart=/opt/mw daemon run --bridge zenohd\n"),
            "{out}"
        );
        assert!(out.ends_with("would run: systemctl --user daemon-reload\nwould run: systemctl --user enable --now mw-daemon.service"), "{out}");
        // An installed unit, dry-run uninstall: still there.
        let (_, _, _, home) = go(
            "dry",
            &["install", "--bridge", "zenohd"],
            &mut Fake::default(),
            "/opt/mw",
        );
        let mut fake = Fake::default();
        let (code, out, _, _) = go("dry", &["uninstall", "-n"], &mut fake, "/opt/mw");
        assert_eq!(code, 0);
        assert!(fake.seen.is_empty() && home.join("systemd/user/mw-daemon.service").exists());
        assert!(
            out.contains("would run: systemctl --user disable --now mw-daemon.service")
                && out.contains("would remove "),
            "{out}"
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn failures_are_named() {
        // systemd says no: status 1, the unit file stays for inspection.
        let mut fake = Fake::default().on("enable", 1, "", "Failed to connect to bus");
        let (code, _, err, home) = go(
            "fail",
            &["install", "--bridge", "zenohd"],
            &mut fake,
            "/opt/mw",
        );
        assert_eq!(code, 1);
        assert_eq!(
            err,
            "mw daemon: systemctl --user enable --now mw-daemon.service: status 1: Failed to connect to bus"
        );
        let _ = std::fs::remove_dir_all(&home);
        // No systemctl at all.
        let mut fake = Fake::default().missing("systemctl");
        let (code, _, err, home) = go(
            "fail2",
            &["install", "--bridge", "zenohd"],
            &mut fake,
            "/opt/mw",
        );
        assert_eq!(code, 1);
        assert!(
            err.starts_with("mw daemon: ") && err.contains("systemctl"),
            "{err}"
        );
        let _ = std::fs::remove_dir_all(&home);
        // A relative executable cannot go in a unit.
        let (code, _, err, _) = go(
            "fail3",
            &["install", "--bridge", "zenohd"],
            &mut Fake::default(),
            "mw",
        );
        assert_eq!(
            (code, err.as_str()),
            (
                1,
                "mw daemon: mw: the unit needs the executable's absolute path (MW_SELF)"
            )
        );
        // Usage errors carry the help.
        let (code, _, err, _) = go("fail4", &["frob"], &mut Fake::default(), "/opt/mw");
        assert_eq!(code, 2);
        assert!(
            err.starts_with("mw daemon: unknown command 'frob'\n\nmw daemon - "),
            "{err}"
        );
    }

    #[test]
    fn status_help_and_run_are_dispatched() {
        let mut fake = Fake::default().on("status", 3, "", "");
        let (code, _, _, _) = go("status", &["status"], &mut fake, "/opt/mw");
        assert_eq!(code, 3);
        assert_eq!(
            fake.seen,
            ["systemctl --user status --no-pager mw-daemon.service"]
        );
        let mut fake = Fake::default();
        let (code, _, _, _) = go("status", &["status", "--system"], &mut fake, "/opt/mw");
        assert_eq!(code, 0);
        assert_eq!(fake.seen, ["systemctl status --no-pager mw-daemon.service"]);
        let mut fake = Fake::default().missing("systemctl");
        let (code, _, err, _) = go("status", &["status"], &mut fake, "/opt/mw");
        assert_eq!(code, 1);
        assert!(err.contains("systemctl"), "{err}");
        let (code, out, _, _) = go("help", &["--help"], &mut Fake::default(), "/opt/mw");
        assert_eq!(code, 0);
        for word in [
            "install",
            "uninstall",
            "status",
            "run",
            "--bridge",
            "--owner",
            "--issuer",
            "--ca",
            "--root",
            "--key",
            "--listen",
            "--system",
            "--dry-run",
            "MW_DAEMON_CLIENT",
            "MW_PKI_PIN",
            "PKCS11_MODULE",
            "MW_SELF",
            "--url",
            "--state",
            "passkey",
            "setup code",
            "MW_AUTH_ISSUER=<url>/realms/home",
        ] {
            assert!(out.contains(word), "help misses {word}");
        }
        let (code, _, _, _) = go(
            "run",
            &["run", "--bridge", "zenohd", "--bridge", "wsgw"],
            &mut Fake::default(),
            "/opt/mw",
        );
        assert_eq!(code, 42, "the daemon's own status is passed on");
    }

    #[test]
    fn the_daemon_refuses_to_start_half_configured() {
        let lines = Mutex::new(Vec::new());
        let log = |l: String| lines.lock().unwrap().push(l);
        let dir = std::env::temp_dir().join(format!("mw-daemon-mod-{}-serve", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("ca.crt"),
            "-----BEGIN CERTIFICATE-----\nX\n-----END CERTIFICATE-----\n",
        )
        .unwrap();
        let busy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let signer = |ca: &str, listen: SocketAddr| RunArgs {
            signer: Some(SignerArgs {
                owner: "o@h".into(),
                issuer: Some("https://id/r".into()),
                url: None,
                state: None,
                ca: dir.join(ca),
                root: None,
                key: KEY.into(),
                listen,
            }),
            bridges: vec![],
        };
        let free: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let with_client = |k: &str| (k == "MW_DAEMON_CLIENT").then(|| "id:secret".to_string());
        assert_eq!(serve(&signer("ca.crt", free), &no_env, &log), 2);
        assert_eq!(
            serve(
                &signer("ca.crt", free),
                &|k| (k == "MW_DAEMON_CLIENT").then(|| "no-secret".to_string()),
                &log
            ),
            2
        );
        assert_eq!(serve(&signer("absent.crt", free), &with_client, &log), 2);
        assert_eq!(
            serve(
                &signer("ca.crt", busy.local_addr().unwrap()),
                &with_client,
                &log
            ),
            2
        );
        let lines = lines.lock().unwrap();
        assert_eq!(lines.len(), 4);
        assert!(
            lines[0].starts_with("MW_DAEMON_CLIENT is not set to <id>:<secret>")
                && lines[0] == lines[1]
        );
        assert!(lines[2].contains("absent.crt: "), "{}", lines[2]);
        assert!(
            lines[3].starts_with(&busy.local_addr().unwrap().to_string()),
            "{}",
            lines[3]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_built_in_issuer_needs_a_readable_passkey_file() {
        let lines = Mutex::new(Vec::new());
        let log = |l: String| lines.lock().unwrap().push(l);
        let dir = std::env::temp_dir().join(format!("mw-daemon-mod-{}-own", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("ca.crt"),
            "-----BEGIN CERTIFICATE-----\nX\n-----END CERTIFICATE-----\n",
        )
        .unwrap();
        std::fs::write(dir.join("passkeys.json"), "{}").unwrap();
        let a = RunArgs {
            signer: Some(SignerArgs {
                owner: "o@h".into(),
                issuer: None,
                url: None,
                state: Some(dir.join("passkeys.json")),
                ca: dir.join("ca.crt"),
                root: None,
                key: KEY.into(),
                listen: "127.0.0.1:0".parse().unwrap(),
            }),
            bridges: vec![],
        };
        // No MW_DAEMON_CLIENT is needed; the file is what is wrong.
        assert_eq!(serve(&a, &no_env, &log), 2);
        assert_eq!(
            *lines.lock().unwrap(),
            ["the passkey file: no passkeys list"]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
