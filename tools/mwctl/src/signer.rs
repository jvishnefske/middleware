//! The payload signer, named once.
//!
//! Every command that signs (a payload or firmware commit, a binding, a
//! control request, a claim) takes its key from `--key <KEYFILE>` or
//! `--pkcs11 <LABEL>`. Without either it takes the signer setting:
//! [`ENV`] (`MW_SIGNER`), else `signer = "..."` in [`CONFIG_FILE`] in
//! mwctl's configuration directory ([`config_dir`]: `$XDG_CONFIG_HOME/mwctl`,
//! else `~/.config/mwctl`, where `auth.json` is kept). The command line wins
//! over `MW_SIGNER`, and `MW_SIGNER` over the file; an empty `MW_SIGNER` is
//! unset.
//!
//! A value is `pkcs11:<LABEL>` (a key in a PKCS#11 token), `file:<PATH>` or
//! a bare path (a 32-byte Ed25519 seed file). A mesh identity key
//! (`p256:`) is refused: it signs certificate requests, not payloads or
//! control requests. Any other `<word>:` prefix is refused as well, so a
//! typo is not read as a file name; a path with a colon is `file:<PATH>`.
//!
//! [`load`] reads the setting through the functions it is given (the
//! environment and a file reader), so it is tested without the real home
//! directory. A bad value is an error that names where it came from, and is
//! reported only by a command that needs a signer.
//!
//! [`explain_refusal`] is the other half: when a claimed board refuses a
//! signed request, it asks the board which key it pinned (one
//! `sys/trust/info`, after the refusal only) and says how that differs from
//! the signer in effect.

use crate::cli::KeySpec;
use crate::device::Device;
use crate::error::Error;
use crate::link::Endpoint;
use crate::sign::hex;
use middleware::HandlerError;
use middleware::loader::trust::{PublicKey, TrustInfo, TrustState};
use std::fmt;
use std::path::{Path, PathBuf};

/// The environment variable that names the signer.
pub const ENV: &str = "MW_SIGNER";
/// The file in [`config_dir`] whose `signer` key names the signer.
pub const CONFIG_FILE: &str = "config.toml";
/// How to name a signer, for the errors of commands that need one.
pub const HOW: &str = "set MW_SIGNER (pkcs11:<LABEL> or a key file) or pass --key/--pkcs11";

/// Where the signer in effect was named.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// `--key` or `--pkcs11` on the command line.
    Flag,
    /// [`ENV`].
    Env,
    /// The `signer` key of this configuration file.
    Config(PathBuf),
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Source::Flag => f.write_str("the command line (--key/--pkcs11)"),
            Source::Env => f.write_str(ENV),
            Source::Config(p) => write!(f, "{}", p.display()),
        }
    }
}

/// The signer in effect and where it was named.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Setting {
    /// The key.
    pub key: KeySpec,
    /// Where it was named.
    pub source: Source,
}

/// The signer a value names: `pkcs11:<LABEL>`, `file:<PATH>` or a path.
pub fn parse_value(value: &str) -> Result<KeySpec, String> {
    if value.is_empty() {
        return Err("empty: give pkcs11:<LABEL>, file:<PATH> or a key file".into());
    }
    if let Some(label) = value.strip_prefix("pkcs11:") {
        if label.is_empty() {
            return Err("pkcs11: needs a token key label, e.g. pkcs11:mw-release".into());
        }
        return Ok(KeySpec::Pkcs11(label.to_owned()));
    }
    if let Some(path) = value.strip_prefix("file:") {
        if path.is_empty() {
            return Err("file: needs a key file path".into());
        }
        return Ok(KeySpec::File(PathBuf::from(path)));
    }
    if let Some((kind, _)) = value.split_once(':') {
        // A one-letter prefix is a drive letter, not a kind.
        let word = kind.len() > 1
            && kind
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        if word {
            if matches!(kind, "p256" | "mesh") {
                return Err(format!(
                    "'{value}' is a mesh identity key, which signs certificate requests, not \
                     payloads or control requests: name an Ed25519 key file or a token key"
                ));
            }
            return Err(format!(
                "unknown signer kind '{kind}:' in '{value}': give pkcs11:<LABEL>, file:<PATH> \
                 or a key file"
            ));
        }
    }
    Ok(KeySpec::File(PathBuf::from(value)))
}

/// `key` in the setting's own syntax: `pkcs11:<LABEL>` or `file:<PATH>`.
pub fn describe(key: &KeySpec) -> String {
    match key {
        KeySpec::File(p) => format!("file:{}", p.display()),
        KeySpec::Pkcs11(l) => format!("pkcs11:{l}"),
        KeySpec::P256File(p) => format!("p256:{}", p.display()),
    }
}

/// mwctl's configuration directory: `$XDG_CONFIG_HOME/mwctl`, else
/// `$HOME/.config/mwctl`; `None` when neither is set. `var` looks a name
/// up in the environment.
pub fn config_dir(var: impl Fn(&str) -> Option<String>) -> Option<PathBuf> {
    var("XDG_CONFIG_HOME")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            var("HOME")
                .filter(|s| !s.is_empty())
                .map(|h| PathBuf::from(h).join(".config"))
        })
        .map(|base| base.join("mwctl"))
}

/// The value of the top-level `signer` key in the TOML text `text`, or
/// `None` when there is none. Only that key is read: a basic or literal
/// string on one line, before the first table header. Other keys are
/// skipped unread.
pub fn config_value(text: &str) -> Result<Option<String>, String> {
    let mut found = None;
    for (n, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.starts_with('[') {
            break;
        }
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if key != "signer" && key != "\"signer\"" && key != "'signer'" {
            continue;
        }
        let at = |why: String| format!("line {}: signer: {why}", n + 1);
        if found.is_some() {
            return Err(at("given twice".into()));
        }
        found = Some(toml_string(value.trim()).map_err(at)?);
    }
    Ok(found)
}

/// One TOML string and an optional comment after it.
fn toml_string(s: &str) -> Result<String, String> {
    let not_string = || "must be a string, e.g. signer = \"pkcs11:mw-release\"".to_string();
    let mut chars = s.chars();
    let quote = chars.next().ok_or_else(not_string)?;
    if quote != '"' && quote != '\'' {
        return Err(not_string());
    }
    let mut out = String::new();
    loop {
        match chars.next() {
            None => return Err("the string is not closed on its line".into()),
            Some(c) if c == quote => break,
            Some('\\') if quote == '"' => match chars.next() {
                Some('\\') => out.push('\\'),
                Some('"') => out.push('"'),
                Some('t') => out.push('\t'),
                Some(c) => return Err(format!("escape '\\{c}' is not supported here")),
                None => return Err("the string is not closed on its line".into()),
            },
            Some(c) => out.push(c),
        }
    }
    let rest = chars.as_str().trim_start();
    if !rest.is_empty() && !rest.starts_with('#') {
        return Err(format!("unexpected '{rest}' after the string"));
    }
    Ok(out)
}

/// The signer setting from `env` (the value of [`ENV`]) and `config` (a
/// configuration file's path and text), flags aside: `env` when it is set
/// and not empty, else the file's `signer`, else `None`.
pub fn resolve(
    env: Option<&str>,
    config: Option<(&Path, &str)>,
) -> Result<Option<Setting>, String> {
    if let Some(v) = env.filter(|v| !v.is_empty()) {
        let key = parse_value(v).map_err(|e| format!("{ENV}: {e}"))?;
        return Ok(Some(Setting {
            key,
            source: Source::Env,
        }));
    }
    let Some((path, text)) = config else {
        return Ok(None);
    };
    let at = |e: String| format!("{}: {e}", path.display());
    let Some(v) = config_value(text).map_err(at)? else {
        return Ok(None);
    };
    let key = parse_value(&v).map_err(|e| at(format!("signer: {e}")))?;
    Ok(Some(Setting {
        key,
        source: Source::Config(path.to_owned()),
    }))
}

/// [`resolve`] with the environment `var` and the file reader `read`. The
/// file is read only when [`ENV`] is unset or empty; a missing file is no
/// setting, any other read error is an error naming the file.
pub fn load(
    var: impl Fn(&str) -> Option<String>,
    read: impl Fn(&Path) -> std::io::Result<String>,
) -> Result<Option<Setting>, String> {
    if let Some(v) = var(ENV).filter(|v| !v.is_empty()) {
        return resolve(Some(&v), None);
    }
    let Some(path) = config_dir(&var).map(|d| d.join(CONFIG_FILE)) else {
        return Ok(None);
    };
    match read(&path) {
        Ok(text) => resolve(None, Some((&path, &text))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

/// What a claimed board's refusal means for the signer: `None` when the
/// board is unclaimed or pinned the signer's own key (the refusal is about
/// something else, a version or a counter), else one sentence naming the
/// pinned key and the signer's, as `key pub` prints them.
pub fn refusal_note(trust: &TrustInfo, signer: Option<(&KeySpec, &PublicKey)>) -> Option<String> {
    let TrustState::Claimed { key: pinned, .. } = trust.state else {
        return None;
    };
    let pinned_hex = hex(pinned.as_bytes());
    match signer {
        Some((_, public)) if *public == pinned => None,
        Some((spec, public)) => Some(format!(
            "this board trusts {pinned_hex} ({}); your signer {} is {} ({})",
            pinned.kind().name(),
            describe(spec),
            hex(public.as_bytes()),
            public.kind().name()
        )),
        None => Some(format!(
            "this board is claimed (it trusts {pinned_hex}, {}) and requires a signer: {HOW}",
            pinned.kind().name()
        )),
    }
}

/// The key `cmd` signs with, when its request is one a claimed board
/// takes only signed on this link (`remote`: over ESP-NOW or Zenoh):
/// `Some(None)` when that request went unsigned. `None` for a request that
/// is not about the signer: a read, or an unsigned bind, start or stop over
/// a serial port, which a claimed board takes from whoever holds the cable.
pub fn signed_request(cmd: &crate::cli::Cmd, remote: bool) -> Option<Option<&KeySpec>> {
    use crate::cli::Cmd;
    match cmd {
        Cmd::Upload { key, .. } | Cmd::FwUpdate { key, .. } | Cmd::NativeInstall { key, .. } => {
            Some(key.as_ref())
        }
        Cmd::TrustClaim { key } => Some(Some(key)),
        Cmd::Bind { key, .. } if key.is_some() || remote => Some(key.as_ref()),
        Cmd::Start { key, .. }
        | Cmd::Stop { key, .. }
        | Cmd::FwReboot { key }
        | Cmd::FwConfirm { key }
        | Cmd::FwAbort { key }
        | Cmd::OsReboot { key }
        | Cmd::OsConfirm { key }
        | Cmd::OsAbort { key }
        | Cmd::NativeStart { key }
        | Cmd::NativeStop { key }
            if remote =>
        {
            Some(key.as_ref())
        }
        _ => None,
    }
}

/// `err` with [`refusal_note`] attached ([`Error::Untrusted`]) when it is a
/// `Denied` and the board's `sys/trust/info` says the signer is not the key
/// it pinned. Any other error, or a failed `sys/trust/info`, is returned
/// unchanged. Called after a refusal only, so a success costs no request.
pub fn explain_refusal<L: Endpoint>(
    dev: &mut Device<L>,
    err: Error,
    signer: Option<(&KeySpec, &PublicKey)>,
) -> Error {
    if err.status() != Some(HandlerError::Denied) {
        return err;
    }
    let Ok(trust) = dev.trust_info() else {
        return err;
    };
    match refusal_note(&trust, signer) {
        Some(note) => Error::Untrusted {
            cause: Box::new(err),
            note,
        },
        None => err,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::UploadOptions;
    use crate::fake::FakeDevice;
    use crate::link::{Link, Timeouts};
    use crate::sign::tests::vector_seed;
    use crate::sign::{Seed, sign_commit};
    use middleware::loader::trust::Version;
    use std::collections::HashMap;
    use std::time::Duration;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let m: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |k| m.get(k).cloned()
    }

    fn files(pairs: &[(&str, &str)]) -> impl Fn(&Path) -> std::io::Result<String> + use<> {
        let m: HashMap<PathBuf, String> = pairs
            .iter()
            .map(|(k, v)| (PathBuf::from(k), (*v).to_owned()))
            .collect();
        move |p| {
            m.get(p)
                .cloned()
                .ok_or_else(|| std::io::ErrorKind::NotFound.into())
        }
    }

    #[test]
    fn a_value_names_a_token_key_or_a_key_file() {
        assert_eq!(
            parse_value("pkcs11:mw-payload"),
            Ok(KeySpec::Pkcs11("mw-payload".into()))
        );
        assert_eq!(
            parse_value("file:/k/release.key"),
            Ok(KeySpec::File("/k/release.key".into()))
        );
        assert_eq!(
            parse_value("/k/release.key"),
            Ok(KeySpec::File("/k/release.key".into()))
        );
        assert_eq!(parse_value("rel.key"), Ok(KeySpec::File("rel.key".into())));
        // A path with a colon is given as file:.
        assert_eq!(parse_value("file:a:b"), Ok(KeySpec::File("a:b".into())));
        assert_eq!(parse_value("C:\\k"), Ok(KeySpec::File("C:\\k".into())));
        assert_eq!(parse_value("./a:b"), Ok(KeySpec::File("./a:b".into())));
    }

    #[test]
    fn a_mesh_key_an_unknown_kind_or_nothing_is_refused() {
        for (v, why) in [
            ("p256:/k/id.key", "mesh identity key"),
            ("mesh:/k/id.key", "mesh identity key"),
            ("pkcs:mw", "unknown signer kind 'pkcs:'"),
            ("pkcs11:", "label"),
            ("file:", "path"),
            ("", "empty"),
        ] {
            let e = parse_value(v).unwrap_err();
            assert!(e.contains(why), "{v}: {e}");
        }
    }

    #[test]
    fn describe_is_the_settings_own_syntax() {
        for v in ["pkcs11:mw-payload", "file:/k/a.key"] {
            assert_eq!(describe(&parse_value(v).unwrap()), v);
        }
        assert_eq!(describe(&KeySpec::File("a.key".into())), "file:a.key");
    }

    #[test]
    fn the_config_directory_is_xdg_else_home() {
        assert_eq!(
            config_dir(env(&[("XDG_CONFIG_HOME", "/x"), ("HOME", "/h")])),
            Some(PathBuf::from("/x/mwctl"))
        );
        assert_eq!(
            config_dir(env(&[("XDG_CONFIG_HOME", ""), ("HOME", "/h")])),
            Some(PathBuf::from("/h/.config/mwctl"))
        );
        assert_eq!(config_dir(env(&[])), None);
    }

    #[test]
    fn the_config_file_gives_the_top_level_signer_string() {
        let ok = |t: &str| config_value(t).unwrap();
        assert_eq!(ok(""), None);
        assert_eq!(ok("other = 1\n"), None);
        assert_eq!(
            ok("# mwctl\nsigner = \"pkcs11:mw-payload\"\n"),
            Some("pkcs11:mw-payload".into())
        );
        assert_eq!(
            ok("  signer='/k/a.key'   # the bench key\n"),
            Some("/k/a.key".into())
        );
        assert_eq!(
            ok("signer = \"a\\\\b \\\"c\\\"\""),
            Some("a\\b \"c\"".into())
        );
        assert_eq!(ok("\"signer\" = \"x\""), Some("x".into()));
        // A key in a table is another key.
        assert_eq!(ok("[remote]\nsigner = \"x\"\n"), None);
        assert_eq!(ok("signers = \"x\"\n"), None);
    }

    #[test]
    fn a_config_value_that_is_not_one_string_is_an_error_with_its_line() {
        for (t, why) in [
            ("signer = pkcs11:mw", "line 1: signer: must be a string"),
            (
                "\nsigner = \"open",
                "line 2: signer: the string is not closed",
            ),
            ("signer = \"a\" b", "unexpected 'b'"),
            ("signer = \"\\u0041\"", "escape '\\u'"),
            (
                "signer = \"a\"\nsigner = \"b\"",
                "line 2: signer: given twice",
            ),
        ] {
            let e = config_value(t).unwrap_err();
            assert!(e.contains(why), "{t:?}: {e}");
        }
    }

    #[test]
    fn mw_signer_wins_over_the_file_and_an_empty_one_is_unset() {
        let path = Path::new("/x/mwctl/config.toml");
        let file = Some((path, "signer = \"file:/k/b.key\"\n"));
        assert_eq!(
            resolve(Some("pkcs11:mw"), file),
            Ok(Some(Setting {
                key: KeySpec::Pkcs11("mw".into()),
                source: Source::Env
            }))
        );
        assert_eq!(
            resolve(Some(""), file),
            Ok(Some(Setting {
                key: KeySpec::File("/k/b.key".into()),
                source: Source::Config(path.into())
            }))
        );
        assert_eq!(resolve(None, None), Ok(None));
        assert_eq!(resolve(None, Some((path, "x = 1"))), Ok(None));
    }

    #[test]
    fn a_bad_value_names_where_it_came_from() {
        let e = resolve(Some("p256:id.key"), None).unwrap_err();
        assert!(
            e.starts_with("MW_SIGNER: ") && e.contains("mesh identity"),
            "{e}"
        );
        let path = Path::new("/x/mwctl/config.toml");
        let e = resolve(None, Some((path, "signer = \"nope:x\""))).unwrap_err();
        assert!(
            e.starts_with("/x/mwctl/config.toml: signer: unknown signer kind"),
            "{e}"
        );
        let e = resolve(None, Some((path, "signer = 3"))).unwrap_err();
        assert!(
            e.starts_with("/x/mwctl/config.toml: line 1: signer:"),
            "{e}"
        );
    }

    #[test]
    fn load_reads_the_environment_then_the_file_in_the_config_directory() {
        let cfg = files(&[("/x/mwctl/config.toml", "signer = \"pkcs11:mw-payload\"")]);
        assert_eq!(
            load(env(&[("XDG_CONFIG_HOME", "/x")]), &cfg),
            Ok(Some(Setting {
                key: KeySpec::Pkcs11("mw-payload".into()),
                source: Source::Config("/x/mwctl/config.toml".into())
            }))
        );
        assert_eq!(
            load(env(&[("XDG_CONFIG_HOME", "/x"), (ENV, "/k/a.key")]), &cfg),
            Ok(Some(Setting {
                key: KeySpec::File("/k/a.key".into()),
                source: Source::Env
            }))
        );
        // No file, or no directory: no setting.
        assert_eq!(load(env(&[("HOME", "/h")]), &cfg), Ok(None));
        assert_eq!(load(env(&[]), &cfg), Ok(None));
        // MW_SIGNER set: the file is not read at all.
        let never = |_: &Path| -> std::io::Result<String> { panic!("read") };
        assert!(load(env(&[(ENV, "pkcs11:a")]), never).is_ok());
        // A file that cannot be read is an error naming it.
        let denied = |_: &Path| -> std::io::Result<String> {
            Err(std::io::ErrorKind::PermissionDenied.into())
        };
        let e = load(env(&[("HOME", "/h")]), denied).unwrap_err();
        assert!(e.starts_with("/h/.config/mwctl/config.toml: "), "{e}");
    }

    #[test]
    fn only_requests_a_claimed_board_takes_signed_are_about_the_signer() {
        use crate::cli::Cmd;
        let k = KeySpec::Pkcs11("mw".into());
        let upload = |key: Option<KeySpec>| Cmd::Upload {
            file: "a.wasm".into(),
            start: false,
            corrupt_chunk: None,
            key,
            version: None,
        };
        assert_eq!(signed_request(&upload(None), false), Some(None));
        assert_eq!(
            signed_request(&upload(Some(k.clone())), false),
            Some(Some(&k))
        );
        assert_eq!(
            signed_request(&Cmd::TrustClaim { key: k.clone() }, false),
            Some(Some(&k))
        );
        let start = Cmd::Start {
            key: None,
            counter: None,
        };
        assert_eq!(
            signed_request(&start, false),
            None,
            "serial start is unsigned"
        );
        assert_eq!(signed_request(&start, true), Some(None));
        let bind = |key: Option<KeySpec>| Cmd::Bind {
            file: "a.wasm".into(),
            specs: vec![],
            key,
            version: None,
        };
        assert_eq!(signed_request(&bind(None), false), None);
        assert_eq!(signed_request(&bind(None), true), Some(None));
        assert_eq!(
            signed_request(&bind(Some(k.clone())), false),
            Some(Some(&k))
        );
        assert_eq!(signed_request(&Cmd::FwReboot { key: None }, false), None);
        assert_eq!(
            signed_request(&Cmd::OsAbort { key: None }, true),
            Some(None)
        );
        assert_eq!(signed_request(&Cmd::Info, true), None);
        assert_eq!(signed_request(&Cmd::TrustInfo, false), None);
    }

    #[test]
    fn sources_print_as_the_place_to_change() {
        assert_eq!(Source::Env.to_string(), "MW_SIGNER");
        assert_eq!(
            Source::Config("/x/mwctl/config.toml".into()).to_string(),
            "/x/mwctl/config.toml"
        );
        assert!(Source::Flag.to_string().contains("--key/--pkcs11"));
    }

    fn device(fake: FakeDevice) -> Device<Link<FakeDevice>> {
        let t = Timeouts {
            request: Duration::from_millis(50),
            settle: Duration::from_millis(50),
            begin: Duration::from_millis(50),
            retries: 1,
        };
        Device::new(Link::new(fake, t))
    }

    fn image() -> Vec<u8> {
        (0..300u32).map(|i| (i * 7 + 3) as u8).collect()
    }

    /// Uploads `image()` signed by `key` (or unsigned) as version `v`.
    fn upload(d: &mut Device<Link<FakeDevice>>, key: Option<&Seed>, v: u32) -> Result<(), Error> {
        let auth = key.map(|k| sign_commit(&image(), k, Version(v)).unwrap());
        d.upload(
            &image(),
            UploadOptions {
                auth,
                ..UploadOptions::default()
            },
            |_| {},
        )
    }

    #[test]
    fn a_refusal_by_a_board_that_pinned_another_key_names_both_keys() {
        let pinned = vector_seed();
        let mine = Seed::new([42; 32]);
        let mut d =
            device(FakeDevice::new("esp32s3", "0.1.0", 4096, true).with_claim(pinned.public_key()));
        let err = upload(&mut d, Some(&mine), 5).unwrap_err();
        let spec = KeySpec::Pkcs11("mw-payload".into());
        let before = d.link().transport().requests();
        let err = explain_refusal(&mut d, err, Some((&spec, &mine.public_key())));
        assert_eq!(
            d.link().transport().requests(),
            before + 1,
            "one sys/trust/info"
        );
        let s = err.to_string();
        assert!(
            s.contains(&format!(
                "this board trusts {} (ed25519); your signer pkcs11:mw-payload is {} (ed25519)",
                hex(pinned.public_key().as_bytes()),
                hex(mine.public_key().as_bytes())
            )),
            "{s}"
        );
        assert!(
            s.contains("sys/loader/commit"),
            "the device's answer is kept: {s}"
        );
        assert_eq!((err.code(), err.exit_status()), ("untrusted_signer", 4));
        assert_eq!(err.status(), Some(HandlerError::Denied));
    }

    #[test]
    fn an_unsigned_request_to_a_claimed_board_is_told_to_name_a_signer() {
        let pinned = vector_seed();
        let mut d =
            device(FakeDevice::new("esp32s3", "0.1.0", 4096, true).with_claim(pinned.public_key()));
        let err = upload(&mut d, None, 0).unwrap_err();
        let s = explain_refusal(&mut d, err, None).to_string();
        assert!(
            s.contains(&format!(
                "this board is claimed (it trusts {}, ed25519) and requires a signer: set MW_SIGNER",
                hex(pinned.public_key().as_bytes())
            )),
            "{s}"
        );
    }

    #[test]
    fn the_right_key_or_another_failure_is_left_as_the_device_said() {
        let pinned = vector_seed();
        let spec = KeySpec::File("a.key".into());
        let mut d =
            device(FakeDevice::new("esp32s3", "0.1.0", 4096, true).with_claim(pinned.public_key()));
        upload(&mut d, Some(&pinned), 7).unwrap();
        // The pinned key with a stale version: Denied, but not the signer's fault.
        let err = upload(&mut d, Some(&pinned), 7).unwrap_err();
        let err = explain_refusal(&mut d, err, Some((&spec, &pinned.public_key())));
        assert_eq!(err.code(), "upload_step", "{err}");
        // Not a refusal: no request at all.
        let before = d.link().transport().requests();
        let other = Error::Payload("x".into());
        let other = explain_refusal(&mut d, other, None);
        assert_eq!(other.code(), "payload");
        assert_eq!(d.link().transport().requests(), before);
        // Unclaimed: nothing to compare with.
        let mut d = device(FakeDevice::new("esp32s3", "0.1.0", 4096, true));
        let denied = Error::Device {
            key: "sys/payload/start".into(),
            status: HandlerError::Denied,
        };
        assert_eq!(
            explain_refusal(&mut d, denied, None).code(),
            "device_status"
        );
    }
}
