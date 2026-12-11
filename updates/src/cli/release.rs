//! `mw-release`: signs a release with the root key and publishes it to
//! the updates channel ([`crate::publish`]), or lists what the channel
//! has.
//!
//! ```text
//! mw-release publish --channel <c> --target <chip|any> --kind fw|payload|os
//!                    [--version <n | major.minor>] (--key <seed file> | --pkcs11 <label>) <file>
//! mw-release latest --channel <c> --target <chip>
//! mw-release sign --channel <c> --target <chip|any> --kind fw|payload|os
//!                 [--version <n | major.minor>] (--key <seed file> | --pkcs11 <label>)
//!                 --out <cert file> <file>
//! ```
//!
//! `sign` publishes nothing: it writes the signed release (`[cert][sig]`,
//! the commit body) to `--out`, for an install without the channel, e.g.
//! `mwctl os update <image> <cert file> --version <n>` on a claimed node.
//!
//! The route is the updater's (`MW_UPDATES_HOST`, `MW_UPDATES_ADDR` or
//! `MW_UPDATES_ENDPOINT`) with `MW_ZENOH_CREDENTIALS`; the token PIN is
//! read as `mwctl` reads it (`PKCS11_PIN` or `~/.env`).

use std::process::ExitCode;
use std::time::{Duration, SystemTime};

use middleware::loader::release::CertKind;

use crate::client::Client;
use crate::config::{credentials, route};
use crate::publish::{current_version, prepare, publish, settle_version, sign};
use mwctl::fw::{format_version, parse_version};
use mwctl::pkcs11::{self, Location, Pkcs11Signer};
use mwctl::sign::{Seed, Signer};

const HELP: &str = "usage:
  mw-release publish --channel <c> --target <chip|any> --kind fw|payload|os
                     [--version <n | major.minor>] (--key <seed file> | --pkcs11 <label>) <file>
  mw-release latest --channel <c> --target <chip>
  mw-release sign --channel <c> --target <chip|any> --kind fw|payload|os
                  [--version <n | major.minor>] (--key <seed file> | --pkcs11 <label>)
                  --out <cert file> <file>
env: MW_UPDATES_HOST | MW_UPDATES_ENDPOINT, MW_UPDATES_ADDR, MW_ZENOH_CREDENTIALS,
     PKCS11_MODULE, PKCS11_TOKEN, PKCS11_PIN
";

#[derive(Default)]
struct Args {
    channel: Option<String>,
    target: Option<String>,
    kind: Option<String>,
    version: Option<String>,
    key: Option<String>,
    pkcs11: Option<String>,
    out: Option<String>,
    file: Option<String>,
}

fn parse(args: &[String]) -> Result<Args, String> {
    let mut a = Args::default();
    let mut it = args.iter();
    while let Some(x) = it.next() {
        let mut val = || it.next().cloned().ok_or(format!("{x} needs a value"));
        match x.as_str() {
            "--channel" => a.channel = Some(val()?),
            "--target" => a.target = Some(val()?),
            "--kind" => a.kind = Some(val()?),
            "--version" => a.version = Some(val()?),
            "--key" => a.key = Some(val()?),
            "--pkcs11" => a.pkcs11 = Some(val()?),
            "--out" => a.out = Some(val()?),
            f if f.starts_with("--") => return Err(format!("unknown flag {f}")),
            f => a.file = Some(f.to_owned()),
        }
    }
    Ok(a)
}

fn signer(a: &Args) -> Result<Box<dyn Signer>, String> {
    match (&a.key, &a.pkcs11) {
        (Some(path), None) => {
            let bytes = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
            Ok(Box::new(
                Seed::from_file_bytes(&bytes).map_err(|e| e.to_string())?,
            ))
        }
        (None, Some(label)) => {
            let at = Location::from_settings();
            let pin = pkcs11::pin(pkcs11::ENV_PIN).map_err(|e| e.to_string())?;
            let s = Pkcs11Signer::open(&at, label, &pin).map_err(|e| e.to_string())?;
            eprintln!("signing with {s:?} via {}", at.module.display());
            Ok(Box::new(s))
        }
        _ => Err("exactly one of --key and --pkcs11".into()),
    }
}

/// The release's `--version`, as `n` or `major.minor`.
fn version_arg(a: &Args) -> Result<Option<middleware::loader::trust::Version>, String> {
    a.version
        .as_ref()
        .map(|v| {
            parse_version(v)
                .or_else(|| v.parse().ok().map(middleware::loader::trust::Version))
                .ok_or_else(|| "--version: n or major.minor".to_owned())
        })
        .transpose()
}

/// `sign`: the release of `--kind` for `target` on `channel`, signed by the
/// root key and written to `--out` (`[cert][sig]`); nothing is published.
fn sign_to_file(a: &Args, channel: &str, target: &str) -> Result<(), String> {
    let kind = a
        .kind
        .as_deref()
        .and_then(CertKind::from_name)
        .ok_or("--kind fw|payload|os|native")?;
    let out = a.out.clone().ok_or("--out <cert file> is required")?;
    let path = a.file.clone().ok_or("the image file is required")?;
    let file = std::fs::read(&path).map_err(|e| format!("{path}: {e}"))?;
    let prepared = prepare(kind, &file, version_arg(a)?, SystemTime::now())?;
    let release = sign(kind, channel, target, &prepared, signer(a)?.as_ref())?;
    std::fs::write(&out, release.body()).map_err(|e| format!("{out}: {e}"))?;
    let c = release.cert();
    eprintln!(
        "signed {} {} for {target} on {channel}: {} bytes sha256 {} -> {out}",
        c.kind.name(),
        c.version.0,
        c.len,
        crate::hex(&c.sha256)
    );
    Ok(())
}

async fn run(args: &[String]) -> Result<(), String> {
    let cmd = args.first().map(String::as_str).ok_or("no command")?;
    let a = parse(&args[1..])?;
    let channel = a.channel.clone().ok_or("--channel is required")?;
    let target = a.target.clone().ok_or("--target is required")?;
    if cmd == "sign" {
        return sign_to_file(&a, &channel, &target);
    }
    let env = |k: &str| std::env::var(k).ok();
    let route = route(&env).map_err(|e| e.to_string())?;
    let creds = credentials(&env, &|p| std::fs::read_to_string(p)).map_err(|e| e.to_string())?;
    match cmd {
        "latest" => {
            let client = Client::connect(&route, creds.as_ref())
                .await
                .map_err(|e| e.to_string())?;
            for r in client
                .latest(&channel, &target)
                .await
                .map_err(|e| e.to_string())?
            {
                let c = r.cert();
                let v = match c.kind {
                    CertKind::Firmware => format_version(c.version),
                    CertKind::Payload | CertKind::Os | CertKind::Native => c.version.0.to_string(),
                };
                println!(
                    "{} {v} {} bytes sha256 {}",
                    c.kind.name(),
                    c.len,
                    crate::hex(&c.sha256)
                );
            }
            Ok(())
        }
        "publish" => {
            let kind = a
                .kind
                .as_deref()
                .and_then(CertKind::from_name)
                .ok_or("--kind fw|payload|os|native")?;
            let path = a.file.clone().ok_or("the image file is required")?;
            let file = tokio::fs::read(&path)
                .await
                .map_err(|e| format!("{path}: {e}"))?;
            let version = match &a.version {
                None => None,
                Some(v) => Some(
                    parse_version(v)
                        .or_else(|| v.parse().ok().map(middleware::loader::trust::Version))
                        .ok_or("--version: n or major.minor")?,
                ),
            };
            let mut prepared = prepare(kind, &file, version, SystemTime::now())?;
            let client = Client::connect(&route, creds.as_ref())
                .await
                .map_err(|e| e.to_string())?;
            // Only releases the signer (the root) made count: the server
            // is not trusted to report versions.
            let signer = signer(&a)?;
            let latest = client
                .latest(&channel, &target)
                .await
                .map_err(|e| format!("reading the channel: {e}"))?;
            let current = current_version(&latest, kind, &channel, &target, &signer.public_key());
            settle_version(kind, version, &mut prepared, current)?;
            let release = sign(kind, &channel, &target, &prepared, &*signer)?;
            publish(&client, &release, &prepared.image, Duration::from_secs(20)).await?;
            println!(
                "published {} {} for {channel}/{target} ({} bytes)",
                kind.name(),
                prepared.version.0,
                prepared.image.len()
            );
            Ok(())
        }
        other => Err(format!("unknown command {other}")),
    }
}

/// `mw-release`'s entry: argv after the program name, the process's exit
/// code. No arguments, or `-h`/`--help` first, prints [`HELP`] to stdout
/// and succeeds; everything else is the binary's behavior unchanged.
pub fn release_cli_main(args: Vec<String>) -> ExitCode {
    if args.is_empty() || args[0] == "-h" || args[0] == "--help" {
        print!("{HELP}");
        return ExitCode::SUCCESS;
    }
    super::runtime().block_on(async {
        match run(&args).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("mw-release: {e}");
                ExitCode::FAILURE
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(args: &[&str]) -> Vec<String> {
        args.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn parse_reads_flags_and_the_positional_file() {
        let a = parse(&v(&[
            "--channel",
            "stable",
            "--target",
            "any",
            "--kind",
            "os",
            "--version",
            "7",
            "--key",
            "/k",
            "--out",
            "/o",
            "image.bin",
        ]))
        .unwrap();
        assert_eq!(
            (a.channel.as_deref(), a.target.as_deref(), a.kind.as_deref()),
            (Some("stable"), Some("any"), Some("os"))
        );
        assert_eq!(
            (a.version.as_deref(), a.key.as_deref(), a.out.as_deref()),
            (Some("7"), Some("/k"), Some("/o"))
        );
        assert_eq!(a.file.as_deref(), Some("image.bin"));
        assert!(
            parse(&v(&["--bogus"]))
                .err()
                .unwrap()
                .contains("unknown flag")
        );
        assert!(
            parse(&v(&["--channel"]))
                .err()
                .unwrap()
                .contains("--channel needs a value")
        );
    }

    #[test]
    fn version_arg_takes_n_or_major_minor() {
        let of = |s: &str| {
            version_arg(&Args {
                version: Some(s.to_owned()),
                ..Args::default()
            })
        };
        assert_eq!(of("7").unwrap().unwrap().0, 7);
        assert!(of("1.2").unwrap().is_some());
        assert!(of("abc").err().unwrap().contains("--version"));
        assert!(version_arg(&Args::default()).unwrap().is_none());
    }

    #[test]
    fn signer_wants_exactly_one_key_source() {
        let both = Args {
            key: Some("/k".into()),
            pkcs11: Some("l".into()),
            ..Args::default()
        };
        assert!(
            signer(&both)
                .err()
                .unwrap()
                .contains("exactly one of --key and --pkcs11")
        );
        assert!(signer(&Args::default()).is_err());
        let missing = Args {
            key: Some("/no/such/seed".into()),
            ..Args::default()
        };
        assert!(signer(&missing).err().unwrap().contains("/no/such/seed"));
    }

    #[test]
    fn help_names_the_commands_and_the_environment() {
        assert!(HELP.starts_with("usage:"));
        for name in [
            "publish",
            "latest",
            "sign",
            "MW_UPDATES_HOST",
            "MW_UPDATES_ENDPOINT",
            "MW_UPDATES_ADDR",
            "MW_ZENOH_CREDENTIALS",
            "PKCS11_PIN",
        ] {
            assert!(HELP.contains(name), "{name}");
        }
    }
}
