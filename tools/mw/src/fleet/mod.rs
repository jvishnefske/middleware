//! `mw fleet`: the device lifecycle — discover, flash, provision, update.
//!
//! The Rust port of `tests/hil/{boards,discover,flash,provision}.py`, so
//! the one released executable can take a board from "nothing of ours on
//! it" to "trusted" without a checkout, Python or `just`:
//!
//! * [`boards`] — the USB table, sysfs discovery, `sys/info`.
//! * [`flash`] — a first firmware through a ROM bootloader or a debug
//!   probe; [`elf`] is its no-fuse guard.
//! * [`provision`] — claim a microcontroller, enrol a Linux board;
//!   [`chain`] checks the certificates, [`settings`] names the servers.
//! * [`release`] — a GitHub release's assets, verified before use.
//! * [`update`] — a release's firmware onto a running board, over USB or
//!   the LAN.
//! * [`run`] — the one place a process is started.
//!
//! Functional core, imperative shell: every planner is pure over what
//! discovery found, every process goes through [`run::Runner`], and the
//! HTTP request through [`provision::Http`] — so each flow is tested
//! without hardware, and `--dry-run` prints exactly what would run.
//! `mw flash`, `mw provision` and `mw discover` are short for the
//! `mw fleet` forms.

pub mod boards;
pub mod chain;
pub mod elf;
pub mod flash;
pub mod provision;
pub mod release;
pub mod run;
pub mod settings;
pub mod update;

use std::path::PathBuf;
use std::process::ExitCode;

/// Usage text.
pub const HELP: &str = "\
mw fleet - the device lifecycle: discover, flash, provision, update

USAGE:
    mw fleet discover [--ask-console]
    mw fleet flash [INDEX] [--chip <CHIP>] [--images <DIR> | --release <TAG>] [--all] [-n]
    mw fleet provision [INDEX] [--key <KEYFILE>] [-n]
    mw fleet fetch <TAG> [--only <PATTERN>]... [--dir <DIR>] [--no-attestation]
    mw fleet update [INDEX] [--images <DIR> | --release <TAG>] [--key <KEYFILE>] [-n]
    mw fleet update --zenoh <ENDPOINT> --node <ID> --key <KEYFILE>
                    [--images <DIR> | --release <TAG>] [-n]
    mw discover | mw flash | mw provision      (the same, shorter)

COMMANDS:
    discover    List the boards on USB, numbered, each with its next step.
                The index is the one flash, provision and update take.
    flash       A first firmware through whatever USB shows: a ROM
                bootloader (the ESP ROM over serial, RP BOOTSEL, the STM32
                ROM's DFU) or a debug probe (SWD). Without INDEX: every
                device that has a path and does not already answer on this
                build's ABI. Needs the flasher for the path on PATH:
                espflash, esptool, picotool, dfu-util or probe-rs.
    provision   Give a board its trust. A microcontroller is claimed: it
                pins the key in --key and then takes only updates signed
                with it (USB only). A Linux board is enrolled: its CSR is
                signed by the enrolment server and it gets a mesh identity.
    fetch       Download a GitHub release's assets and verify each one
                (size, SHA256SUMS, its .sha256 sidecar; the mw executables
                also by their build-provenance attestation, through gh)
                before it is written. TAG is a tag, or `latest`. Without
                --only: the firmware images.
    update      New firmware onto a board that runs ours. Over USB: into
                the inactive A/B slot with a trial boot (RP2350, RT1050),
                else the whole image through the ROM or probe. Over the
                LAN (--zenoh, --node): A/B boards only, signed only.

OPTIONS:
    INDEX              a board's number in `mw fleet discover`, or its port,
                       USB serial or chip when that names exactly one
    --chip <CHIP>      the chip to flash where USB does not say (a debug
                       probe's target, a silent board); needs INDEX
    --images <DIR>     where the firmware images are: a directory of release
                       assets, or a source tree with its builds
                       [default: $MW_IMAGES, else the current directory]
    --release <TAG>    fetch that release's firmware first (as `fetch`
                       does, verified) and use it as the images
    --repo <OWNER/NAME>
                       the repository releases come from
                       [default: $MW_RELEASE_REPO, else jvishnefske/middleware]
    --only <PATTERN>   fetch the assets whose names match (`*` wildcards;
                       repeatable), e.g. --only 'mw-*-linux'
    --dir <DIR>        where fetched releases are kept, one directory per tag
                       [default: $XDG_CACHE_HOME/mw/releases]
    --no-attestation   accept an executable on its checksums alone
    --all              flash also boards already on this ABI
    --key <KEYFILE>    provision: the signing key to pin (mw ctl key new
                       <KEYFILE>). update: the key that signs the commit;
                       a claimed board, and any board over the LAN,
                       requires it
    --zenoh <ENDPOINT> update a board on the LAN through this Zenoh endpoint
                       (tcp/192.168.1.10:7447, tls/host:443)
    --node <ID>        that board's node id (16 hex digits)
    -n, --dry-run      print what would be done, and the exact commands;
                       change no board (a --release is still fetched)
    --ask-console      also ask a KD240's console for sys/info. Off by
                       default: a byte that arrives during U-Boot's
                       countdown stops the boot, so only when it has booted
    --sys-root <DIR>   read USB devices from DIR instead of /sys
    -h, --help         print this help

ENVIRONMENT:
    MW_USB_TIMEOUT_MS  one request over a serial port [default: 300]
    MW_NET_TIMEOUT_MS  one request over the mesh [default: 300]
    MW_ZENOH_ROUTER, MW_ADMIN_URL, MW_AUTH_ISSUER
                       the mesh router, the enrolment server and the sign-in
                       issuer for `provision` of a Linux board; from the
                       environment, else mwctl/remote.env
    MW_PKI_CA | MW_MESH_CA_SHA256
                       the pinned mesh CA (certificate file, or the SHA-256
                       of its DER); nothing is enrolled without one
    MW_RELEASE_API     the releases API [default: https://api.github.com]
    GH_TOKEN | GITHUB_TOKEN
                       sent to the releases API only (a private repository,
                       or the anonymous rate limit); not needed otherwise
    MW_SELF            the mw executable to run `ctl` with [default: this one]

Never writes fuses, OTP or option bytes. The MIMXRT1050-EVKB's first image
needs the source tree (`just provision flash`); LAN discovery is
`mw ctl scout`. A downloaded image is checked against the release; whether
a board runs it is the board's decision, against the key it pinned.
";

/// One parsed invocation.
#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Help,
    Discover,
    Flash(flash::Args),
    Provision(provision::Args),
    Fetch(release::Args),
    Update(update::Args),
}

/// The command and the options every command shares.
#[derive(Debug, PartialEq, Eq)]
pub struct Parsed {
    pub command: Command,
    pub ask_console: bool,
    pub sys_root: PathBuf,
    /// `--release`: a release to fetch first; its directory then replaces
    /// the command's images directory.
    pub release: Option<release::Args>,
}

/// What the options collected, before the command claims them.
#[derive(Default)]
struct Opts {
    index: Option<String>,
    chip: Option<String>,
    key: Option<String>,
    images: Option<String>,
    release: Option<String>,
    repo: Option<String>,
    dir: Option<String>,
    zenoh: Option<String>,
    node: Option<String>,
    only: Vec<String>,
    all: bool,
    dry_run: bool,
    no_attestation: bool,
}

/// Which commands take an option (`TARGET` is the positional).
const TAKES: &[(&str, &[&str])] = &[
    ("-n", &["flash", "provision", "update"]),
    ("--dry-run", &["flash", "provision", "update"]),
    ("--all", &["flash"]),
    ("--chip", &["flash"]),
    ("--images", &["flash", "update"]),
    ("--release", &["flash", "update"]),
    ("--repo", &["flash", "update", "fetch"]),
    ("--key", &["provision", "update"]),
    ("--only", &["fetch"]),
    ("--dir", &["fetch"]),
    ("--no-attestation", &["fetch"]),
    ("--zenoh", &["update"]),
    ("--node", &["update"]),
    ("TARGET", &["flash", "provision", "update", "fetch"]),
];

/// Parses the arguments after `mw fleet`; `var` is the environment (for
/// the defaults an option overrides).
pub fn parse(args: &[String], var: &dyn Fn(&str) -> Option<String>) -> Result<Parsed, String> {
    let env = |k: &str| var(k).filter(|v| !v.is_empty());
    let mut it = args.iter().map(String::as_str);
    let sub = match it.next() {
        None => return Err("no command given".into()),
        Some("-h" | "--help" | "help") => {
            return Ok(Parsed {
                command: Command::Help,
                ask_console: false,
                sys_root: PathBuf::new(),
                release: None,
            });
        }
        Some(s @ ("discover" | "flash" | "provision" | "fetch" | "update")) => s,
        Some(other) => return Err(format!("unknown command '{other}'")),
    };
    let mut o = Opts::default();
    let (mut ask_console, mut help) = (false, false);
    let mut sys_root = PathBuf::from("/sys");
    while let Some(arg) = it.next() {
        let mut value = |what: &str| {
            it.next()
                .map(str::to_string)
                .ok_or_else(|| format!("{arg} needs {what}"))
        };
        let positional = !arg.starts_with('-');
        let rule = if positional { "TARGET" } else { arg };
        if let Some((_, subs)) = TAKES.iter().find(|(name, _)| *name == rule)
            && !subs.contains(&sub)
        {
            return Err(format!("{arg} is not an option of `mw fleet {sub}`"));
        }
        match arg {
            "-h" | "--help" => help = true,
            "--ask-console" => ask_console = true,
            "--sys-root" => sys_root = PathBuf::from(value("a directory")?),
            "-n" | "--dry-run" => o.dry_run = true,
            "--all" => o.all = true,
            "--no-attestation" => o.no_attestation = true,
            "--chip" => o.chip = Some(value("a chip")?),
            "--images" => o.images = Some(value("a directory")?),
            "--release" => o.release = Some(value("a release tag")?),
            "--repo" => o.repo = Some(value("a repository (owner/name)")?),
            "--dir" => o.dir = Some(value("a directory")?),
            "--only" => o.only.push(value("a name pattern")?),
            "--key" => o.key = Some(value("a key file")?),
            "--zenoh" => o.zenoh = Some(value("a Zenoh endpoint")?),
            "--node" => o.node = Some(value("a node id")?),
            opt if !positional => return Err(format!("unknown option '{opt}'")),
            target => {
                if o.index.replace(target.to_string()).is_some() {
                    return Err(format!(
                        "more than one {} named ('{target}')",
                        if sub == "fetch" { "release" } else { "board" }
                    ));
                }
            }
        }
    }
    if help {
        return Ok(Parsed {
            command: Command::Help,
            ask_console,
            sys_root,
            release: None,
        });
    }
    if let Some(c) = &o.chip {
        if !flash::CHIPS.contains(&c.as_str()) {
            return Err(format!(
                "--chip {c}: not a chip of this middleware ({})",
                flash::CHIPS.join(", ")
            ));
        }
        if o.index.is_none() {
            return Err("--chip names one device's chip: give that device's index too".into());
        }
    }
    if o.release.is_some() && o.images.is_some() {
        return Err("--release and --images both name the images: give one".into());
    }
    let lan = match (o.zenoh.take(), o.node.take()) {
        (Some(endpoint), Some(node)) => Some(update::Lan { endpoint, node }),
        (None, None) => None,
        _ => {
            return Err(
                "--zenoh and --node go together: the endpoint, and which board behind it".into(),
            );
        }
    };
    if lan.is_some() && o.index.is_some() {
        return Err(
            "a board is named by INDEX (USB) or by --zenoh and --node (LAN), not both".into(),
        );
    }
    // A release: the one `fetch` names, or the one `--release` asks for.
    let release_for =
        |tag: String, only: Vec<String>, no_attestation: bool, dir: Option<String>| {
            let dir = dir
                .map(PathBuf::from)
                .or_else(|| release::cache_dir(var))
                .ok_or("no place to keep releases: set HOME or XDG_CACHE_HOME, or pass --dir")?;
            Ok::<_, String>(release::Args {
                tag,
                repo: o
                    .repo
                    .clone()
                    .or_else(|| env("MW_RELEASE_REPO"))
                    .unwrap_or_else(|| release::DEFAULT_REPO.into()),
                api: env("MW_RELEASE_API").unwrap_or_else(|| release::DEFAULT_API.into()),
                dir,
                only,
                no_attestation,
            })
        };
    let images = PathBuf::from(
        o.images
            .or_else(|| env("MW_IMAGES"))
            .unwrap_or_else(|| ".".into()),
    );
    let mut release = None;
    if let Some(tag) = o.release {
        release = Some(release_for(tag, Vec::new(), false, None)?);
    } else if o.repo.is_some() && sub != "fetch" {
        return Err("--repo names where --release comes from: give --release too".into());
    }
    let command = match sub {
        "discover" => Command::Discover,
        "flash" => Command::Flash(flash::Args {
            index: o.index,
            chip: o.chip,
            images,
            all: o.all,
            dry_run: o.dry_run,
        }),
        "provision" => Command::Provision(provision::Args {
            index: o.index,
            key: o.key,
            dry_run: o.dry_run,
        }),
        "fetch" => {
            let tag = o.index.ok_or("fetch needs a release: a tag, or `latest`")?;
            Command::Fetch(release_for(tag, o.only, o.no_attestation, o.dir)?)
        }
        _ => Command::Update(update::Args {
            index: o.index,
            images,
            key: o.key,
            lan,
            dry_run: o.dry_run,
        }),
    };
    Ok(Parsed {
        command,
        ask_console,
        sys_root,
        release,
    })
}

/// Everything `mw fleet` touches outside its own logic.
pub struct Deps<'a> {
    /// The process environment.
    pub var: &'a dyn Fn(&str) -> Option<String>,
    pub run: &'a mut dyn run::Runner,
    pub http: &'a mut dyn provision::Http,
    /// HTTP GET for release assets.
    pub net: &'a mut dyn release::Fetch,
    /// The owner's bearer token for the issuer the settings name.
    pub token: &'a mut dyn FnMut(&settings::Settings<'_>) -> Result<String, String>,
    /// Unix time.
    pub now: i64,
    /// Standard output and standard error, a line at a time.
    pub out: &'a mut dyn FnMut(String),
    pub err: &'a mut dyn FnMut(String),
}

fn request_id() -> String {
    let mut raw = [0u8; 16];
    // The id only has to differ between requests: OS randomness, with the
    // clock mixed in so a failed draw still does not repeat an id.
    let _ = getrandom::fill(&mut raw);
    let t = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    for (r, c) in raw.iter_mut().zip(t.to_le_bytes()) {
        *r ^= c;
    }
    raw.iter().map(|b| format!("{b:02x}")).collect()
}

/// `mw fleet <args>` against `d`; the exit status (0 done, 1 a step
/// failed, 2 usage).
pub fn run(args: &[String], d: &mut Deps<'_>) -> u8 {
    let mut parsed = match parse(args, d.var) {
        Ok(p) => p,
        Err(e) => {
            (d.err)(format!("mw fleet: {e}\n\n{HELP}"));
            return 2;
        }
    };
    let timeouts =
        boards::usb_timeout_ms(d.var).and_then(|usb| Ok((usb, update::net_timeout_ms(d.var)?)));
    let (timeout_ms, net_timeout_ms) = match timeouts {
        Ok(t) => t,
        Err(e) => {
            (d.err)(format!("mw fleet: {e}"));
            return 2;
        }
    };
    // Commands that need no board.
    match &parsed.command {
        Command::Help => {
            (d.out)(HELP.trim_end().to_string());
            return 0;
        }
        Command::Fetch(a) => {
            return match release::fetch(a, d.net, d.run, d.out) {
                Ok((dir, names)) => {
                    (d.out)(format!(
                        "{} file(s) verified in {}",
                        names.len(),
                        dir.display()
                    ));
                    (d.out)(format!(
                        "next: mw fleet flash --images {0}   or   mw fleet update --images {0}",
                        dir.display()
                    ));
                    0
                }
                Err(e) => {
                    (d.err)(format!("mw fleet fetch: {e}"));
                    1
                }
            };
        }
        _ => {}
    }
    // `--release`: the verified release is the images directory.
    if let Some(rel) = &parsed.release {
        let dir = match release::fetch(rel, d.net, d.run, d.out) {
            Ok((dir, _)) => dir,
            Err(e) => {
                (d.err)(format!("mw fleet: release {}: {e}", rel.tag));
                return 1;
            }
        };
        match &mut parsed.command {
            Command::Flash(a) => a.images = dir,
            Command::Update(a) => a.images = dir,
            _ => {}
        }
    }
    let mw = run::self_exe(d.var);
    // A LAN update names its board itself: USB is not read at all.
    let lan_only = matches!(&parsed.command, Command::Update(a) if a.lan.is_some());
    let found = if lan_only {
        Vec::new()
    } else {
        boards::discover(&parsed.sys_root, &mw, timeout_ms, parsed.ask_console, d.run)
    };
    match parsed.command {
        Command::Help | Command::Fetch(_) => 0,
        Command::Discover => {
            (d.out)(format!("USB: {} board(s)", found.len()));
            for (i, (row, b)) in boards::numbered(&found).iter().zip(&found).enumerate() {
                (d.out)(format!("  {row}"));
                (d.out)(format!("       {}", boards::next_step(b, i + 1)));
            }
            if found.is_empty() {
                (d.out)(
                    "no board, ROM bootloader or debug probe of ours on USB (LAN: mw ctl scout)"
                        .into(),
                );
            }
            0
        }
        Command::Flash(a) => flash::flash(&found, &a, d.run, d.out, d.err),
        Command::Update(a) => {
            let mut cx = update::Ctx {
                mw: &mw,
                usb_timeout_ms: timeout_ms,
                net_timeout_ms,
                run: d.run,
                say: d.out,
                warn: d.err,
            };
            update::update(&found, &a, &mut cx)
        }
        Command::Provision(a) => {
            let settings = settings::Settings::load(d.var);
            let token = &mut *d.token;
            let mut world = provision::World {
                settings: &settings,
                http: d.http,
                token: &mut || token(&settings),
                read: &|p| std::fs::read_to_string(p).map_err(|e| format!("{p}: {e}")),
                request_id: &mut request_id,
                now: d.now,
            };
            let mut cx = provision::Ctx {
                mw: &mw,
                timeout_ms,
                run: d.run,
                say: d.out,
                warn: d.err,
            };
            provision::provision(&found, &a, &mut cx, &mut world)
        }
    }
}

/// The `mw fleet` entry: the arguments after the command name.
pub fn cli_main(args: Vec<String>) -> ExitCode {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
    let mut deps = Deps {
        var: &|k| std::env::var(k).ok(),
        run: &mut run::System,
        http: &mut provision::Https,
        net: &mut release::Github {
            token: ["GH_TOKEN", "GITHUB_TOKEN"]
                .into_iter()
                .find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty())),
        },
        token: &mut |s| {
            let cfg = mwctl::auth::Config::from_env(|k| s.get(k))?;
            mwctl::auth::access_token(&cfg)
        },
        now,
        out: &mut |line| println!("{line}"),
        err: &mut |line| eprintln!("{line}"),
    };
    ExitCode::from(run(&args, &mut deps))
}

/// `mw discover`: short for `mw fleet discover`.
pub fn discover_cli_main(args: Vec<String>) -> ExitCode {
    cli_main(
        std::iter::once("discover".to_string())
            .chain(args)
            .collect(),
    )
}

/// `mw flash`: short for `mw fleet flash`.
pub fn flash_cli_main(args: Vec<String>) -> ExitCode {
    cli_main(std::iter::once("flash".to_string()).chain(args).collect())
}

/// `mw provision`: short for `mw fleet provision`.
pub fn provision_cli_main(args: Vec<String>) -> ExitCode {
    cli_main(
        std::iter::once("provision".to_string())
            .chain(args)
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::boards::testfs::Sys;
    use super::run::fake::Fake;
    use super::*;

    fn args(words: &[&str]) -> Vec<String> {
        words.iter().map(|s| (*s).to_string()).collect()
    }

    fn p(words: &[&str]) -> Result<Parsed, String> {
        parse(&args(words), &|k| {
            (k == "HOME").then(|| "/home/owner".to_string())
        })
    }

    #[test]
    fn commands_and_options_parse() {
        assert_eq!(p(&["--help"]).unwrap().command, Command::Help);
        assert_eq!(p(&["help"]).unwrap().command, Command::Help);
        assert_eq!(p(&["flash", "-h"]).unwrap().command, Command::Help);
        let d = p(&["discover", "--ask-console", "--sys-root", "/fake"]).unwrap();
        assert_eq!(
            (d.command, d.ask_console, d.sys_root),
            (Command::Discover, true, PathBuf::from("/fake"))
        );
        assert_eq!(p(&["discover"]).unwrap().sys_root, PathBuf::from("/sys"));

        let f = p(&[
            "flash",
            "3",
            "--chip",
            "stm32g0b1",
            "--images",
            "/rel",
            "--all",
            "-n",
        ])
        .unwrap();
        assert_eq!(
            f.command,
            Command::Flash(flash::Args {
                index: Some("3".into()),
                chip: Some("stm32g0b1".into()),
                images: "/rel".into(),
                all: true,
                dry_run: true
            })
        );
        // The images directory: the option, else MW_IMAGES, else here.
        let images = |words: &[&str], env: Option<&str>| {
            let var = |k: &str| {
                (k == "MW_IMAGES")
                    .then(|| env.map(str::to_string))
                    .flatten()
            };
            match parse(&args(words), &var).unwrap().command {
                Command::Flash(a) => a.images,
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(images(&["flash"], None), PathBuf::from("."));
        assert_eq!(images(&["flash"], Some("")), PathBuf::from("."));
        assert_eq!(images(&["flash"], Some("/env")), PathBuf::from("/env"));
        assert_eq!(
            images(&["flash", "--images", "/opt"], Some("/env")),
            PathBuf::from("/opt")
        );

        let v = p(&["provision", "/dev/ttyACM0", "--key", "k.key", "--dry-run"]).unwrap();
        assert_eq!(
            v.command,
            Command::Provision(provision::Args {
                index: Some("/dev/ttyACM0".into()),
                key: Some("k.key".into()),
                dry_run: true
            })
        );
    }

    #[test]
    fn usage_errors_are_named() {
        let e = |words: &[&str]| p(words).unwrap_err();
        assert_eq!(e(&[]), "no command given");
        assert_eq!(e(&["erase"]), "unknown command 'erase'");
        assert_eq!(
            e(&["flash", "--frobnicate"]),
            "unknown option '--frobnicate'"
        );
        assert_eq!(e(&["flash", "--chip"]), "--chip needs a chip");
        assert_eq!(e(&["flash", "--images"]), "--images needs a directory");
        assert_eq!(e(&["provision", "--key"]), "--key needs a key file");
        assert_eq!(
            e(&["discover", "--sys-root"]),
            "--sys-root needs a directory"
        );
        assert_eq!(e(&["flash", "1", "2"]), "more than one board named ('2')");
        assert_eq!(
            e(&["discover", "1"]),
            "1 is not an option of `mw fleet discover`"
        );
        assert_eq!(
            e(&["discover", "--all"]),
            "--all is not an option of `mw fleet discover`"
        );
        assert_eq!(
            e(&["discover", "-n"]),
            "-n is not an option of `mw fleet discover`"
        );
        assert_eq!(
            e(&["provision", "--chip", "esp32"]),
            "--chip is not an option of `mw fleet provision`"
        );
        assert_eq!(
            e(&["provision", "--images", "x"]),
            "--images is not an option of `mw fleet provision`"
        );
        assert_eq!(
            e(&["flash", "--key", "k"]),
            "--key is not an option of `mw fleet flash`"
        );
        assert!(
            e(&["flash", "1", "--chip", "z80"])
                .starts_with("--chip z80: not a chip of this middleware")
        );
        assert_eq!(
            e(&["flash", "--chip", "esp32"]),
            "--chip names one device's chip: give that device's index too"
        );
    }

    #[test]
    fn help_names_every_command_and_option() {
        for word in [
            "discover",
            "flash",
            "provision",
            "--chip",
            "--images",
            "--all",
            "--key",
            "--dry-run",
            "--ask-console",
            "--sys-root",
            "MW_USB_TIMEOUT_MS",
            "MW_ADMIN_URL",
            "MW_MESH_CA_SHA256",
            "MW_SELF",
            "MW_IMAGES",
        ] {
            assert!(HELP.contains(word), "HELP misses {word}");
        }
    }

    struct NoHttp;

    impl provision::Http for NoHttp {
        fn post_json(&mut self, _: &str, _: &str, _: &str) -> Result<(u16, String), String> {
            Err("no server in this test".into())
        }
    }

    /// Runs `mw fleet <words>` with a fake runner and environment.
    fn go(words: &[&str], vars: &[(&str, String)], fake: &mut Fake) -> (u8, String, String) {
        go_net(words, vars, fake, &mut release::testnet::FakeNet::default())
    }

    /// The same, with a release to fetch from.
    fn go_net(
        words: &[&str],
        vars: &[(&str, String)],
        fake: &mut Fake,
        net: &mut release::testnet::FakeNet,
    ) -> (u8, String, String) {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let var = |k: &str| vars.iter().find(|(n, _)| *n == k).map(|(_, v)| v.clone());
        let code = {
            let mut d = Deps {
                var: &var,
                run: fake,
                http: &mut NoHttp,
                net,
                token: &mut |_| Err("not signed in".to_string()),
                now: 0,
                out: &mut |l| out.push(l),
                err: &mut |l| err.push(l),
            };
            run(&args(words), &mut d)
        };
        (code, out.join("\n"), err.join("\n"))
    }

    fn bench(tag: &str) -> Sys {
        let sys = Sys::new(tag);
        let pico = sys.device("1-1", "2e8a", "0009", "rp-base", "E661");
        sys.tty(&pico, "ttyACM0", 0, false);
        sys.device("1-2", "2e8a", "0003", "RP2 Boot", "");
        sys
    }

    const INFO: &str = "chip:             rp2350\nfirmware:         rp-base 0.9.1\nABI:              v9\npayload status:   empty\n";

    #[test]
    fn discover_lists_boards_with_their_next_steps() {
        let sys = bench("mod-discover");
        let root = sys.root().display().to_string();
        let vars = [
            ("MW_SELF", "/opt/mw".to_string()),
            ("MW_USB_TIMEOUT_MS", "450".to_string()),
        ];
        let mut fake = Fake::default().on("info", 0, INFO, "");
        let (code, out, err) = go(&["discover", "--sys-root", &root], &vars, &mut fake);
        assert_eq!((code, err.as_str()), (0, ""), "{out}");
        assert_eq!(
            fake.seen,
            ["/opt/mw ctl --port /dev/ttyACM0 --timeout 450 info"]
        );
        assert!(out.starts_with("USB: 2 board(s)"), "{out}");
        assert!(
            out.contains("  1  usb   /dev/ttyACM0")
                && out.contains("next: mw fleet provision 1 --key"),
            "{out}"
        );
        assert!(
            out.contains("  2  usb   BOOTSEL") && out.contains("next: mw fleet flash 2"),
            "{out}"
        );
        // Nothing on USB.
        let empty = Sys::new("mod-empty");
        let (code, out, _) = go(
            &[
                "discover",
                "--sys-root",
                &empty.root().display().to_string(),
            ],
            &[],
            &mut Fake::default(),
        );
        assert_eq!(code, 0);
        assert!(
            out.contains("USB: 0 board(s)") && out.contains("mw ctl scout"),
            "{out}"
        );
    }

    #[test]
    fn flash_and_provision_run_through_the_same_discovery() {
        let sys = bench("mod-flash");
        let root = sys.root().display().to_string();
        let vars = [
            ("MW_SELF", "mw".to_string()),
            ("MW_IMAGES", "/surely/not/images".to_string()),
        ];
        let mut fake = Fake::default().on("info", 0, INFO, "");
        let (code, out, _) = go(
            &["flash", "--dry-run", "--sys-root", &root],
            &vars,
            &mut fake,
        );
        assert_eq!(code, 0);
        assert!(
            out.contains("not flashed: no rp-base-rp2040.uf2 in /surely/not/images"),
            "{out}"
        );
        assert!(
            out.ends_with("nothing to flash (see the lines above)"),
            "{out}"
        );

        let mut fake = Fake::default()
            .on("trust info", 0, "trust:            unclaimed\n", "")
            .on(" info", 0, INFO, "");
        let (code, out, _) = go(
            &["provision", "1", "--key", "k.key", "--sys-root", &root],
            &vars,
            &mut fake,
        );
        assert_eq!(code, 0, "{out}");
        assert!(
            out.contains("board 1: ok: claimed: pinned the key in k.key"),
            "{out}"
        );
        assert_eq!(
            fake.seen.last().unwrap(),
            "mw ctl --port /dev/ttyACM0 --timeout 300 trust claim --key k.key"
        );
    }

    #[test]
    fn a_linux_board_reaches_the_sign_in_through_the_settings() {
        let sys = Sys::new("mod-enroll");
        let kd = sys.device("1-1", "0403", "6011", "KD Carrier Card", "KD1");
        sys.tty(&kd, "ttyUSB1", 1, true);
        let root = sys.root().display().to_string();
        let ca = std::env::temp_dir().join(format!("mw-fleet-mod-ca-{}.pem", std::process::id()));
        std::fs::write(&ca, chain::testpki::root("mesh root").pem).unwrap();
        let vars = [
            ("MW_SELF", "mw".to_string()),
            ("MW_ZENOH_ROUTER", "tls/mesh.example:443".to_string()),
            ("MW_ADMIN_URL", "https://admin.example".to_string()),
            (
                "MW_AUTH_ISSUER",
                "https://auth.example/realms/mw".to_string(),
            ),
            ("MW_PKI_CA", ca.display().to_string()),
        ];
        let (_, csr) = chain::testpki::csr("kd240-00112233aabbccdd");
        let mut fake = Fake::default()
            .on(" info", 0, "chip: linux-aarch64\nfirmware: mw-posix-node 26.11\nABI: v9\nnode: 00112233aabbccdd\n", "")
            .on("sys/cert/csr", 0, &csr, "");
        let (code, out, _) = go(
            &["provision", "--ask-console", "--sys-root", &root],
            &vars,
            &mut fake,
        );
        let _ = std::fs::remove_file(&ca);
        assert_eq!(code, 1, "{out}");
        // The CSR was fetched, the token asked for, and its absence named.
        assert!(
            out.contains("board 1: FAILED: no sign-in (not signed in); run: mw ctl auth login"),
            "{out}"
        );
        // Without --ask-console the console is left alone.
        let mut fake = Fake::default();
        let (code, out, _) = go(&["provision", "--sys-root", &root], &vars, &mut fake);
        assert_eq!(code, 0);
        assert!(fake.seen.is_empty(), "{:?}", fake.seen);
        assert!(out.contains("--ask-console"), "{out}");
    }

    #[test]
    fn usage_and_environment_errors_exit_two() {
        let (code, out, err) = go(&["--help"], &[], &mut Fake::default());
        assert_eq!((code, err.as_str()), (0, ""));
        assert!(out.starts_with("mw fleet - the device lifecycle"));
        let (code, _, err) = go(&["frobnicate"], &[], &mut Fake::default());
        assert_eq!(code, 2);
        assert!(
            err.starts_with("mw fleet: unknown command 'frobnicate'") && err.contains("USAGE:"),
            "{err}"
        );
        let vars = [("MW_USB_TIMEOUT_MS", "soon".to_string())];
        let (code, _, err) = go(&["discover"], &vars, &mut Fake::default());
        assert_eq!(code, 2);
        assert!(err.contains("MW_USB_TIMEOUT_MS"), "{err}");
    }

    #[test]
    fn request_ids_are_32_hex_digits_and_differ() {
        let (a, b) = (request_id(), request_id());
        assert_eq!(a.len(), 32);
        assert!(a.bytes().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[test]
    fn fetch_and_update_parse() {
        let f = p(&[
            "fetch",
            "v1.2",
            "--only",
            "mw-*-linux",
            "--only",
            "rp-*",
            "--no-attestation",
        ])
        .unwrap();
        assert_eq!(
            f.command,
            Command::Fetch(release::Args {
                tag: "v1.2".into(),
                repo: release::DEFAULT_REPO.into(),
                api: release::DEFAULT_API.into(),
                dir: "/home/owner/.cache/mw/releases".into(),
                only: vec!["mw-*-linux".into(), "rp-*".into()],
                no_attestation: true,
            })
        );
        // The environment names another repository and API; options win.
        let var = |k: &str| match k {
            "MW_RELEASE_REPO" => Some("fork/mw".to_string()),
            "MW_RELEASE_API" => Some("http://127.0.0.1:9".to_string()),
            _ => None,
        };
        let f = parse(&args(&["fetch", "latest", "--dir", "/d"]), &var).unwrap();
        let Command::Fetch(a) = f.command else {
            panic!()
        };
        assert_eq!(
            (a.repo.as_str(), a.api.as_str(), a.dir),
            ("fork/mw", "http://127.0.0.1:9", PathBuf::from("/d"))
        );
        let f = parse(
            &args(&["fetch", "latest", "--dir", "/d", "--repo", "o/r"]),
            &var,
        )
        .unwrap();
        assert!(matches!(f.command, Command::Fetch(a) if a.repo == "o/r"));

        let u = p(&["update", "2", "--key", "k.key", "--images", "/rel", "-n"]).unwrap();
        assert_eq!(
            u.command,
            Command::Update(update::Args {
                index: Some("2".into()),
                images: "/rel".into(),
                key: Some("k.key".into()),
                lan: None,
                dry_run: true
            })
        );
        assert_eq!(u.release, None);
        let u = p(&[
            "update",
            "--zenoh",
            "tcp/h:7447",
            "--node",
            "00112233aabbccdd",
            "--key",
            "k",
            "--release",
            "main-latest",
        ])
        .unwrap();
        let Command::Update(a) = u.command else {
            panic!()
        };
        assert_eq!(
            a.lan,
            Some(update::Lan {
                endpoint: "tcp/h:7447".into(),
                node: "00112233aabbccdd".into()
            })
        );
        let rel = u.release.unwrap();
        assert_eq!(
            (rel.tag.as_str(), rel.only.len(), rel.no_attestation),
            ("main-latest", 0, false)
        );
        assert_eq!(rel.dir, PathBuf::from("/home/owner/.cache/mw/releases"));
        assert!(p(&["flash", "--release", "v1"]).unwrap().release.is_some());
    }

    #[test]
    fn fetch_and_update_usage_errors() {
        let e = |words: &[&str]| p(words).unwrap_err();
        assert_eq!(e(&["fetch"]), "fetch needs a release: a tag, or `latest`");
        assert_eq!(e(&["fetch", "a", "b"]), "more than one release named ('b')");
        assert_eq!(
            e(&["fetch", "v1", "--key", "k"]),
            "--key is not an option of `mw fleet fetch`"
        );
        assert_eq!(
            e(&["flash", "--only", "x"]),
            "--only is not an option of `mw fleet flash`"
        );
        assert_eq!(
            e(&["flash", "--no-attestation"]),
            "--no-attestation is not an option of `mw fleet flash`"
        );
        assert_eq!(
            e(&["provision", "--release", "v1"]),
            "--release is not an option of `mw fleet provision`"
        );
        assert_eq!(
            e(&["discover", "--zenoh", "x"]),
            "--zenoh is not an option of `mw fleet discover`"
        );
        assert_eq!(e(&["update", "--release"]), "--release needs a release tag");
        assert_eq!(
            e(&["update", "--repo"]),
            "--repo needs a repository (owner/name)"
        );
        assert_eq!(e(&["fetch", "v1", "--dir"]), "--dir needs a directory");
        assert_eq!(e(&["fetch", "v1", "--only"]), "--only needs a name pattern");
        assert_eq!(e(&["update", "--zenoh"]), "--zenoh needs a Zenoh endpoint");
        assert_eq!(e(&["update", "--node"]), "--node needs a node id");
        assert_eq!(
            e(&["update", "--release", "v1", "--images", "/x"]),
            "--release and --images both name the images: give one"
        );
        assert!(e(&["update", "--zenoh", "tcp/h:1"]).starts_with("--zenoh and --node go together"));
        assert!(
            e(&["update", "--node", "00112233aabbccdd"])
                .starts_with("--zenoh and --node go together")
        );
        assert!(
            e(&[
                "update",
                "1",
                "--zenoh",
                "tcp/h:1",
                "--node",
                "00112233aabbccdd"
            ])
            .starts_with("a board is named by INDEX (USB) or by")
        );
        assert_eq!(
            e(&["flash", "--repo", "o/r"]),
            "--repo names where --release comes from: give --release too"
        );
        // No home to keep a release in.
        let err = parse(&args(&["fetch", "v1"]), &|_| None).unwrap_err();
        assert!(err.starts_with("no place to keep releases"), "{err}");
        assert!(parse(&args(&["flash", "--release", "v1"]), &|_| None).is_err());
    }

    fn release_rig(
        tag: &str,
    ) -> (
        PathBuf,
        release::testnet::FakeNet,
        Vec<(&'static str, String)>,
    ) {
        let cache =
            std::env::temp_dir().join(format!("mw-fleet-mod-rel-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&cache);
        let net = release::testnet::release(
            "v1.2",
            &[
                ("rp-base-rp2040.uf2", b"uf2"),
                ("rp-base-rp2350-1.2-update.uf2", b"update"),
                ("mw-x86_64-linux", b"exe"),
            ],
        );
        let vars = vec![
            ("MW_SELF", "mw".to_string()),
            ("XDG_CACHE_HOME", cache.display().to_string()),
            ("MW_RELEASE_REPO", "o/r".to_string()),
        ];
        (cache, net, vars)
    }

    #[test]
    fn fetch_verifies_and_says_where_the_files_are() {
        let (cache, mut net, vars) = release_rig("fetch");
        let (code, out, err) = go_net(&["fetch", "v1.2"], &vars, &mut Fake::default(), &mut net);
        assert_eq!((code, err.as_str()), (0, ""), "{out}");
        let dir = cache.join("mw/releases/v1.2");
        assert!(
            out.contains("  ok  rp-base-rp2040.uf2  (3 bytes; size, SHA256SUMS)"),
            "{out}"
        );
        assert!(
            out.contains(&format!("2 file(s) verified in {}", dir.display())),
            "{out}"
        );
        assert!(out.contains("next: mw fleet flash --images"), "{out}");
        assert!(dir.join("rp-base-rp2350-1.2-update.uf2").is_file());
        // A release that is not there: status 1, named.
        let (code, _, err) = go_net(&["fetch", "v9"], &vars, &mut Fake::default(), &mut net);
        assert_eq!(code, 1);
        assert_eq!(err, "mw fleet fetch: release v9 of o/r: HTTP 404");
        let _ = std::fs::remove_dir_all(&cache);
    }

    #[test]
    fn a_release_becomes_the_images_of_flash_and_update() {
        let sys = bench("mod-release");
        let root = sys.root().display().to_string();
        let (cache, mut net, vars) = release_rig("images");
        let dir = cache.join("mw/releases/v1.2");
        // The Pico in BOOTSEL is flashed from the fetched release.
        let mut fake = Fake::default().on(" info", 0, INFO, "");
        let (code, out, _) = go_net(
            &["flash", "--release", "v1.2", "--sys-root", &root],
            &vars,
            &mut fake,
            &mut net,
        );
        assert_eq!(code, 0, "{out}");
        assert_eq!(
            fake.seen.last().unwrap(),
            &format!(
                "picotool load -x -f {}",
                dir.join("rp-base-rp2040.uf2").display()
            )
        );
        // The running Pico 2 takes the update image over the protocol.
        let mut fake = Fake::default().on(" info", 0, INFO, "");
        let (code, out, _) = go_net(
            &[
                "update",
                "1",
                "--release",
                "v1.2",
                "--key",
                "k",
                "--sys-root",
                &root,
            ],
            &vars,
            &mut fake,
            &mut net,
        );
        assert_eq!(code, 0, "{out}");
        assert_eq!(
            fake.seen.last().unwrap(),
            &format!(
                "mw ctl --port /dev/ttyACM0 --timeout 300 fw update {} --key k",
                dir.join("rp-base-rp2350-1.2-update.uf2").display()
            )
        );
        // A release that fails verification stops before any board is read.
        net.pages.insert(
            "https://github.com/o/r/releases/download/v1.2/rp-base-rp2040.uf2".into(),
            b"UF2".to_vec(),
        );
        let mut fake = Fake::default();
        let (code, _, err) = go_net(
            &["flash", "--release", "v1.2", "--sys-root", &root],
            &vars,
            &mut fake,
            &mut net,
        );
        assert_eq!(code, 1);
        assert!(
            err.starts_with("mw fleet: release v1.2: rp-base-rp2040.uf2: SHA-256 is"),
            "{err}"
        );
        assert!(fake.seen.is_empty());
        let _ = std::fs::remove_dir_all(&cache);
    }

    #[test]
    fn a_lan_update_reads_no_usb() {
        let sys = bench("mod-lan");
        let root = sys.root().display().to_string();
        let dir = std::env::temp_dir().join(format!("mw-fleet-mod-lan-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("imxrt-base-1.2.slot"), b"slot").unwrap();
        let vars = [
            ("MW_SELF", "mw".to_string()),
            ("MW_NET_TIMEOUT_MS", "900".to_string()),
        ];
        let mut fake = Fake::default().on(" info", 0, "chip: rt1050\n", "");
        let words = [
            "update",
            "--zenoh",
            "tcp/h:7447",
            "--node",
            "00112233aabbccdd",
            "--key",
            "k",
            "--images",
            &dir.display().to_string(),
            "--sys-root",
            &root,
        ];
        let (code, out, _) = go(&words, &vars, &mut fake);
        assert_eq!(code, 0, "{out}");
        assert_eq!(fake.seen.len(), 2, "{:?}", fake.seen);
        assert!(
            fake.seen.iter().all(|l| l
                .starts_with("mw ctl --zenoh tcp/h:7447 --node 00112233aabbccdd --timeout 900")),
            "{:?}",
            fake.seen
        );
        let bad = [("MW_NET_TIMEOUT_MS", "never".to_string())];
        let (code, _, err) = go(&["discover"], &bad, &mut Fake::default());
        assert_eq!(code, 2);
        assert!(err.contains("MW_NET_TIMEOUT_MS"), "{err}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
