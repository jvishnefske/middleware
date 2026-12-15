//! `mw fleet`: the device lifecycle — discover, flash, provision.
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
pub mod run;
pub mod settings;

use std::path::PathBuf;
use std::process::ExitCode;

/// Usage text.
pub const HELP: &str = "\
mw fleet - the device lifecycle: discover, flash, provision

USAGE:
    mw fleet discover [--ask-console]
    mw fleet flash [INDEX] [--chip <CHIP>] [--images <DIR>] [--all] [-n|--dry-run]
    mw fleet provision [INDEX] [--key <KEYFILE>] [-n|--dry-run]
    mw discover | mw flash | mw provision      (the same, shorter)

COMMANDS:
    discover    List the boards on USB, numbered, each with its next step.
                The index is the one flash and provision take.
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

OPTIONS:
    INDEX              a board's number in `mw fleet discover`, or its port,
                       USB serial or chip when that names exactly one
    --chip <CHIP>      the chip to flash where USB does not say (a debug
                       probe's target, a silent board); needs INDEX
    --images <DIR>     where the firmware images are: a directory of release
                       assets, or a source tree with its builds
                       [default: $MW_IMAGES, else the current directory]
    --all              flash also boards already on this ABI
    --key <KEYFILE>    the signing key to pin (mw ctl key new <KEYFILE>)
    -n, --dry-run      print what would be done, and the exact commands;
                       change nothing
    --ask-console      also ask a KD240's console for sys/info. Off by
                       default: a byte that arrives during U-Boot's
                       countdown stops the boot, so only when it has booted
    --sys-root <DIR>   read USB devices from DIR instead of /sys
    -h, --help         print this help

ENVIRONMENT:
    MW_USB_TIMEOUT_MS  one request over a serial port [default: 300]
    MW_ZENOH_ROUTER, MW_ADMIN_URL, MW_AUTH_ISSUER
                       the mesh router, the enrolment server and the sign-in
                       issuer for `provision` of a Linux board; from the
                       environment, else mwctl/remote.env
    MW_PKI_CA | MW_MESH_CA_SHA256
                       the pinned mesh CA (certificate file, or the SHA-256
                       of its DER); nothing is enrolled without one
    MW_SELF            the mw executable to run `ctl` with [default: this one]

Never writes fuses, OTP or option bytes. The MIMXRT1050-EVKB's first image
needs the source tree (`just provision flash`); LAN discovery is
`mw ctl scout`.
";

/// One parsed invocation.
#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Help,
    Discover,
    Flash(flash::Args),
    Provision(provision::Args),
}

/// The command and the options every command shares.
#[derive(Debug, PartialEq, Eq)]
pub struct Parsed {
    pub command: Command,
    pub ask_console: bool,
    pub sys_root: PathBuf,
}

/// Parses the arguments after `mw fleet`. `images_default` is `MW_IMAGES`.
pub fn parse(args: &[String], images_default: Option<String>) -> Result<Parsed, String> {
    let mut it = args.iter().map(String::as_str);
    let sub = match it.next() {
        None => return Err("no command given".into()),
        Some("-h" | "--help" | "help") => {
            return Ok(Parsed {
                command: Command::Help,
                ask_console: false,
                sys_root: PathBuf::new(),
            });
        }
        Some(s @ ("discover" | "flash" | "provision")) => s,
        Some(other) => return Err(format!("unknown command '{other}'")),
    };
    let (mut index, mut chip, mut key, mut images) = (None, None, None, images_default);
    let (mut all, mut dry_run, mut ask_console, mut help) = (false, false, false, false);
    let mut sys_root = PathBuf::from("/sys");
    while let Some(arg) = it.next() {
        let mut value = |what: &str| {
            it.next()
                .map(str::to_string)
                .ok_or_else(|| format!("{arg} needs {what}"))
        };
        let allowed = |subs: &[&str]| {
            if subs.contains(&sub) {
                Ok(())
            } else {
                Err(format!("{arg} is not an option of `mw fleet {sub}`"))
            }
        };
        match arg {
            "-h" | "--help" => help = true,
            "--ask-console" => ask_console = true,
            "--sys-root" => sys_root = PathBuf::from(value("a directory")?),
            "-n" | "--dry-run" => {
                allowed(&["flash", "provision"])?;
                dry_run = true;
            }
            "--all" => {
                allowed(&["flash"])?;
                all = true;
            }
            "--chip" => {
                allowed(&["flash"])?;
                chip = Some(value("a chip")?);
            }
            "--images" => {
                allowed(&["flash"])?;
                images = Some(value("a directory")?);
            }
            "--key" => {
                allowed(&["provision"])?;
                key = Some(value("a key file")?);
            }
            opt if opt.starts_with('-') => return Err(format!("unknown option '{opt}'")),
            target => {
                allowed(&["flash", "provision"])?;
                if index.replace(target.to_string()).is_some() {
                    return Err(format!("more than one board named ('{target}')"));
                }
            }
        }
    }
    if let Some(c) = &chip {
        if !flash::CHIPS.contains(&c.as_str()) {
            return Err(format!(
                "--chip {c}: not a chip of this middleware ({})",
                flash::CHIPS.join(", ")
            ));
        }
        if index.is_none() {
            return Err("--chip names one device's chip: give that device's index too".into());
        }
    }
    let command = match sub {
        _ if help => Command::Help,
        "discover" => Command::Discover,
        "flash" => Command::Flash(flash::Args {
            index,
            chip,
            images: PathBuf::from(
                images
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| ".".into()),
            ),
            all,
            dry_run,
        }),
        _ => Command::Provision(provision::Args {
            index,
            key,
            dry_run,
        }),
    };
    Ok(Parsed {
        command,
        ask_console,
        sys_root,
    })
}

/// Everything `mw fleet` touches outside its own logic.
pub struct Deps<'a> {
    /// The process environment.
    pub var: &'a dyn Fn(&str) -> Option<String>,
    pub run: &'a mut dyn run::Runner,
    pub http: &'a mut dyn provision::Http,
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
    let parsed = match parse(args, (d.var)("MW_IMAGES")) {
        Ok(p) => p,
        Err(e) => {
            (d.err)(format!("mw fleet: {e}\n\n{HELP}"));
            return 2;
        }
    };
    if parsed.command == Command::Help {
        (d.out)(HELP.trim_end().to_string());
        return 0;
    }
    let timeout_ms = match boards::usb_timeout_ms(d.var) {
        Ok(ms) => ms,
        Err(e) => {
            (d.err)(format!("mw fleet: {e}"));
            return 2;
        }
    };
    let mw = run::self_exe(d.var);
    let found = boards::discover(&parsed.sys_root, &mw, timeout_ms, parsed.ask_console, d.run);
    match parsed.command {
        Command::Help => 0,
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
        parse(&args(words), None)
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
        let images =
            |words: &[&str], env: Option<&str>| match parse(&args(words), env.map(str::to_string))
                .unwrap()
                .command
            {
                Command::Flash(a) => a.images,
                other => panic!("{other:?}"),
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
        fn post_json(
            &mut self,
            _: &str,
            _: &str,
            _: &str,
        ) -> Result<(u16, String), provision::HttpError> {
            Err(provision::HttpError::Unreachable(
                "no server in this test".into(),
            ))
        }
    }

    /// Runs `mw fleet <words>` with a fake runner and environment.
    fn go(words: &[&str], vars: &[(&str, String)], fake: &mut Fake) -> (u8, String, String) {
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let var = |k: &str| vars.iter().find(|(n, _)| *n == k).map(|(_, v)| v.clone());
        let code = {
            let mut d = Deps {
                var: &var,
                run: fake,
                http: &mut NoHttp,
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
}
