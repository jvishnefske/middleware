//! The `mw-key` command line, parsed into a [`Cmd`] (pure; the binary
//! runs it).

use crate::rules;
use crate::suite::{self, DEFAULT_SUITE, Purpose};
use crate::types::{ImportAlgorithm, KeyAlgorithm, KeyFormat, KeyType, KeyUsage, KeyUsages};
use std::path::{Path, PathBuf};

/// The help text.
pub const USAGE: &str = "\
mw-key: keys in a PKCS#11 token (HSM, TPM 2.0, smart card, SoftHSM2),
used the way WebCrypto's SubtleCrypto uses keys. Keys are addressed by
label (CKA_LABEL); keys made here are token objects and persist.

USAGE:
    mw-key <COMMAND> [ARGS]          (or: just key <COMMAND> [ARGS])

SETTINGS (the environment, else NAME=value lines in ~/.env):
    PKCS11_MODULE   the module (default: OpenSC's)
    PKCS11_TOKEN    the token label (default: the one initialised token)
    PKCS11_PIN      the user PIN
    PKCS11_SO_PIN   the security officer PIN (init-token only)
    PINs are never taken on the command line, printed or logged.

COMMANDS:
    list
        Every key on the token: label, type, algorithm, usages.
    generate <LABEL> [ALG | --for PURPOSE] [--usages U,..] [--extractable]
        Make a key pair or secret key; prints the algorithm chosen (stderr)
        and a pair's public key (raw hex). Without ALG the CNSA 1.0 default
        for PURPOSE: sign (the default) ECDSA P-384, encrypt AES-256-GCM,
        wrap AES-256-KW, agree (or derive) ECDH P-384, mac HMAC-SHA-384.
    import <LABEL> <ALG> <raw|spki|pkcs8> [--in FILE] [--usages U,..] [--extractable]
        Store key data (binary or hex text) as a token key.
    export <LABEL> <raw|spki|pkcs8> [--out FILE]
        A public key (raw, spki) or an extractable private (pkcs8) or
        secret (raw) key: hex on stdout, binary with --out.
    derive <LABEL> <ALG> --ecdh <PRIVATE-LABEL> --peer FILE [--usages ..] [--extractable]
        ECDH with the peer's public key (spki or raw, binary or hex).
    derive <LABEL> <ALG> --hkdf <BASE-LABEL> [--salt HEX] [--info HEX] [--usages ..]
        HKDF-SHA-384 from an HKDF key.
    wrap <LABEL> --with <KEK-LABEL> [--format F] [--iv HEX] [--aad HEX] [--out FILE]
        Wrap an extractable key with an AES-KW or AES-GCM key (--iv for
        AES-GCM); format raw for a secret key, pkcs8 (default) or spki for
        a pair. Hex on stdout, binary with --out.
    unwrap <LABEL> <ALG> --with <KEK-LABEL> [--format F] [--iv HEX] [--aad HEX]
           [--in FILE] [--usages U,..] [--extractable]
        Unwrap into a new token key.
    encrypt <LABEL> --iv HEX [--aad HEX] [--in FILE] [--out FILE]
    decrypt <LABEL> --iv HEX [--aad HEX] [--in FILE] [--out FILE]
        AES-GCM (12-byte IV, 128-bit tag after the ciphertext).
    sign <LABEL> [--in FILE]
        Prints the signature in hex (ECDSA P-384 r||s with SHA-384, HMAC).
    verify <LABEL> <SIGNATURE> [--in FILE]
        SIGNATURE in hex, or @FILE. Exit 0 if valid, 1 if not.
    delete <LABEL> --yes [--force]
        Destroy every key labelled LABEL. `mw-release` (the release key)
        also needs --force.
    init-token <TOKEN-LABEL>
        Initialise the one UNinitialised token (never one in use: that
        would erase it), with PKCS11_SO_PIN and PKCS11_PIN.

ALG (CNSA 1.0): ecdsa-p384 (ecdsa) ecdh-p384 (ecdh) aes-gcm-256 (aes-gcm)
     aes-kw-256 (aes-kw) hmac-sha384 (hmac) hkdf (import only)
DEPRECATED (not in CNSA 1.0; NSA CSA 2026-12-01): ecdsa-p256 ecdh-p256
     ed25519 aes-gcm-128 aes-kw-128 hmac-sha256, and SHA-256 for ECDSA,
     HMAC and HKDF. Refused for generate, import, derive and unwrap, with no
     override; a token key made before can only verify, decrypt, unwrap
     and export its public key.
USAGES (WebCrypto names): encrypt decrypt sign verify deriveKey deriveBits
     wrapKey unwrapKey; the default is every usage the algorithm allows.
Data is read from --in FILE or stdin and written to --out FILE or stdout.
An --out file is created new with mode 0600 (it may hold a key or
plaintext); an existing one is refused unless --overwrite is given.

EXIT STATUS: 0 success, 1 failure (or a signature that does not verify),
2 usage error.
";

/// The release key's label; `delete` refuses it without `--force`.
pub const PROTECTED_LABEL: &str = "mw-release";

/// What to derive from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeriveFrom {
    /// ECDH: our private key's label and the peer's public key file.
    Ecdh {
        /// The private key.
        private: String,
        /// The peer's public key (spki or raw, binary or hex).
        peer: PathBuf,
    },
    /// HKDF from a base key.
    Hkdf {
        /// The base key.
        base: String,
        /// The salt.
        salt: Vec<u8>,
        /// The info.
        info: Vec<u8>,
    },
}

/// A parsed command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Cmd {
    /// Print the help.
    Help,
    /// `list`
    List,
    /// `generate`
    Generate {
        /// Label.
        label: String,
        /// Algorithm.
        algorithm: KeyAlgorithm,
        /// The purpose whose default it is (`None`: named explicitly).
        purpose: Option<Purpose>,
        /// Usages.
        usages: Vec<KeyUsage>,
        /// Extractable.
        extractable: bool,
    },
    /// `import`
    Import {
        /// Label.
        label: String,
        /// Algorithm.
        algorithm: ImportAlgorithm,
        /// Format.
        format: KeyFormat,
        /// Input.
        input: Option<PathBuf>,
        /// Usages.
        usages: Vec<KeyUsage>,
        /// Extractable.
        extractable: bool,
    },
    /// `export`
    Export {
        /// Label.
        label: String,
        /// Format.
        format: KeyFormat,
        /// Output (binary); hex on stdout when `None`.
        output: Option<PathBuf>,
        /// `--overwrite`: replace an existing `--out` file.
        overwrite: bool,
    },
    /// `derive`
    Derive {
        /// Label of the new key.
        label: String,
        /// Its algorithm.
        algorithm: KeyAlgorithm,
        /// From what.
        from: DeriveFrom,
        /// Usages.
        usages: Vec<KeyUsage>,
        /// Extractable.
        extractable: bool,
    },
    /// `wrap`
    Wrap {
        /// The key to wrap.
        label: String,
        /// The wrapping key.
        with: String,
        /// Format; by key type when `None`.
        format: Option<KeyFormat>,
        /// AES-GCM IV.
        iv: Option<Vec<u8>>,
        /// AES-GCM additional data.
        aad: Vec<u8>,
        /// Output (binary); hex on stdout when `None`.
        output: Option<PathBuf>,
        /// `--overwrite`: replace an existing `--out` file.
        overwrite: bool,
    },
    /// `unwrap`
    Unwrap {
        /// Label of the new key.
        label: String,
        /// Its algorithm.
        algorithm: ImportAlgorithm,
        /// The unwrapping key.
        with: String,
        /// Format; by algorithm when `None`.
        format: Option<KeyFormat>,
        /// AES-GCM IV.
        iv: Option<Vec<u8>>,
        /// AES-GCM additional data.
        aad: Vec<u8>,
        /// Input (binary or hex).
        input: Option<PathBuf>,
        /// Usages.
        usages: Vec<KeyUsage>,
        /// Extractable.
        extractable: bool,
    },
    /// `encrypt` / `decrypt`
    Cipher {
        /// Encrypt (else decrypt).
        encrypt: bool,
        /// Label.
        label: String,
        /// IV.
        iv: Vec<u8>,
        /// Additional data.
        aad: Vec<u8>,
        /// Input.
        input: Option<PathBuf>,
        /// Output.
        output: Option<PathBuf>,
        /// `--overwrite`: replace an existing `--out` file.
        overwrite: bool,
    },
    /// `sign`
    Sign {
        /// Label.
        label: String,
        /// Input.
        input: Option<PathBuf>,
    },
    /// `verify`
    Verify {
        /// Label.
        label: String,
        /// Signature: hex, or `@FILE`.
        signature: String,
        /// Input.
        input: Option<PathBuf>,
    },
    /// `delete`
    Delete {
        /// Label.
        label: String,
        /// `--yes`.
        yes: bool,
        /// `--force`.
        force: bool,
    },
    /// `init-token`
    InitToken {
        /// The new token's label.
        token: String,
    },
}

/// Creates the `--out` file `path` for writing: a new file, mode 0600 on
/// Unix (exported keys, wrapped keys and plaintext land here). An existing
/// file is refused unless `overwrite`, and then removed first, so the new
/// file never inherits its mode and a symlink there is replaced, not
/// followed.
pub fn create_output(path: &Path, overwrite: bool) -> std::io::Result<std::fs::File> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    match o.open(path) {
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && overwrite => {
            std::fs::remove_file(path)?;
            o.open(path)
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Err(std::io::Error::new(
            e.kind(),
            "the file exists; pass --overwrite to replace it",
        )),
        r => r,
    }
}

/// Parses an algorithm name for `generate`, `import`, `derive` and
/// `unwrap`; the bare names are the default suite's. Deprecated names
/// parse too, so [`parse`] can refuse them by name.
pub fn parse_algorithm(s: &str) -> Option<KeyAlgorithm> {
    Some(match s {
        "ecdsa-p384" => KeyAlgorithm::ECDSA_P384,
        "ecdsa" => DEFAULT_SUITE.for_purpose(Purpose::Sign),
        "ecdh-p384" => KeyAlgorithm::ECDH_P384,
        "ecdh" => DEFAULT_SUITE.for_purpose(Purpose::Agree),
        "aes-gcm-256" => KeyAlgorithm::AesGcm { length: 256 },
        "aes-gcm" => DEFAULT_SUITE.for_purpose(Purpose::Encrypt),
        "aes-kw-256" => KeyAlgorithm::AesKw { length: 256 },
        "aes-kw" => DEFAULT_SUITE.for_purpose(Purpose::Wrap),
        "hmac-sha384" => KeyAlgorithm::HMAC_SHA384,
        "hmac" => DEFAULT_SUITE.for_purpose(Purpose::Mac),
        "hkdf" => KeyAlgorithm::Hkdf,
        // Deprecated: refused by `parse`.
        "ecdsa-p256" => KeyAlgorithm::ECDSA_P256,
        "ecdh-p256" => KeyAlgorithm::ECDH_P256,
        "ed25519" => KeyAlgorithm::Ed25519,
        "aes-gcm-128" => KeyAlgorithm::AesGcm { length: 128 },
        "aes-kw-128" => KeyAlgorithm::AesKw { length: 128 },
        "hmac-sha256" => KeyAlgorithm::HMAC_SHA256,
        _ => return None,
    })
}

/// The algorithm `generate` uses for `purpose`: the default suite's.
pub fn default_algorithm(purpose: Purpose) -> KeyAlgorithm {
    DEFAULT_SUITE.for_purpose(purpose)
}

/// Every usage `algorithm` allows (both halves of a pair); for a purpose's
/// default algorithm, the same as [`crate::Suite::usages`].
pub fn default_usages(name: &str) -> Vec<KeyUsage> {
    let all: Vec<KeyUsage> = [KeyType::Public, KeyType::Private, KeyType::Secret]
        .into_iter()
        .flat_map(|k| rules::usages_for(name, k).iter())
        .collect();
    KeyUsages::of(&all).to_vec()
}

/// Whether `delete` may go ahead.
pub fn delete_allowed(label: &str, yes: bool, force: bool) -> Result<(), String> {
    if label == PROTECTED_LABEL && !force {
        return Err(format!(
            "refusing to delete '{PROTECTED_LABEL}', the release key, without --force"
        ));
    }
    if !yes {
        return Err(format!(
            "delete destroys every key labelled '{label}' and cannot be undone; add --yes"
        ));
    }
    Ok(())
}

/// The options that take a value.
const VALUE_OPTIONS: [&str; 13] = [
    "--usages", "--in", "--out", "--peer", "--ecdh", "--hkdf", "--salt", "--info", "--with",
    "--format", "--iv", "--aad", "--for",
];

struct Args {
    rest: Vec<String>,
}

impl Args {
    fn positional(&mut self, what: &str) -> Result<String, String> {
        self.optional_positional()
            .ok_or_else(|| format!("missing {what}"))
    }

    fn optional_positional(&mut self) -> Option<String> {
        let is_value =
            |i: usize, rest: &[String]| i > 0 && VALUE_OPTIONS.contains(&rest[i - 1].as_str());
        let i = (0..self.rest.len())
            .find(|&i| !self.rest[i].starts_with("--") && !is_value(i, &self.rest))?;
        Some(self.rest.remove(i))
    }

    fn flag(&mut self, name: &str) -> bool {
        match self.rest.iter().position(|a| a == name) {
            Some(i) => {
                self.rest.remove(i);
                true
            }
            None => false,
        }
    }

    fn value(&mut self, name: &str) -> Result<Option<String>, String> {
        match self.rest.iter().position(|a| a == name) {
            None => Ok(None),
            Some(i) => {
                if i + 1 >= self.rest.len() {
                    return Err(format!("{name} needs a value"));
                }
                let v = self.rest.remove(i + 1);
                self.rest.remove(i);
                Ok(Some(v))
            }
        }
    }

    fn path(&mut self, name: &str) -> Result<Option<PathBuf>, String> {
        Ok(self.value(name)?.map(PathBuf::from))
    }

    fn hex(&mut self, name: &str) -> Result<Option<Vec<u8>>, String> {
        self.value(name)?
            .map(|v| crate::material::unhex(&v).ok_or_else(|| format!("{name}: not hex")))
            .transpose()
    }

    fn usages(&mut self, name: &str) -> Result<Vec<KeyUsage>, String> {
        match self.value("--usages")? {
            None => Ok(default_usages(name)),
            Some(list) if list.is_empty() || list == "none" => Ok(vec![]),
            Some(list) => list
                .split(',')
                .map(|u| KeyUsage::parse(u.trim()).ok_or_else(|| format!("unknown usage '{u}'")))
                .collect(),
        }
    }

    fn done(self) -> Result<(), String> {
        match self.rest.first() {
            None => Ok(()),
            Some(a) => Err(format!("unexpected argument '{a}'")),
        }
    }
}

fn algorithm(s: &str) -> Result<KeyAlgorithm, String> {
    let a = parse_algorithm(s).ok_or_else(|| format!("unknown algorithm '{s}'"))?;
    match suite::deprecated(&a) {
        Some(why) => Err(format!(
            "'{s}': {why}; refused (see `mw-key --help` for the algorithms in use)"
        )),
        None => Ok(a),
    }
}

fn format(s: &str) -> Result<KeyFormat, String> {
    KeyFormat::parse(s).ok_or_else(|| format!("unknown format '{s}' (raw, spki, pkcs8)"))
}

/// Parses the arguments after the program name.
pub fn parse(args: &[String]) -> Result<Cmd, String> {
    let Some((cmd, rest)) = args.split_first() else {
        return Ok(Cmd::Help);
    };
    let mut a = Args {
        rest: rest.to_vec(),
    };
    if a.flag("--help") || a.flag("-h") {
        return Ok(Cmd::Help);
    }
    let out = match cmd.as_str() {
        "help" | "--help" | "-h" => Cmd::Help,
        "list" => Cmd::List,
        "generate" => {
            let label = a.positional("LABEL")?;
            let purpose = a
                .value("--for")?
                .map(|p| {
                    Purpose::parse(&p).ok_or_else(|| {
                        format!("unknown purpose '{p}' (sign, encrypt, wrap, agree, mac)")
                    })
                })
                .transpose()?;
            let (alg, purpose) = match (a.optional_positional(), purpose) {
                (Some(_), Some(_)) => return Err("give an ALG or --for PURPOSE, not both".into()),
                (Some(name), None) => (algorithm(&name)?, None),
                (None, p) => {
                    let p = p.unwrap_or(Purpose::Sign);
                    (default_algorithm(p), Some(p))
                }
            };
            Cmd::Generate {
                label,
                usages: a.usages(alg.name())?,
                algorithm: alg,
                purpose,
                extractable: a.flag("--extractable"),
            }
        }
        "import" => {
            let label = a.positional("LABEL")?;
            let alg = algorithm(&a.positional("ALG")?)?;
            let format = format(&a.positional("FORMAT")?)?;
            let kind =
                rules::import_kind(format, &alg.import_algorithm()).map_err(|e| e.to_string())?;
            let usages = if a.rest.iter().any(|x| x == "--usages") {
                a.usages(alg.name())?
            } else {
                rules::usages_for(alg.name(), kind).to_vec()
            };
            let algorithm = match alg {
                // The length comes from the data.
                KeyAlgorithm::Hmac { hash, .. } => ImportAlgorithm::Hmac { hash, length: None },
                other => other.import_algorithm(),
            };
            Cmd::Import {
                label,
                algorithm,
                format,
                input: a.path("--in")?,
                usages,
                extractable: a.flag("--extractable"),
            }
        }
        "export" => Cmd::Export {
            label: a.positional("LABEL")?,
            format: format(&a.positional("FORMAT")?)?,
            output: a.path("--out")?,
            overwrite: a.flag("--overwrite"),
        },
        "derive" => {
            let label = a.positional("LABEL")?;
            let alg = algorithm(&a.positional("ALG")?)?;
            let from = match (a.value("--ecdh")?, a.value("--hkdf")?) {
                (Some(private), None) => DeriveFrom::Ecdh {
                    private,
                    peer: a.path("--peer")?.ok_or("--ecdh needs --peer FILE")?,
                },
                (None, Some(base)) => DeriveFrom::Hkdf {
                    base,
                    salt: a.hex("--salt")?.unwrap_or_default(),
                    info: a.hex("--info")?.unwrap_or_default(),
                },
                _ => return Err("derive needs one of --ecdh LABEL or --hkdf LABEL".into()),
            };
            Cmd::Derive {
                label,
                usages: a.usages(alg.name())?,
                algorithm: alg,
                from,
                extractable: a.flag("--extractable"),
            }
        }
        "wrap" => Cmd::Wrap {
            label: a.positional("LABEL")?,
            with: a.value("--with")?.ok_or("wrap needs --with KEK-LABEL")?,
            format: a.value("--format")?.map(|f| format(&f)).transpose()?,
            iv: a.hex("--iv")?,
            aad: a.hex("--aad")?.unwrap_or_default(),
            output: a.path("--out")?,
            overwrite: a.flag("--overwrite"),
        },
        "unwrap" => {
            let label = a.positional("LABEL")?;
            let alg = algorithm(&a.positional("ALG")?)?;
            let format = a.value("--format")?.map(|f| format(&f)).transpose()?;
            Cmd::Unwrap {
                label,
                usages: a.usages(alg.name())?,
                algorithm: match alg {
                    KeyAlgorithm::Hmac { hash, .. } => ImportAlgorithm::Hmac { hash, length: None },
                    other => other.import_algorithm(),
                },
                with: a.value("--with")?.ok_or("unwrap needs --with KEK-LABEL")?,
                format,
                iv: a.hex("--iv")?,
                aad: a.hex("--aad")?.unwrap_or_default(),
                input: a.path("--in")?,
                extractable: a.flag("--extractable"),
            }
        }
        "encrypt" | "decrypt" => Cmd::Cipher {
            encrypt: cmd == "encrypt",
            label: a.positional("LABEL")?,
            iv: a
                .hex("--iv")?
                .ok_or("AES-GCM needs --iv HEX (12 bytes, never reused with a key)")?,
            aad: a.hex("--aad")?.unwrap_or_default(),
            input: a.path("--in")?,
            output: a.path("--out")?,
            overwrite: a.flag("--overwrite"),
        },
        "sign" => Cmd::Sign {
            label: a.positional("LABEL")?,
            input: a.path("--in")?,
        },
        "verify" => Cmd::Verify {
            label: a.positional("LABEL")?,
            signature: a.positional("SIGNATURE")?,
            input: a.path("--in")?,
        },
        "delete" => Cmd::Delete {
            label: a.positional("LABEL")?,
            yes: a.flag("--yes"),
            force: a.flag("--force"),
        },
        "init-token" => Cmd::InitToken {
            token: a.positional("TOKEN-LABEL")?,
        },
        other => return Err(format!("unknown command '{other}'")),
    };
    a.done()?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> Result<Cmd, String> {
        parse(&s.split_whitespace().map(String::from).collect::<Vec<_>>())
    }

    #[test]
    fn generate_defaults_to_every_usage() {
        assert_eq!(
            p("generate k ecdsa-p384").unwrap(),
            Cmd::Generate {
                label: "k".into(),
                algorithm: KeyAlgorithm::ECDSA_P384,
                purpose: None,
                usages: vec![KeyUsage::Sign, KeyUsage::Verify],
                extractable: false,
            }
        );
        let Cmd::Generate {
            usages,
            extractable,
            ..
        } = p("generate k aes-gcm-256 --usages encrypt,wrapKey --extractable").unwrap()
        else {
            panic!()
        };
        assert_eq!(usages, vec![KeyUsage::Encrypt, KeyUsage::WrapKey]);
        assert!(extractable);
        assert!(p("generate k rsa").is_err());
        assert!(p("generate k aes-kw --usages frobnicate").is_err());
        assert!(p("generate").is_err());
        assert!(p("generate k ecdsa extra").is_err());
    }

    #[test]
    fn generate_without_an_algorithm_takes_the_cnsa1_default() {
        assert_eq!(
            p("generate k").unwrap(),
            Cmd::Generate {
                label: "k".into(),
                algorithm: KeyAlgorithm::ECDSA_P384,
                purpose: Some(Purpose::Sign),
                usages: vec![KeyUsage::Sign, KeyUsage::Verify],
                extractable: false,
            }
        );
        for (purpose, want) in [
            ("sign", KeyAlgorithm::ECDSA_P384),
            ("encrypt", KeyAlgorithm::AesGcm { length: 256 }),
            ("wrap", KeyAlgorithm::AesKw { length: 256 }),
            ("agree", KeyAlgorithm::ECDH_P384),
            ("derive", KeyAlgorithm::ECDH_P384),
            ("mac", KeyAlgorithm::HMAC_SHA384),
        ] {
            let Cmd::Generate {
                algorithm, usages, ..
            } = p(&format!("generate k --for {purpose}")).unwrap()
            else {
                panic!()
            };
            assert_eq!(algorithm, want, "{purpose}");
            let p = Purpose::parse(purpose).unwrap();
            assert_eq!(usages, DEFAULT_SUITE.usages(p).to_vec());
        }
        assert!(p("generate k --for frob").is_err());
        assert!(p("generate k ecdsa --for sign").is_err(), "not both");
        // The bare names are the default suite's.
        for (name, purpose) in [
            ("ecdsa", Purpose::Sign),
            ("aes-gcm", Purpose::Encrypt),
            ("aes-kw", Purpose::Wrap),
            ("ecdh", Purpose::Agree),
            ("hmac", Purpose::Mac),
        ] {
            assert_eq!(parse_algorithm(name), Some(default_algorithm(purpose)));
        }
    }

    #[test]
    fn deprecated_algorithms_are_refused_by_name() {
        for alg in [
            "ecdsa-p256",
            "ecdh-p256",
            "ed25519",
            "aes-gcm-128",
            "aes-kw-128",
            "hmac-sha256",
        ] {
            for cmd in [
                format!("generate k {alg}"),
                format!("import k {alg} raw"),
                format!("derive k {alg} --ecdh me --peer f"),
                format!("unwrap k {alg} --with kek"),
            ] {
                let e = p(&cmd).unwrap_err();
                assert!(e.contains("deprecated: not in CNSA 1.0"), "{cmd}: {e}");
            }
            assert!(USAGE.contains(alg), "{alg} is listed as deprecated");
        }
    }

    #[test]
    fn import_picks_usages_by_key_type() {
        let Cmd::Import {
            usages, algorithm, ..
        } = p("import k ecdsa spki --in f").unwrap()
        else {
            panic!()
        };
        assert_eq!(usages, vec![KeyUsage::Verify]);
        assert_eq!(algorithm.name(), "ECDSA");
        let Cmd::Import { usages, .. } = p("import k ecdh raw").unwrap() else {
            panic!()
        };
        assert!(usages.is_empty());
        let Cmd::Import { algorithm, .. } = p("import k hmac raw").unwrap() else {
            panic!()
        };
        assert_eq!(
            algorithm,
            ImportAlgorithm::Hmac {
                hash: crate::HashAlgorithm::Sha384,
                length: None
            }
        );
        assert!(p("import k aes-gcm spki").is_err());
    }

    #[test]
    fn derive_and_wrap_options() {
        assert_eq!(
            p("derive s aes-gcm --ecdh me --peer peer.der").unwrap(),
            Cmd::Derive {
                label: "s".into(),
                algorithm: KeyAlgorithm::AesGcm { length: 256 },
                from: DeriveFrom::Ecdh {
                    private: "me".into(),
                    peer: "peer.der".into()
                },
                usages: default_usages("AES-GCM"),
                extractable: false,
            }
        );
        let Cmd::Derive { from, .. } =
            p("derive s hmac --hkdf base --salt 0001 --info ff").unwrap()
        else {
            panic!()
        };
        assert_eq!(
            from,
            DeriveFrom::Hkdf {
                base: "base".into(),
                salt: vec![0, 1],
                info: vec![0xff]
            }
        );
        assert!(p("derive s aes-gcm --ecdh me").is_err());
        assert!(p("derive s aes-gcm").is_err());
        let Cmd::Wrap {
            with, iv, format, ..
        } = p("wrap k --with kek --iv 000102 --format raw").unwrap()
        else {
            panic!()
        };
        assert_eq!(
            (with.as_str(), iv, format),
            ("kek", Some(vec![0, 1, 2]), Some(KeyFormat::Raw))
        );
        assert!(p("wrap k").is_err());
        assert!(p("encrypt k").is_err(), "an IV is required");
        assert!(p("encrypt k --iv zz").is_err());
        assert_eq!(
            p("verify --in data.bin k 00ff").unwrap(),
            Cmd::Verify {
                label: "k".into(),
                signature: "00ff".into(),
                input: Some("data.bin".into())
            },
            "option values are not positionals"
        );
    }

    #[test]
    fn delete_needs_yes_and_force_for_the_release_key() {
        assert!(
            delete_allowed("tmp", false, false)
                .unwrap_err()
                .contains("--yes")
        );
        assert!(delete_allowed("tmp", true, false).is_ok());
        assert!(
            delete_allowed("mw-release", true, false)
                .unwrap_err()
                .contains("--force")
        );
        assert!(
            delete_allowed("mw-release", false, true)
                .unwrap_err()
                .contains("--yes")
        );
        assert!(delete_allowed("mw-release", true, true).is_ok());
        assert_eq!(
            p("delete mw-release --yes").unwrap(),
            Cmd::Delete {
                label: "mw-release".into(),
                yes: true,
                force: false
            }
        );
    }

    #[test]
    fn output_files_are_new_and_private() {
        use std::io::Write as _;
        let dir = std::env::temp_dir().join(format!("mw-key-out-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("key.der");
        create_output(&f, false).unwrap().write_all(b"one").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert_eq!(
                std::fs::metadata(&f).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        let e = create_output(&f, false).unwrap_err();
        assert!(e.to_string().contains("--overwrite"), "{e}");
        assert_eq!(std::fs::read(&f).unwrap(), b"one", "left as it was");
        // A wider-mode file is replaced by a 0600 one.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o644)).unwrap();
            create_output(&f, true).unwrap().write_all(b"two").unwrap();
            assert_eq!(
                std::fs::metadata(&f).unwrap().permissions().mode() & 0o777,
                0o600
            );
            // A symlink at the path is replaced, not written through.
            let target = dir.join("target");
            std::fs::write(&target, b"keep").unwrap();
            let link = dir.join("link");
            std::os::unix::fs::symlink(&target, &link).unwrap();
            assert!(create_output(&link, false).is_err());
            create_output(&link, true).unwrap().write_all(b"x").unwrap();
            assert_eq!(std::fs::read(&target).unwrap(), b"keep");
        }
        assert_eq!(std::fs::read(&f).unwrap(), b"two");
        let Cmd::Export { overwrite, .. } = p("export k raw --out f --overwrite").unwrap() else {
            panic!()
        };
        assert!(overwrite);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn help() {
        assert_eq!(p("").unwrap(), Cmd::Help);
        assert_eq!(p("--help").unwrap(), Cmd::Help);
        assert_eq!(p("list --help").unwrap(), Cmd::Help);
        assert!(p("frob").is_err());
    }
}
