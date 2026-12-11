//! The `mw-key` command as a function: [`cli_main`] parses the command
//! line ([`crate::cli`]), opens the PKCS#11 token named by the settings
//! ([`crate::pkcs11`]), and runs one command through [`SubtleCrypto`].
//! Results go to stdout, errors to stderr. The PIN is read from
//! `PKCS11_PIN` or `~/.env`, only for commands that open the token, and
//! is never printed.
//!
//! Exit status: 0 success (`--help` included), 1 failure (or a signature
//! that does not verify), 2 usage error.

use crate::cli::{self, Cmd, DeriveFrom, USAGE};
use crate::material::{hex, unhex};
use crate::pkcs11::{self, ENV_PIN, ENV_SO_PIN, Listed, Location, P11Handle, Pkcs11Crypto};
use crate::{
    AesGcmParams, CipherAlgorithm, CryptoKey, CryptoKeyOrPair, DEFAULT_SUITE, DeriveAlgorithm,
    EcdhKeyDeriveParams, EcdsaParams, HkdfParams, ImportAlgorithm, KeyAlgorithm, KeyFormat,
    KeyType, SignAlgorithm, SubtleCrypto, WrapAlgorithm,
};
use std::io::{Read as _, Write as _};
use std::path::Path;
use std::process::ExitCode;
use zeroize::Zeroizing;

type Key = CryptoKey<P11Handle>;

/// A failure: the message, and whether it is a usage error (exit 2).
struct Fail(String, bool);

impl From<crate::Error> for Fail {
    fn from(e: crate::Error) -> Self {
        Fail(e.to_string(), false)
    }
}

impl From<std::io::Error> for Fail {
    fn from(e: std::io::Error) -> Self {
        Fail(e.to_string(), false)
    }
}

fn usage(msg: impl Into<String>) -> Fail {
    Fail(msg.into(), true)
}

/// Runs `mw-key` with `args` (argv after the program name) and returns
/// its exit status. `--help`, `-h` and `help` print [`USAGE`] to stdout
/// and succeed; a bad command line is exit 2.
pub fn cli_main(args: Vec<String>) -> ExitCode {
    let cmd = match cli::parse(&args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("mw-key: {e}\n\nRun `mw-key --help` for usage.");
            return ExitCode::from(2);
        }
    };
    match run(cmd) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(Fail(msg, is_usage)) => {
            eprintln!("mw-key: {msg}");
            ExitCode::from(if is_usage { 2 } else { 1 })
        }
    }
}

fn read_input(path: Option<&Path>) -> Result<Vec<u8>, Fail> {
    match path {
        Some(p) => {
            std::fs::read(p).map_err(|e| Fail(format!("reading {}: {e}", p.display()), false))
        }
        None => {
            let mut v = Vec::new();
            std::io::stdin().read_to_end(&mut v)?;
            Ok(v)
        }
    }
}

/// Key or ciphertext bytes: hex text when the input is nothing but hex
/// digits and whitespace, else the bytes as they are.
fn binary_or_hex(bytes: Vec<u8>) -> Vec<u8> {
    let text = bytes
        .iter()
        .all(|b| b.is_ascii_hexdigit() || b.is_ascii_whitespace());
    if text
        && bytes.iter().any(|b| b.is_ascii_hexdigit())
        && let Some(v) = std::str::from_utf8(&bytes).ok().and_then(unhex)
    {
        return v;
    }
    bytes
}

fn write_output(path: Option<&Path>, overwrite: bool, bytes: &[u8]) -> Result<(), Fail> {
    match path {
        Some(p) => cli::create_output(p, overwrite)
            .and_then(|mut f| f.write_all(bytes))
            .map_err(|e| Fail(format!("writing {}: {e}", p.display()), false)),
        None => {
            let mut out = std::io::stdout().lock();
            out.write_all(bytes)?;
            out.flush()?;
            Ok(())
        }
    }
}

/// Binary to `path`, or a hex line on stdout.
fn write_hex_or_file(path: Option<&Path>, overwrite: bool, bytes: &[u8]) -> Result<(), Fail> {
    match path {
        Some(_) => write_output(path, overwrite, bytes),
        None => {
            println!("{}", hex(bytes));
            Ok(())
        }
    }
}

fn open() -> Result<Pkcs11Crypto, Fail> {
    let at = Location::from_settings();
    let pin = pkcs11::pin(ENV_PIN)?;
    Ok(Pkcs11Crypto::open(&at, &pin)?)
}

fn sign_algorithm(key: &Key) -> Result<SignAlgorithm, Fail> {
    Ok(match key.algorithm() {
        // The curve's digest: SHA-384 on P-384 (SHA-256 on a deprecated
        // P-256 key, which only verifies).
        KeyAlgorithm::Ecdsa { named_curve } => SignAlgorithm::Ecdsa(EcdsaParams {
            hash: named_curve.hash(),
        }),
        KeyAlgorithm::Ed25519 => SignAlgorithm::Ed25519,
        KeyAlgorithm::Hmac { .. } => SignAlgorithm::Hmac,
        other => return Err(Fail(format!("a {other} key does not sign"), false)),
    })
}

/// The key of `found` of type `kind` (a secret key stands for itself).
fn pick(label: &str, found: CryptoKeyOrPair<P11Handle>, kind: KeyType) -> Result<Key, Fail> {
    let key = match found {
        CryptoKeyOrPair::Pair(p) => match kind {
            KeyType::Public => p.public_key,
            _ => p.private_key,
        },
        CryptoKeyOrPair::Key(k) => k,
    };
    if key.kind() != kind && key.kind() != KeyType::Secret {
        return Err(Fail(
            format!(
                "'{label}' is a {} key, not {}",
                key.kind().name(),
                kind.name()
            ),
            false,
        ));
    }
    Ok(key)
}

fn describe(k: &Key) -> String {
    format!(
        "{:<24} {:<8} {:<20} [{}]{}",
        k.label().unwrap_or("(no label)"),
        k.kind().name(),
        k.algorithm().to_string(),
        k.usages(),
        if k.extractable() && k.kind() != KeyType::Public {
            " extractable"
        } else {
            ""
        }
    )
}

fn print_created(made: &CryptoKeyOrPair<P11Handle>, t: &Pkcs11Crypto) -> Result<(), Fail> {
    match made {
        CryptoKeyOrPair::Key(k) => eprintln!("created {}", describe(k)),
        CryptoKeyOrPair::Pair(p) => {
            eprintln!("created {}", describe(&p.private_key));
            eprintln!("created {}", describe(&p.public_key));
            println!("{}", hex(&t.export_key(KeyFormat::Raw, &p.public_key)?));
        }
    }
    Ok(())
}

fn gcm_params<'a>(iv: &'a Option<Vec<u8>>, aad: &'a [u8]) -> Result<AesGcmParams<'a>, Fail> {
    let iv = iv
        .as_deref()
        .ok_or_else(|| usage("an AES-GCM key needs --iv HEX (12 bytes)"))?;
    Ok(AesGcmParams {
        iv,
        additional_data: aad,
        tag_length: 128,
    })
}

fn wrap_algorithm<'a>(
    kek: &Key,
    iv: &'a Option<Vec<u8>>,
    aad: &'a [u8],
) -> Result<WrapAlgorithm<'a>, Fail> {
    match kek.algorithm() {
        KeyAlgorithm::AesKw { .. } => Ok(WrapAlgorithm::AesKw),
        KeyAlgorithm::AesGcm { .. } => Ok(WrapAlgorithm::AesGcm(gcm_params(iv, aad)?)),
        other => Err(Fail(format!("a {other} key does not wrap keys"), false)),
    }
}

fn run(cmd: Cmd) -> Result<bool, Fail> {
    match cmd {
        Cmd::Help => print!("{USAGE}"),
        Cmd::List => {
            let t = open()?;
            println!("token '{}'", t.token());
            for l in t.list()? {
                match l {
                    Listed::Key(k) => println!("  {}", describe(&k)),
                    Listed::Other { label, what } => {
                        println!("  {label:<24} {what} (not used by mw-key)")
                    }
                }
            }
        }
        Cmd::Generate {
            label,
            algorithm,
            purpose,
            usages,
            extractable,
        } => {
            match purpose {
                Some(p) => eprintln!(
                    "algorithm: {algorithm} ({} default for {})",
                    DEFAULT_SUITE.name,
                    p.name()
                ),
                None => eprintln!("algorithm: {algorithm}"),
            }
            let t = open()?;
            let made = t
                .with_label(&label)
                .generate_key(&algorithm, extractable, &usages)?;
            print_created(&made, &t)?;
        }
        Cmd::Import {
            label,
            algorithm,
            format,
            input,
            usages,
            extractable,
        } => {
            let data = Zeroizing::new(binary_or_hex(read_input(input.as_deref())?));
            let t = open()?;
            let k =
                t.with_label(&label)
                    .import_key(format, &data, &algorithm, extractable, &usages)?;
            eprintln!("created {}", describe(&k));
        }
        Cmd::Export {
            label,
            format,
            output,
            overwrite,
        } => {
            let t = open()?;
            let kind = match format {
                KeyFormat::Pkcs8 => KeyType::Private,
                _ => KeyType::Public,
            };
            let key = pick(&label, t.find(&label)?, kind)?;
            let bytes = t.export_key(format, &key)?;
            write_hex_or_file(output.as_deref(), overwrite, &bytes)?;
        }
        Cmd::Derive {
            label,
            algorithm,
            from,
            usages,
            extractable,
        } => {
            let t = open()?;
            let k = match from {
                DeriveFrom::Ecdh { private, peer } => {
                    let base = pick(&private, t.find(&private)?, KeyType::Private)?;
                    let bytes = binary_or_hex(read_input(Some(&peer))?);
                    let KeyAlgorithm::Ecdh { named_curve } = base.algorithm() else {
                        return Err(Fail(format!("'{private}' is not an ECDH key"), false));
                    };
                    let alg = ImportAlgorithm::Ecdh { named_curve };
                    // The peer's key is a session object, gone at exit.
                    let peer = t
                        .import_key(KeyFormat::Spki, &bytes, &alg, true, &[])
                        .or_else(|_| t.import_key(KeyFormat::Raw, &bytes, &alg, true, &[]))?;
                    t.with_label(&label).derive_key(
                        &DeriveAlgorithm::Ecdh(EcdhKeyDeriveParams { public: &peer }),
                        &base,
                        &algorithm,
                        extractable,
                        &usages,
                    )?
                }
                DeriveFrom::Hkdf { base, salt, info } => {
                    let b = pick(&base, t.find(&base)?, KeyType::Secret)?;
                    let params = HkdfParams {
                        hash: DEFAULT_SUITE.hash(),
                        salt: &salt,
                        info: &info,
                    };
                    t.with_label(&label).derive_key(
                        &DeriveAlgorithm::Hkdf(params),
                        &b,
                        &algorithm,
                        extractable,
                        &usages,
                    )?
                }
            };
            eprintln!("created {}", describe(&k));
        }
        Cmd::Wrap {
            label,
            with,
            format,
            iv,
            aad,
            output,
            overwrite,
        } => {
            let t = open()?;
            let kek = pick(&with, t.find(&with)?, KeyType::Secret)?;
            let found = t.find(&label)?;
            let format = format.unwrap_or(match &found {
                CryptoKeyOrPair::Key(k) if k.kind() == KeyType::Secret => KeyFormat::Raw,
                CryptoKeyOrPair::Key(k) if k.kind() == KeyType::Public => KeyFormat::Spki,
                _ => KeyFormat::Pkcs8,
            });
            let kind = match format {
                KeyFormat::Pkcs8 => KeyType::Private,
                _ => KeyType::Public,
            };
            let key = pick(&label, found, kind)?;
            let wrapped = t.wrap_key(format, &key, &kek, &wrap_algorithm(&kek, &iv, &aad)?)?;
            write_hex_or_file(output.as_deref(), overwrite, &wrapped)?;
        }
        Cmd::Unwrap {
            label,
            algorithm,
            with,
            format,
            iv,
            aad,
            input,
            usages,
            extractable,
        } => {
            let wrapped = binary_or_hex(read_input(input.as_deref())?);
            let t = open()?;
            let kek = pick(&with, t.find(&with)?, KeyType::Secret)?;
            let asymmetric = crate::rules::is_asymmetric(algorithm.name());
            let format = format.unwrap_or(if asymmetric {
                KeyFormat::Pkcs8
            } else {
                KeyFormat::Raw
            });
            // A pair's default usages: those of the half that is unwrapped.
            let kind = crate::rules::import_kind(format, &algorithm)?;
            let allowed = crate::rules::usages_for(algorithm.name(), kind);
            let usages: Vec<_> = usages
                .into_iter()
                .filter(|u| allowed.contains(*u))
                .collect();
            let k = t.with_label(&label).unwrap_key(
                format,
                &wrapped,
                &kek,
                &wrap_algorithm(&kek, &iv, &aad)?,
                &algorithm,
                extractable,
                &usages,
            )?;
            eprintln!("created {}", describe(&k));
        }
        Cmd::Cipher {
            encrypt,
            label,
            iv,
            aad,
            input,
            output,
            overwrite,
        } => {
            let data = read_input(input.as_deref())?;
            let t = open()?;
            let key = pick(&label, t.find(&label)?, KeyType::Secret)?;
            let alg = CipherAlgorithm::AesGcm(AesGcmParams {
                iv: &iv,
                additional_data: &aad,
                tag_length: 128,
            });
            let out = if encrypt {
                t.encrypt(&alg, &key, &data)?
            } else {
                Zeroizing::new(t.decrypt(&alg, &key, &data)?).to_vec()
            };
            write_output(output.as_deref(), overwrite, &out)?;
        }
        Cmd::Sign { label, input } => {
            let data = read_input(input.as_deref())?;
            let t = open()?;
            let key = pick(&label, t.find(&label)?, KeyType::Private)?;
            println!("{}", hex(&t.sign(&sign_algorithm(&key)?, &key, &data)?));
        }
        Cmd::Verify {
            label,
            signature,
            input,
        } => {
            let signature = match signature.strip_prefix('@') {
                Some(file) => binary_or_hex(read_input(Some(Path::new(file)))?),
                None => unhex(&signature).ok_or_else(|| usage("SIGNATURE: not hex (or @FILE)"))?,
            };
            let data = read_input(input.as_deref())?;
            let t = open()?;
            let key = pick(&label, t.find(&label)?, KeyType::Public)?;
            let ok = t.verify(&sign_algorithm(&key)?, &key, &signature, &data)?;
            println!("{}", if ok { "valid" } else { "INVALID" });
            return Ok(ok);
        }
        Cmd::Delete { label, yes, force } => {
            cli::delete_allowed(&label, yes, force).map_err(usage)?;
            let t = open()?;
            let n = t.delete(&label)?;
            eprintln!(
                "deleted {n} object(s) labelled '{label}' from token '{}'",
                t.token()
            );
        }
        Cmd::InitToken { token } => {
            if token.is_empty() || token.len() > 32 {
                return Err(usage("a token label is 1 to 32 characters"));
            }
            let at = Location::from_settings();
            let so = pkcs11::pin(ENV_SO_PIN)?;
            let user = pkcs11::pin(ENV_PIN)?;
            pkcs11::init_token(&at.module, &token, &so, &user)?;
            eprintln!("initialised token '{token}' at {}", at.module.display());
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// [`ExitCode`] has no `PartialEq`; its `Debug` form carries the code.
    fn code(args: &[&str]) -> String {
        format!(
            "{:?}",
            cli_main(args.iter().map(|s| s.to_string()).collect())
        )
    }

    /// The help paths succeed without a token, and a command the parser
    /// refuses is a usage error (exit 2), also without a token.
    #[test]
    fn help_succeeds_and_a_bad_command_is_a_usage_error() {
        let success = format!("{:?}", ExitCode::SUCCESS);
        for help in [&["--help"][..], &["-h"], &["help"], &["list", "--help"]] {
            assert_eq!(code(help), success, "{help:?}");
        }
        assert_eq!(
            code(&["no-such-command"]),
            format!("{:?}", ExitCode::from(2))
        );
    }
}
