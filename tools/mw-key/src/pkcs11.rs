//! [`Pkcs11Crypto`]: keys in a PKCS#11 token.
//!
//! One logged-in read-write session per value. Keys the plain
//! `Pkcs11Crypto` makes are session objects (`CKA_TOKEN` false), gone when
//! the session closes, like WebCrypto's; [`Pkcs11Crypto::with_label`]
//! makes them token objects labelled (`CKA_LABEL`, and `CKA_ID` the same
//! bytes) so they persist, and refuses a label already in use.
//! [`Pkcs11Crypto::find`] opens a stored key by label,
//! [`Pkcs11Crypto::list`] lists them, [`Pkcs11Crypto::delete`] destroys
//! them, and [`init_token`] initialises a token that is **not initialised
//! yet** (initialising erases a token).
//!
//! A private key is `CKA_PRIVATE` and, unless extractable, `CKA_SENSITIVE`
//! and never revealed: signing, derivation and wrapping happen in the
//! token. An extractable key's `CKA_VALUE` is readable, which is what
//! `exportKey` and the export + encrypt form of `wrapKey` read.
//!
//! # Settings and PINs
//!
//! As `mwctl`: the module path, token label and PINs come from the
//! environment, or failing that from a `NAME=value` line of `~/.env`
//! ([`setting`]): [`ENV_MODULE`] (default [`DEFAULT_MODULE`]),
//! [`ENV_TOKEN`] (optional: by default the one initialised token),
//! [`ENV_PIN`] and, for [`init_token`] only, [`ENV_SO_PIN`]. A PIN is read
//! into an [`AuthPin`] (zeroed on drop) and handed to the module
//! in-process: it never appears in an argument list, a log line or an
//! error message.

use crate::error::{Error, Result, data, invalid_access, not_supported, operation};
use crate::material::{Curve, PrivateMaterial, PublicMaterial, octet_string, unwrap_octet_string};
use crate::rules;
use crate::subtle::Backend;
use crate::types::{
    AesGcmParams, CryptoKey, CryptoKeyOrPair, CryptoKeyPair, HashAlgorithm, HkdfParams,
    ImportAlgorithm, KeyAlgorithm, KeyFormat, KeyType, KeyUsage, KeyUsages, NamedCurve,
    SignAlgorithm, WrapAlgorithm,
};
use cryptoki::context::{CInitializeArgs, Pkcs11};
use cryptoki::error::{Error as P11Error, RvError};
use cryptoki::mechanism::aead::GcmParams;
use cryptoki::mechanism::eddsa::{EddsaParams, EddsaSignatureScheme};
use cryptoki::mechanism::elliptic_curve::{EcKdf, Ecdh1DeriveParams};
use cryptoki::mechanism::hkdf::{HkdfParams as P11HkdfParams, HkdfSalt};
use cryptoki::mechanism::{Mechanism, MechanismInfo, MechanismType};
use cryptoki::object::{
    Attribute, AttributeType, KeyType as P11KeyType, ObjectClass, ObjectHandle,
};
use cryptoki::session::{Session, UserType};
use cryptoki::slot::Slot;
pub use cryptoki::types::AuthPin;
use sha2::{Digest as _, Sha256, Sha384};
use std::cell::Cell;
use std::fmt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::{Mutex, OnceLock};
use zeroize::Zeroizing;

/// Environment variable naming the PKCS#11 module (shared library).
pub const ENV_MODULE: &str = "PKCS11_MODULE";
/// Environment variable naming the token label (optional).
pub const ENV_TOKEN: &str = "PKCS11_TOKEN";
/// Environment variable holding the user PIN.
pub const ENV_PIN: &str = "PKCS11_PIN";
/// Environment variable holding the security officer PIN ([`init_token`]).
pub const ENV_SO_PIN: &str = "PKCS11_SO_PIN";
/// The module used when [`ENV_MODULE`] is not set: OpenSC.
pub const DEFAULT_MODULE: &str = "/usr/lib/x86_64-linux-gnu/opensc-pkcs11.so";
/// DER of the `prime256v1` OID, `CKA_EC_PARAMS` of a P-256 key.
pub const P256_PARAMS: [u8; 10] = [0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];
/// DER of the `secp384r1` OID (1.3.132.0.34), `CKA_EC_PARAMS` of a P-384
/// key.
pub const P384_PARAMS: [u8; 7] = [0x06, 0x05, 0x2b, 0x81, 0x04, 0x00, 0x22];
/// DER of the `id-Ed25519` OID (1.3.101.112), `CKA_EC_PARAMS` of an
/// Ed25519 key.
pub const ED25519_PARAMS: [u8; 5] = [0x06, 0x03, 0x2b, 0x65, 0x70];
/// DER of `PrintableString "edwards25519"`, the other `CKA_EC_PARAMS` form
/// PKCS#11 3.0 allows for Ed25519.
const ED25519_NAME_PARAMS: &[u8] = b"\x13\x0cedwards25519";

// ---- settings (as mwctl's pkcs11 module) ----

/// The value of `name` in `.env`-style `contents`: the last `NAME=value`
/// (or `export NAME=value`) line, surrounding quotes removed. Pure.
pub fn env_file_value(contents: &str, name: &str) -> Option<String> {
    contents
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            let line = line.strip_prefix("export ").unwrap_or(line).trim_start();
            let value = line.strip_prefix(name)?.strip_prefix('=')?;
            let value = value.trim();
            let unquoted = [('"', '"'), ('\'', '\'')]
                .iter()
                .find_map(|(a, b)| value.strip_prefix(*a)?.strip_suffix(*b))
                .unwrap_or(value);
            Some(unquoted.to_owned())
        })
        .next_back()
}

/// A setting: the environment variable `name`, else its line in `~/.env`.
pub fn setting(name: &str) -> Option<String> {
    if let Ok(v) = std::env::var(name)
        && !v.is_empty()
    {
        return Some(v);
    }
    let home = std::env::var_os("HOME")?;
    let contents = std::fs::read_to_string(Path::new(&home).join(".env")).ok()?;
    env_file_value(&contents, name).filter(|v| !v.is_empty())
}

/// A PIN from [`setting`] `name`; the error names the variable, never a
/// value.
pub fn pin(name: &str) -> Result<AuthPin> {
    setting(name).map(AuthPin::new).ok_or_else(|| {
        operation(format!(
            "no PIN: set {name} in the environment or as a {name}=... line in ~/.env (mode 0600)"
        ))
    })
}

/// Where the token is: module and optional token label.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Location {
    /// The PKCS#11 module.
    pub module: PathBuf,
    /// The token's label; `None` picks the one initialised token.
    pub token: Option<String>,
}

impl Location {
    /// From [`ENV_MODULE`] and [`ENV_TOKEN`] ([`setting`]).
    pub fn from_settings() -> Self {
        Location {
            module: setting(ENV_MODULE)
                .map_or_else(|| PathBuf::from(DEFAULT_MODULE), PathBuf::from),
            token: setting(ENV_TOKEN),
        }
    }
}

// ---- token plumbing ----

fn p11(step: &str, e: P11Error) -> Error {
    let msg = format!("{step}: {e}");
    match &e {
        P11Error::Pkcs11(rv, _) => match rv {
            // KeySizeRange: e.g. SoftHSM refuses HMAC-SHA-384 keys
            // shorter than 48 bytes.
            RvError::MechanismInvalid
            | RvError::AttributeTypeInvalid
            | RvError::KeyNotWrappable
            | RvError::KeySizeRange => Error::NotSupportedError(msg),
            RvError::KeyFunctionNotPermitted
            | RvError::KeyTypeInconsistent
            | RvError::KeyUnextractable
            | RvError::AttributeSensitive => Error::InvalidAccessError(msg),
            RvError::AttributeValueInvalid | RvError::DomainParamsInvalid => Error::DataError(msg),
            _ => Error::OperationError(msg),
        },
        P11Error::NotSupported => Error::NotSupportedError(msg),
        _ => Error::OperationError(msg),
    }
}

/// The process's one initialised context per module: `C_Initialize` may
/// run only once per module and process.
fn context(module: &Path) -> Result<Pkcs11> {
    static CONTEXTS: OnceLock<Mutex<Vec<(PathBuf, Pkcs11)>>> = OnceLock::new();
    let mut all = CONTEXTS
        .get_or_init(|| Mutex::new(Vec::new()))
        .lock()
        .map_err(|_| operation("context registry poisoned"))?;
    if let Some((_, ctx)) = all.iter().find(|(m, _)| m == module) {
        return Ok(ctx.clone());
    }
    let ctx = Pkcs11::new(module).map_err(|e| p11(&format!("loading {}", module.display()), e))?;
    ctx.initialize(CInitializeArgs::OsThreads)
        .map_err(|e| p11("C_Initialize", e))?;
    all.push((module.to_owned(), ctx.clone()));
    Ok(ctx)
}

fn token_label(ctx: &Pkcs11, slot: Slot) -> Result<String> {
    Ok(ctx
        .get_token_info(slot)
        .map_err(|e| p11("C_GetTokenInfo", e))?
        .label()
        .trim_end()
        .to_owned())
}

/// The one initialised slot whose token is `token` (or the only one).
fn the_slot(ctx: &Pkcs11, token: Option<&str>) -> Result<Slot> {
    let mut found = Vec::new();
    for slot in ctx
        .get_slots_with_initialized_token()
        .map_err(|e| p11("C_GetSlotList", e))?
    {
        if token.is_none_or(|t| token_label(ctx, slot).is_ok_and(|l| l == t)) {
            found.push(slot);
        }
    }
    match found.as_slice() {
        [one] => Ok(*one),
        [] => Err(Error::NotFoundError(match token {
            Some(t) => format!("no initialised token '{t}'"),
            None => "no initialised token (see `mw-key init-token`)".into(),
        })),
        _ => Err(operation(format!(
            "several initialised tokens; set {ENV_TOKEN} to one of their labels"
        ))),
    }
}

/// `C_Login`; already logged in counts as success.
fn login(session: &Session, user: UserType, pin: &AuthPin) -> Result<()> {
    match session.login(user, Some(pin)) {
        Ok(()) | Err(P11Error::Pkcs11(RvError::UserAlreadyLoggedIn, _)) => Ok(()),
        Err(e) => Err(p11("C_Login", e)),
    }
}

/// Initialises the one uninitialised token at `module` with label
/// `token`, SO PIN `so_pin` and user PIN `user_pin`. Refuses when no
/// token, or more than one, is uninitialised: initialising a token that is
/// in use would erase its keys.
pub fn init_token(module: &Path, token: &str, so_pin: &AuthPin, user_pin: &AuthPin) -> Result<()> {
    let ctx = context(module)?;
    let mut blank = Vec::new();
    for slot in ctx
        .get_slots_with_token()
        .map_err(|e| p11("C_GetSlotList", e))?
    {
        let info = ctx
            .get_token_info(slot)
            .map_err(|e| p11("C_GetTokenInfo", e))?;
        if !info.token_initialized() {
            blank.push(slot);
        }
    }
    let slot = match blank.as_slice() {
        [one] => *one,
        [] => {
            return Err(operation(
                "no uninitialised token; refusing to re-initialise one (that erases its keys)",
            ));
        }
        _ => {
            return Err(operation(
                "several uninitialised tokens; initialise one with the module's own tool",
            ));
        }
    };
    ctx.init_token(slot, so_pin, token)
        .map_err(|e| p11("C_InitToken", e))?;
    // The module may renumber slots after C_InitToken: find it by label.
    let slot = the_slot(&ctx, Some(token))?;
    let session = ctx
        .open_rw_session(slot)
        .map_err(|e| p11("C_OpenSession", e))?;
    session
        .login(UserType::So, Some(so_pin))
        .map_err(|e| p11("C_Login (SO)", e))?;
    session
        .init_pin(user_pin)
        .map_err(|e| p11("C_InitPIN", e))?;
    session.logout().map_err(|e| p11("C_Logout", e))?;
    Ok(())
}

// ---- the backend ----

/// A token key: the object, and for an EC key the public point when known
/// (a private key's, for the verify-before-return of a signature).
#[derive(Clone, Debug)]
pub struct P11Handle {
    /// The object handle (valid in this application's sessions).
    pub object: ObjectHandle,
    /// The public key, when known.
    pub public: Option<PublicMaterial>,
}

struct Inner {
    ctx: Pkcs11,
    slot: Slot,
    session: Session,
    token: String,
    mechanisms: Vec<MechanismType>,
    /// Whether the token takes `CKA_ALLOWED_MECHANISMS` in templates.
    allowed_ok: Cell<bool>,
}

/// The PKCS#11 backend: a logged-in session on one token.
#[derive(Clone)]
pub struct Pkcs11Crypto {
    inner: Rc<Inner>,
    label: Option<String>,
}

impl fmt::Debug for Pkcs11Crypto {
    // The PIN is never kept, so never printed.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Pkcs11Crypto(token '{}'", self.inner.token)?;
        if let Some(l) = &self.label {
            write!(f, ", label '{l}'")?;
        }
        f.write_str(")")
    }
}

/// A token object [`Pkcs11Crypto::list`] found.
#[derive(Debug, Clone)]
pub enum Listed {
    /// A key this crate can use.
    Key(CryptoKey<P11Handle>),
    /// Any other object (an RSA key, a certificate, a data object).
    Other {
        /// Its label (empty when none).
        label: String,
        /// What it is, e.g. `"CKO_PRIVATE_KEY CKK_RSA"`.
        what: String,
    },
}

fn class_of(kind: KeyType) -> ObjectClass {
    match kind {
        KeyType::Public => ObjectClass::PUBLIC_KEY,
        KeyType::Private => ObjectClass::PRIVATE_KEY,
        KeyType::Secret => ObjectClass::SECRET_KEY,
    }
}

fn curve_params(curve: Curve) -> &'static [u8] {
    match curve {
        Curve::P256 => &P256_PARAMS,
        Curve::P384 => &P384_PARAMS,
        Curve::Ed25519 => &ED25519_PARAMS,
    }
}

fn ec_key_type(curve: Curve) -> P11KeyType {
    match curve {
        Curve::P256 | Curve::P384 => P11KeyType::EC,
        Curve::Ed25519 => P11KeyType::EC_EDWARDS,
    }
}

fn secret_key_type(name: &str) -> P11KeyType {
    match name {
        "AES-GCM" | "AES-KW" => P11KeyType::AES,
        _ => P11KeyType::GENERIC_SECRET,
    }
}

/// The mechanisms a key of `algorithm` may be used with
/// (`CKA_ALLOWED_MECHANISMS`; an HMAC key's also tells its digest).
fn allowed_mechanisms(algorithm: &KeyAlgorithm) -> Vec<MechanismType> {
    match algorithm {
        KeyAlgorithm::Ecdsa { .. } => vec![MechanismType::ECDSA],
        KeyAlgorithm::Ecdh { .. } => vec![MechanismType::ECDH1_DERIVE],
        KeyAlgorithm::Ed25519 => vec![MechanismType::EDDSA],
        KeyAlgorithm::AesGcm { .. } => vec![MechanismType::AES_GCM],
        KeyAlgorithm::AesKw { .. } => {
            vec![MechanismType::AES_KEY_WRAP, MechanismType::AES_KEY_WRAP_PAD]
        }
        KeyAlgorithm::Hmac { hash, .. } => vec![hmac_mechanism(*hash).0],
        KeyAlgorithm::Hkdf => vec![MechanismType::HKDF_DERIVE],
    }
}

/// The HMAC mechanism for `hash`.
fn hmac_mechanism(hash: HashAlgorithm) -> (MechanismType, Mechanism<'static>) {
    match hash {
        HashAlgorithm::Sha256 => (MechanismType::SHA256_HMAC, Mechanism::Sha256Hmac),
        HashAlgorithm::Sha384 => (MechanismType::SHA384_HMAC, Mechanism::Sha384Hmac),
    }
}

/// The digest of `data` that `CKM_ECDSA` signs for a key on `curve`
/// (SHA-384 on P-384, SHA-256 on P-256).
fn ecdsa_digest(curve: Option<Curve>, data: &[u8]) -> Result<Vec<u8>> {
    match curve {
        Some(Curve::P384) => Ok(Sha384::digest(data).to_vec()),
        Some(Curve::P256) => Ok(Sha256::digest(data).to_vec()),
        _ => Err(operation("not an ECDSA key")),
    }
}

/// `CKA_DERIVE`: set for `deriveKey` only, and read back as `deriveKey`
/// only, so a key never reads back with a usage it was not made with
/// (this crate has no `deriveBits`).
fn derives(u: KeyUsages) -> bool {
    u.contains(KeyUsage::DeriveKey)
}

fn public_usage_attrs(u: KeyUsages) -> Vec<Attribute> {
    vec![
        Attribute::Verify(u.contains(KeyUsage::Verify)),
        Attribute::Encrypt(false),
        Attribute::Wrap(false),
        Attribute::Derive(false),
    ]
}

fn private_usage_attrs(u: KeyUsages) -> Vec<Attribute> {
    vec![
        Attribute::Sign(u.contains(KeyUsage::Sign)),
        Attribute::Decrypt(false),
        Attribute::Unwrap(false),
        Attribute::Derive(derives(u)),
    ]
}

fn secrecy(extractable: bool) -> [Attribute; 3] {
    [
        Attribute::Private(true),
        Attribute::Sensitive(!extractable),
        Attribute::Extractable(extractable),
    ]
}

/// An EC point or Ed25519 key as `CKA_EC_POINT`: a DER OCTET STRING.
fn ec_point(public: &PublicMaterial) -> Vec<u8> {
    octet_string(&public.raw())
}

fn wrap_mechanism<'a>(
    algorithm: &WrapAlgorithm<'_>,
    iv: &'a mut [u8],
    aad: &'a [u8],
) -> Result<(MechanismType, Mechanism<'a>)> {
    Ok(match algorithm {
        WrapAlgorithm::AesKw => (MechanismType::AES_KEY_WRAP, Mechanism::AesKeyWrap),
        WrapAlgorithm::AesGcm(_) => (
            MechanismType::AES_GCM,
            Mechanism::AesGcm(
                GcmParams::new(iv, aad, 128u64.into()).map_err(|e| p11("CK_GCM_PARAMS", e))?,
            ),
        ),
    })
}

impl Pkcs11Crypto {
    /// Opens the token at `at` and logs in with `pin`.
    pub fn open(at: &Location, pin: &AuthPin) -> Result<Self> {
        let ctx = context(&at.module)?;
        let slot = the_slot(&ctx, at.token.as_deref())?;
        let session = ctx
            .open_rw_session(slot)
            .map_err(|e| p11("C_OpenSession", e))?;
        login(&session, UserType::User, pin)?;
        let mechanisms = ctx
            .get_mechanism_list(slot)
            .map_err(|e| p11("C_GetMechanismList", e))?;
        Ok(Pkcs11Crypto {
            inner: Rc::new(Inner {
                token: token_label(&ctx, slot)?,
                ctx,
                slot,
                session,
                mechanisms,
                allowed_ok: Cell::new(true),
            }),
            label: None,
        })
    }

    /// The same session, making token objects labelled `label` (both keys
    /// of a pair get it). Creating one refuses a label already in use.
    pub fn with_label(&self, label: &str) -> Self {
        Pkcs11Crypto {
            inner: Rc::clone(&self.inner),
            label: Some(label.to_owned()),
        }
    }

    /// The token's label.
    pub fn token(&self) -> &str {
        &self.inner.token
    }

    /// The token's mechanisms.
    pub fn mechanisms(&self) -> &[MechanismType] {
        &self.inner.mechanisms
    }

    fn session(&self) -> &Session {
        &self.inner.session
    }

    fn info(&self, m: MechanismType) -> Option<MechanismInfo> {
        if !self.inner.mechanisms.contains(&m) {
            return None;
        }
        self.inner.ctx.get_mechanism_info(self.inner.slot, m).ok()
    }

    /// Fails with `NotSupportedError` unless the token has `m` with the
    /// capability `can` checks.
    fn require(&self, m: MechanismType, can: fn(&MechanismInfo) -> bool, what: &str) -> Result<()> {
        match self.info(m) {
            Some(i) if can(&i) => Ok(()),
            Some(_) => Err(not_supported(format!("the token's {m} cannot {what}"))),
            None => Err(not_supported(format!("the token lacks {m} (for {what})"))),
        }
    }

    /// A secret key's usage attributes: exactly its usages, never more
    /// (a key read back by label gets its usages from these flags).
    fn secret_usage_attrs(&self, _name: &str, u: KeyUsages) -> Vec<Attribute> {
        vec![
            Attribute::Encrypt(u.contains(KeyUsage::Encrypt)),
            Attribute::Decrypt(u.contains(KeyUsage::Decrypt)),
            Attribute::Sign(u.contains(KeyUsage::Sign)),
            Attribute::Verify(u.contains(KeyUsage::Verify)),
            Attribute::Wrap(u.contains(KeyUsage::WrapKey)),
            Attribute::Unwrap(u.contains(KeyUsage::UnwrapKey)),
            Attribute::Derive(derives(u)),
        ]
    }

    /// Refuses an AES-GCM key that could not do what its usages say on
    /// this token. Where the token cannot `C_WrapKey` / `C_UnwrapKey` with
    /// `CKM_AES_GCM` (SoftHSM), `wrapKey` is WebCrypto's export +
    /// `C_Encrypt` and `unwrapKey` is `C_Decrypt` + import, which need
    /// `CKA_ENCRYPT` / `CKA_DECRYPT`; a key gets those flags only when its
    /// usages include `encrypt` / `decrypt`, so a wrap-only key is
    /// `NotSupportedError` there rather than a key with wider token flags.
    fn check_gcm_wrapping(&self, name: &str, u: KeyUsages) -> Result<()> {
        if name != "AES-GCM" {
            return Ok(());
        }
        let info = self.info(MechanismType::AES_GCM);
        if u.contains(KeyUsage::WrapKey)
            && !u.contains(KeyUsage::Encrypt)
            && !info.as_ref().is_some_and(|i| i.wrap())
        {
            return Err(not_supported(
                "this token cannot wrap with CKM_AES_GCM; an AES-GCM key with wrapKey \
                 needs encrypt too here (wrapKey is then export + C_Encrypt)",
            ));
        }
        if u.contains(KeyUsage::UnwrapKey)
            && !u.contains(KeyUsage::Decrypt)
            && !info.as_ref().is_some_and(|i| i.unwrap())
        {
            return Err(not_supported(
                "this token cannot unwrap with CKM_AES_GCM; an AES-GCM key with unwrapKey \
                 needs decrypt too here (unwrapKey is then C_Decrypt + import)",
            ));
        }
        Ok(())
    }

    /// `CKA_TOKEN` and, for a labelled backend, `CKA_LABEL`/`CKA_ID`;
    /// refuses a label in use.
    fn storage(&self) -> Result<Vec<Attribute>> {
        match &self.label {
            None => Ok(vec![Attribute::Token(false)]),
            Some(l) => {
                let used = self
                    .session()
                    .find_objects(&[Attribute::Label(l.as_bytes().to_vec())])
                    .map_err(|e| p11("C_FindObjects", e))?;
                if !used.is_empty() {
                    return Err(operation(format!(
                        "the token already has objects labelled '{l}'; refusing to add another"
                    )));
                }
                Ok(vec![
                    Attribute::Token(true),
                    Attribute::Label(l.as_bytes().to_vec()),
                    Attribute::Id(l.as_bytes().to_vec()),
                ])
            }
        }
    }

    /// Runs `op` with `CKA_ALLOWED_MECHANISMS` for `algorithm` added to its
    /// template(s), and again without when the token refuses the attribute.
    fn attempt<T>(
        &self,
        algorithm: &KeyAlgorithm,
        op: impl Fn(Option<Attribute>) -> cryptoki::error::Result<T>,
    ) -> cryptoki::error::Result<T> {
        if self.inner.allowed_ok.get() {
            match op(Some(Attribute::AllowedMechanisms(allowed_mechanisms(
                algorithm,
            )))) {
                Err(P11Error::Pkcs11(RvError::AttributeTypeInvalid, _)) => {
                    self.inner.allowed_ok.set(false);
                }
                other => return other,
            }
        }
        op(None)
    }

    fn attr(&self, object: ObjectHandle, t: AttributeType) -> Result<Option<Attribute>> {
        Ok(self
            .session()
            .get_attributes(object, &[t])
            .map_err(|e| p11("C_GetAttributeValue", e))?
            .into_iter()
            .next())
    }

    fn value(&self, object: ObjectHandle) -> Result<Zeroizing<Vec<u8>>> {
        match self.attr(object, AttributeType::Value)? {
            Some(Attribute::Value(v)) => Ok(Zeroizing::new(v)),
            _ => Err(invalid_access("the token does not reveal the key's value")),
        }
    }

    fn read_point(&self, object: ObjectHandle, curve: Curve) -> Result<PublicMaterial> {
        match self.attr(object, AttributeType::EcPoint)? {
            Some(Attribute::EcPoint(p)) => {
                PublicMaterial::parse(curve, KeyFormat::Raw, unwrap_octet_string(&p))
            }
            _ => Err(operation("the key has no CKA_EC_POINT")),
        }
    }

    fn public_of(&self, key: &CryptoKey<P11Handle>) -> Result<PublicMaterial> {
        if let Some(p) = &key.handle().public {
            return Ok(p.clone());
        }
        let curve = Curve::of(&key.algorithm()).ok_or_else(|| operation("not an EC key"))?;
        self.read_point(key.handle().object, curve)
    }

    fn destroy(&self, object: ObjectHandle) {
        // Best effort: the caller is already returning an error.
        let _ = self.session().destroy_object(object);
    }

    /// The key labelled `label`: a pair when the token holds both halves,
    /// else the one key. `NotFoundError` when nothing has the label.
    pub fn find(&self, label: &str) -> Result<CryptoKeyOrPair<P11Handle>> {
        let one = |class: ObjectClass| -> Result<Option<ObjectHandle>> {
            let found = self
                .session()
                .find_objects(&[
                    Attribute::Class(class),
                    Attribute::Label(label.as_bytes().to_vec()),
                ])
                .map_err(|e| p11("C_FindObjects", e))?;
            match found.as_slice() {
                [] => Ok(None),
                [o] => Ok(Some(*o)),
                more => Err(operation(format!(
                    "{} objects of one class are labelled '{label}'; labels must be unique",
                    more.len()
                ))),
            }
        };
        let public = one(ObjectClass::PUBLIC_KEY)?;
        let private = one(ObjectClass::PRIVATE_KEY)?;
        let secret = one(ObjectClass::SECRET_KEY)?;
        let describe = |o: ObjectHandle| -> Result<CryptoKey<P11Handle>> {
            match self.describe(o)? {
                Listed::Key(k) => Ok(k),
                Listed::Other { what, .. } => Err(not_supported(format!(
                    "'{label}' is {what}, which mw-key does not use"
                ))),
            }
        };
        match (public, private, secret) {
            (None, None, None) => Err(Error::NotFoundError(format!(
                "no key labelled '{label}' in token '{}'",
                self.inner.token
            ))),
            (None, None, Some(s)) => Ok(CryptoKeyOrPair::Key(describe(s)?)),
            (_, _, Some(_)) => Err(operation(format!(
                "'{label}' labels both a secret key and a key pair"
            ))),
            (Some(p), None, None) => Ok(CryptoKeyOrPair::Key(describe(p)?)),
            (None, Some(s), None) => Ok(CryptoKeyOrPair::Key(describe(s)?)),
            (Some(p), Some(s), None) => {
                let public_key = describe(p)?;
                let private_key = describe(s)?;
                let point = public_key.handle().public.clone();
                // A pair made elsewhere may flag only one half for its
                // algorithm: the private key's attributes decide.
                let private_key = CryptoKey::new(
                    KeyType::Private,
                    private_key.algorithm(),
                    private_key.extractable(),
                    private_key.usages(),
                    P11Handle {
                        object: private_key.handle().object,
                        public: point,
                    },
                    private_key.label().map(str::to_owned),
                );
                let public_key = CryptoKey::new(
                    KeyType::Public,
                    private_key.algorithm(),
                    true,
                    public_key.usages().intersect(rules::usages_for(
                        private_key.algorithm().name(),
                        KeyType::Public,
                    )),
                    public_key.handle().clone(),
                    public_key.label().map(str::to_owned),
                );
                Ok(CryptoKeyOrPair::Pair(CryptoKeyPair {
                    public_key,
                    private_key,
                }))
            }
        }
    }

    /// Every key object on the token (token objects and this
    /// application's session objects).
    pub fn list(&self) -> Result<Vec<Listed>> {
        let mut out = Vec::new();
        for class in [
            ObjectClass::PUBLIC_KEY,
            ObjectClass::PRIVATE_KEY,
            ObjectClass::SECRET_KEY,
        ] {
            for o in self
                .session()
                .find_objects(&[Attribute::Class(class)])
                .map_err(|e| p11("C_FindObjects", e))?
            {
                out.push(self.describe(o)?);
            }
        }
        Ok(out)
    }

    /// Destroys every key object labelled `label`; returns how many.
    /// `NotFoundError` when there is none.
    pub fn delete(&self, label: &str) -> Result<usize> {
        let mut n = 0;
        for class in [
            ObjectClass::PUBLIC_KEY,
            ObjectClass::PRIVATE_KEY,
            ObjectClass::SECRET_KEY,
        ] {
            for o in self
                .session()
                .find_objects(&[
                    Attribute::Class(class),
                    Attribute::Label(label.as_bytes().to_vec()),
                ])
                .map_err(|e| p11("C_FindObjects", e))?
            {
                self.session()
                    .destroy_object(o)
                    .map_err(|e| p11("C_DestroyObject", e))?;
                n += 1;
            }
        }
        if n == 0 {
            return Err(Error::NotFoundError(format!("no key labelled '{label}'")));
        }
        Ok(n)
    }

    /// A key object as a `CryptoKey`, reading its algorithm and usages
    /// back from its attributes.
    fn describe(&self, object: ObjectHandle) -> Result<Listed> {
        let attrs = self
            .session()
            .get_attributes(
                object,
                &[
                    AttributeType::Class,
                    AttributeType::KeyType,
                    AttributeType::Label,
                    AttributeType::EcParams,
                    AttributeType::ValueLen,
                    AttributeType::Extractable,
                    AttributeType::Sign,
                    AttributeType::Verify,
                    AttributeType::Encrypt,
                    AttributeType::Decrypt,
                    AttributeType::Wrap,
                    AttributeType::Unwrap,
                    AttributeType::Derive,
                    AttributeType::AllowedMechanisms,
                ],
            )
            .map_err(|e| p11("C_GetAttributeValue", e))?;
        let mut class = None;
        let mut key_type = None;
        let mut label = String::new();
        let mut params = Vec::new();
        let mut value_len = 0u64;
        let mut extractable = false;
        let mut allowed = Vec::new();
        let mut flags = KeyUsages::EMPTY;
        let mut add = |u: &[KeyUsage]| {
            let mut v = flags.to_vec();
            v.extend_from_slice(u);
            flags = KeyUsages::of(&v);
        };
        for a in attrs {
            match a {
                Attribute::Class(c) => class = Some(c),
                Attribute::KeyType(t) => key_type = Some(t),
                Attribute::Label(l) => label = String::from_utf8_lossy(&l).into_owned(),
                Attribute::EcParams(p) => params = p,
                Attribute::ValueLen(n) => value_len = u64::from(n),
                Attribute::Extractable(b) => extractable = b,
                Attribute::AllowedMechanisms(m) => allowed = m,
                Attribute::Sign(true) => add(&[KeyUsage::Sign]),
                Attribute::Verify(true) => add(&[KeyUsage::Verify]),
                Attribute::Encrypt(true) => add(&[KeyUsage::Encrypt]),
                Attribute::Decrypt(true) => add(&[KeyUsage::Decrypt]),
                Attribute::Wrap(true) => add(&[KeyUsage::WrapKey]),
                Attribute::Unwrap(true) => add(&[KeyUsage::UnwrapKey]),
                Attribute::Derive(true) => add(&[KeyUsage::DeriveKey]),
                _ => {}
            }
        }
        let (Some(class), Some(key_type)) = (class, key_type) else {
            return Ok(Listed::Other {
                label,
                what: "an object without a class or key type".into(),
            });
        };
        let kind = match class {
            ObjectClass::PUBLIC_KEY => KeyType::Public,
            ObjectClass::PRIVATE_KEY => KeyType::Private,
            _ => KeyType::Secret,
        };
        let has = |m: MechanismType| allowed.contains(&m);
        let other = || Listed::Other {
            label: label.clone(),
            what: format!("{class} {key_type}"),
        };
        let algorithm = if key_type == P11KeyType::EC {
            let named_curve = if params == P384_PARAMS {
                NamedCurve::P384
            } else if params == P256_PARAMS {
                NamedCurve::P256
            } else {
                return Ok(Listed::Other {
                    label,
                    what: format!("{class} {key_type} on a curve other than P-384 or P-256"),
                });
            };
            let ecdh = if has(MechanismType::ECDH1_DERIVE) {
                true
            } else if has(MechanismType::ECDSA) {
                false
            } else {
                match kind {
                    KeyType::Private => derives(flags) && !flags.contains(KeyUsage::Sign),
                    _ => !flags.contains(KeyUsage::Verify),
                }
            };
            if ecdh {
                KeyAlgorithm::Ecdh { named_curve }
            } else {
                KeyAlgorithm::Ecdsa { named_curve }
            }
        } else if key_type == P11KeyType::EC_EDWARDS {
            if params != ED25519_PARAMS && params != ED25519_NAME_PARAMS {
                return Ok(other());
            }
            KeyAlgorithm::Ed25519
        } else if key_type == P11KeyType::AES {
            if value_len == 0 && extractable {
                // SoftHSM keeps no CKA_VALUE_LEN on an unwrapped key.
                value_len = self.value(object).map_or(0, |v| v.len() as u64);
            }
            let length = match value_len {
                16 => 128,
                32 => 256,
                // Not reported (SoftHSM, for an unwrapped key that is
                // not extractable): usable, its length unknown.
                0 => 0,
                _ => return Ok(other()),
            };
            let kw = if has(MechanismType::AES_KEY_WRAP) || has(MechanismType::AES_KEY_WRAP_PAD) {
                true
            } else if has(MechanismType::AES_GCM) {
                false
            } else {
                !flags.contains(KeyUsage::Encrypt)
                    && !flags.contains(KeyUsage::Decrypt)
                    && (flags.contains(KeyUsage::WrapKey) || flags.contains(KeyUsage::UnwrapKey))
            };
            if kw {
                KeyAlgorithm::AesKw { length }
            } else {
                KeyAlgorithm::AesGcm { length }
            }
        } else if key_type == P11KeyType::HKDF
            || (key_type == P11KeyType::GENERIC_SECRET
                && (has(MechanismType::HKDF_DERIVE)
                    || (derives(flags) && !flags.contains(KeyUsage::Sign))))
        {
            KeyAlgorithm::Hkdf
        } else if key_type == P11KeyType::GENERIC_SECRET
            || key_type == P11KeyType::SHA256_HMAC
            || key_type == P11KeyType::SHA384_HMAC
        {
            let Ok(length) = u16::try_from(value_len * 8) else {
                return Ok(other());
            };
            if length == 0 {
                return Ok(other());
            }
            // The digest from CKA_ALLOWED_MECHANISMS or the key type; a
            // generic secret that names neither is taken as SHA-384.
            let hash = if has(MechanismType::SHA256_HMAC) || key_type == P11KeyType::SHA256_HMAC {
                HashAlgorithm::Sha256
            } else {
                HashAlgorithm::Sha384
            };
            KeyAlgorithm::Hmac { hash, length }
        } else {
            return Ok(other());
        };
        let usages = flags.intersect(rules::usages_for(algorithm.name(), kind));
        let public = match (kind, Curve::of(&algorithm)) {
            (KeyType::Public, Some(c)) => Some(self.read_point(object, c)?),
            _ => None,
        };
        let label = (!label.is_empty()).then_some(label);
        Ok(Listed::Key(CryptoKey::new(
            kind,
            algorithm,
            kind == KeyType::Public || extractable,
            usages,
            P11Handle { object, public },
            label,
        )))
    }
}

impl Backend for Pkcs11Crypto {
    type Handle = P11Handle;

    fn label(&self) -> Option<String> {
        self.label.clone()
    }

    fn generate_pair(
        &self,
        algorithm: &KeyAlgorithm,
        curve: Curve,
        extractable: bool,
        public: KeyUsages,
        private: KeyUsages,
    ) -> Result<(P11Handle, P11Handle)> {
        let (mech_type, mech) = match curve {
            Curve::P256 | Curve::P384 => {
                (MechanismType::ECC_KEY_PAIR_GEN, Mechanism::EccKeyPairGen)
            }
            Curve::Ed25519 => (
                MechanismType::ECC_EDWARDS_KEY_PAIR_GEN,
                Mechanism::EccEdwardsKeyPairGen,
            ),
        };
        self.require(
            mech_type,
            MechanismInfo::generate_key_pair,
            "generate key pairs",
        )?;
        let storage = self.storage()?;
        let (pubh, privh) = self
            .attempt(algorithm, |allowed| {
                let mut pub_t = storage.clone();
                pub_t.push(Attribute::Private(false));
                pub_t.push(Attribute::EcParams(curve_params(curve).to_vec()));
                pub_t.extend(public_usage_attrs(public));
                let mut priv_t = storage.clone();
                priv_t.extend(secrecy(extractable));
                priv_t.extend(private_usage_attrs(private));
                if let Some(a) = allowed {
                    pub_t.push(a.clone());
                    priv_t.push(a);
                }
                self.session().generate_key_pair(&mech, &pub_t, &priv_t)
            })
            .map_err(|e| p11("C_GenerateKeyPair", e))?;
        let point = self.read_point(pubh, curve)?;
        Ok((
            P11Handle {
                object: pubh,
                public: Some(point.clone()),
            },
            P11Handle {
                object: privh,
                public: Some(point),
            },
        ))
    }

    fn generate_secret(
        &self,
        algorithm: &KeyAlgorithm,
        len: usize,
        extractable: bool,
        usages: KeyUsages,
    ) -> Result<P11Handle> {
        let name = algorithm.name();
        self.check_gcm_wrapping(name, usages)?;
        let (mech_type, mech) = if secret_key_type(name) == P11KeyType::AES {
            (MechanismType::AES_KEY_GEN, Mechanism::AesKeyGen)
        } else {
            (
                MechanismType::GENERIC_SECRET_KEY_GEN,
                Mechanism::GenericSecretKeyGen,
            )
        };
        self.require(mech_type, MechanismInfo::generate, "generate keys")?;
        let storage = self.storage()?;
        let object = self
            .attempt(algorithm, |allowed| {
                let mut t = storage.clone();
                t.push(Attribute::Class(ObjectClass::SECRET_KEY));
                t.push(Attribute::KeyType(secret_key_type(name)));
                t.push(Attribute::ValueLen((len as u64).into()));
                t.extend(secrecy(extractable));
                t.extend(self.secret_usage_attrs(name, usages));
                t.extend(allowed);
                self.session().generate_key(&mech, &t)
            })
            .map_err(|e| p11("C_GenerateKey", e))?;
        Ok(P11Handle {
            object,
            public: None,
        })
    }

    fn import_public(
        &self,
        algorithm: &KeyAlgorithm,
        key: &PublicMaterial,
        usages: KeyUsages,
    ) -> Result<P11Handle> {
        let curve = key.curve();
        let storage = self.storage()?;
        let object = self
            .attempt(algorithm, |allowed| {
                let mut t = storage.clone();
                t.push(Attribute::Class(ObjectClass::PUBLIC_KEY));
                t.push(Attribute::KeyType(ec_key_type(curve)));
                t.push(Attribute::Private(false));
                t.push(Attribute::EcParams(curve_params(curve).to_vec()));
                t.push(Attribute::EcPoint(ec_point(key)));
                t.extend(public_usage_attrs(usages));
                t.extend(allowed);
                self.session().create_object(&t)
            })
            .map_err(|e| p11("C_CreateObject (public key)", e))?;
        Ok(P11Handle {
            object,
            public: Some(key.clone()),
        })
    }

    fn import_private(
        &self,
        algorithm: &KeyAlgorithm,
        key: &PrivateMaterial,
        extractable: bool,
        usages: KeyUsages,
    ) -> Result<P11Handle> {
        let curve = key.curve();
        let value = key.value();
        let storage = self.storage()?;
        let object = self
            .attempt(algorithm, |allowed| {
                let mut t = storage.clone();
                t.push(Attribute::Class(ObjectClass::PRIVATE_KEY));
                t.push(Attribute::KeyType(ec_key_type(curve)));
                t.push(Attribute::EcParams(curve_params(curve).to_vec()));
                t.push(Attribute::Value(value.to_vec()));
                t.extend(secrecy(extractable));
                t.extend(private_usage_attrs(usages));
                t.extend(allowed);
                let r = self.session().create_object(&t);
                // The template's copy of the value.
                for a in &mut t {
                    if let Attribute::Value(v) = a {
                        zeroize::Zeroize::zeroize(v);
                    }
                }
                r
            })
            .map_err(|e| p11("C_CreateObject (private key)", e))?;
        Ok(P11Handle {
            object,
            public: Some(key.public()),
        })
    }

    fn import_secret(
        &self,
        algorithm: &KeyAlgorithm,
        key: &[u8],
        extractable: bool,
        usages: KeyUsages,
    ) -> Result<P11Handle> {
        let name = algorithm.name();
        self.check_gcm_wrapping(name, usages)?;
        let storage = self.storage()?;
        let object = self
            .attempt(algorithm, |allowed| {
                let mut t = storage.clone();
                t.push(Attribute::Class(ObjectClass::SECRET_KEY));
                t.push(Attribute::KeyType(secret_key_type(name)));
                t.push(Attribute::Value(key.to_vec()));
                t.extend(secrecy(extractable));
                t.extend(self.secret_usage_attrs(name, usages));
                t.extend(allowed);
                let r = self.session().create_object(&t);
                for a in &mut t {
                    if let Attribute::Value(v) = a {
                        zeroize::Zeroize::zeroize(v);
                    }
                }
                r
            })
            .map_err(|e| p11("C_CreateObject (secret key)", e))?;
        Ok(P11Handle {
            object,
            public: None,
        })
    }

    fn export_public(&self, key: &CryptoKey<P11Handle>) -> Result<PublicMaterial> {
        self.public_of(key)
    }

    fn export_private(&self, key: &CryptoKey<P11Handle>) -> Result<PrivateMaterial> {
        let curve = Curve::of(&key.algorithm()).ok_or_else(|| operation("not an EC key"))?;
        PrivateMaterial::from_value(curve, &self.value(key.handle().object)?)
    }

    fn export_secret(&self, key: &CryptoKey<P11Handle>) -> Result<Zeroizing<Vec<u8>>> {
        self.value(key.handle().object)
    }

    fn derive_ecdh(
        &self,
        private: &CryptoKey<P11Handle>,
        public: &CryptoKey<P11Handle>,
        derived: &KeyAlgorithm,
        len: usize,
        extractable: bool,
        usages: KeyUsages,
    ) -> Result<P11Handle> {
        self.require(MechanismType::ECDH1_DERIVE, MechanismInfo::derive, "derive")?;
        self.check_gcm_wrapping(derived.name(), usages)?;
        let point = self.public_of(public)?.raw();
        let size = match private.algorithm() {
            KeyAlgorithm::Ecdh { named_curve } => named_curve.size(),
            _ => return Err(operation("not an ECDH key")),
        };
        let derive = |t: &[Attribute]| {
            let params = Ecdh1DeriveParams::new(EcKdf::null(), &point);
            self.session()
                .derive_key(&Mechanism::Ecdh1Derive(params), private.handle().object, t)
        };
        if len < size {
            // WebCrypto takes the leftmost bits of the shared secret;
            // tokens differ on how CKD_NULL truncates (SoftHSM keeps the
            // rightmost bytes). So derive the whole secret into a session
            // object, keep the leftmost `len` and import those.
            let mut t = vec![
                Attribute::Token(false),
                Attribute::Class(ObjectClass::SECRET_KEY),
                Attribute::KeyType(P11KeyType::GENERIC_SECRET),
                Attribute::ValueLen((size as u64).into()),
            ];
            t.extend(secrecy(true));
            let full = derive(&t).map_err(|e| p11("C_DeriveKey (ECDH)", e))?;
            let value = self.value(full);
            self.destroy(full);
            let value = value?;
            if value.len() != size {
                return Err(operation(format!(
                    "the token's ECDH secret is not {size} bytes"
                )));
            }
            return self.import_secret(derived, &value[..len], extractable, usages);
        }
        let name = derived.name();
        let storage = self.storage()?;
        let object = self
            .attempt(derived, |allowed| {
                let mut t = storage.clone();
                t.push(Attribute::Class(ObjectClass::SECRET_KEY));
                t.push(Attribute::KeyType(secret_key_type(name)));
                t.push(Attribute::ValueLen((len as u64).into()));
                t.extend(secrecy(extractable));
                t.extend(self.secret_usage_attrs(name, usages));
                t.extend(allowed);
                derive(&t)
            })
            .map_err(|e| p11("C_DeriveKey (ECDH)", e))?;
        Ok(P11Handle {
            object,
            public: None,
        })
    }

    fn derive_hkdf(
        &self,
        base: &CryptoKey<P11Handle>,
        params: &HkdfParams<'_>,
        derived: &KeyAlgorithm,
        len: usize,
        extractable: bool,
        usages: KeyUsages,
    ) -> Result<P11Handle> {
        self.require(
            MechanismType::HKDF_DERIVE,
            MechanismInfo::derive,
            "derive with HKDF",
        )?;
        let name = derived.name();
        self.check_gcm_wrapping(name, usages)?;
        let storage = self.storage()?;
        let prf = match params.hash {
            HashAlgorithm::Sha384 => MechanismType::SHA384,
            HashAlgorithm::Sha256 => MechanismType::SHA256,
        };
        let object = self
            .attempt(derived, |allowed| {
                let salt = if params.salt.is_empty() {
                    HkdfSalt::Null
                } else {
                    HkdfSalt::Data(params.salt)
                };
                let p = P11HkdfParams::new(prf, Some(salt), Some(params.info));
                let mut t = storage.clone();
                t.push(Attribute::Class(ObjectClass::SECRET_KEY));
                t.push(Attribute::KeyType(secret_key_type(name)));
                t.push(Attribute::ValueLen((len as u64).into()));
                t.extend(secrecy(extractable));
                t.extend(self.secret_usage_attrs(name, usages));
                t.extend(allowed);
                self.session()
                    .derive_key(&Mechanism::HkdfDerive(p), base.handle().object, &t)
            })
            .map_err(|e| p11("C_DeriveKey (HKDF)", e))?;
        Ok(P11Handle {
            object,
            public: None,
        })
    }

    fn aes_gcm(
        &self,
        encrypt: bool,
        key: &CryptoKey<P11Handle>,
        params: &AesGcmParams<'_>,
        data: &[u8],
    ) -> Result<Vec<u8>> {
        if encrypt {
            self.require(MechanismType::AES_GCM, MechanismInfo::encrypt, "encrypt")?;
        } else {
            self.require(MechanismType::AES_GCM, MechanismInfo::decrypt, "decrypt")?;
        }
        let mut iv = params.iv.to_vec();
        let gcm = GcmParams::new(&mut iv, params.additional_data, 128u64.into())
            .map_err(|e| p11("CK_GCM_PARAMS", e))?;
        let mech = Mechanism::AesGcm(gcm);
        if encrypt {
            self.session()
                .encrypt(&mech, key.handle().object, data)
                .map_err(|e| p11("C_Encrypt (AES-GCM)", e))
        } else {
            self.session()
                .decrypt(&mech, key.handle().object, data)
                .map_err(|e| match e {
                    // SoftHSM answers CKR_GENERAL_ERROR for a bad tag.
                    P11Error::Pkcs11(
                        RvError::EncryptedDataInvalid
                        | RvError::EncryptedDataLenRange
                        | RvError::GeneralError,
                        _,
                    ) => operation("AES-GCM: the tag does not verify"),
                    e => p11("C_Decrypt (AES-GCM)", e),
                })
        }
    }

    fn aes_kw(&self, wrap: bool, key: &CryptoKey<P11Handle>, data: &[u8]) -> Result<Vec<u8>> {
        // Bytes the host already holds (a public key's SPKI): the token's
        // CKM_AES_KEY_WRAP as a cipher, where it allows that.
        if wrap {
            self.require(
                MechanismType::AES_KEY_WRAP,
                MechanismInfo::encrypt,
                "encrypt host data",
            )?;
            self.session()
                .encrypt(&Mechanism::AesKeyWrap, key.handle().object, data)
                .map_err(|e| p11("C_Encrypt (AES-KW)", e))
        } else {
            self.require(
                MechanismType::AES_KEY_WRAP,
                MechanismInfo::decrypt,
                "decrypt host data",
            )?;
            self.session()
                .decrypt(&Mechanism::AesKeyWrap, key.handle().object, data)
                .map_err(|e| p11("C_Decrypt (AES-KW)", e))
        }
    }

    fn sign(
        &self,
        algorithm: &SignAlgorithm,
        key: &CryptoKey<P11Handle>,
        data: &[u8],
    ) -> Result<Vec<u8>> {
        let object = key.handle().object;
        match algorithm {
            SignAlgorithm::Ecdsa(_) => {
                self.require(MechanismType::ECDSA, MechanismInfo::sign, "sign")?;
                let curve = Curve::of(&key.algorithm());
                let digest = ecdsa_digest(curve, data)?;
                let raw = self
                    .session()
                    .sign(&Mechanism::Ecdsa, object, &digest)
                    .map_err(|e| p11("C_Sign (ECDSA)", e))?;
                let bad_len = || {
                    operation(format!(
                        "the token returned a {}-byte ECDSA signature",
                        raw.len()
                    ))
                };
                let mismatch =
                    || operation("the token's signature does not verify against its public key");
                match curve {
                    Some(Curve::P384) => {
                        use p384::ecdsa::signature::Verifier as _;
                        let sig =
                            p384::ecdsa::Signature::from_slice(&raw).map_err(|_| bad_len())?;
                        let sig = sig.normalize_s().unwrap_or(sig);
                        if let Some(PublicMaterial::P384(pk)) = &key.handle().public {
                            p384::ecdsa::VerifyingKey::from(pk)
                                .verify(data, &sig)
                                .map_err(|_| mismatch())?;
                        }
                        Ok(sig.to_bytes().to_vec())
                    }
                    _ => {
                        use p256::ecdsa::signature::Verifier as _;
                        let sig =
                            p256::ecdsa::Signature::from_slice(&raw).map_err(|_| bad_len())?;
                        let sig = sig.normalize_s().unwrap_or(sig);
                        if let Some(PublicMaterial::P256(pk)) = &key.handle().public {
                            p256::ecdsa::VerifyingKey::from(pk)
                                .verify(data, &sig)
                                .map_err(|_| mismatch())?;
                        }
                        Ok(sig.to_bytes().to_vec())
                    }
                }
            }
            SignAlgorithm::Ed25519 => {
                self.require(MechanismType::EDDSA, MechanismInfo::sign, "sign")?;
                let mech = Mechanism::Eddsa(EddsaParams::new(EddsaSignatureScheme::Pure));
                let raw = self
                    .session()
                    .sign(&mech, object, data)
                    .map_err(|e| p11("C_Sign (EdDSA)", e))?;
                let sig = ed25519_dalek::Signature::from_slice(&raw).map_err(|_| {
                    operation(format!(
                        "the token returned a {}-byte EdDSA signature",
                        raw.len()
                    ))
                })?;
                if let Some(PublicMaterial::Ed25519(pk)) = &key.handle().public {
                    pk.verify_strict(data, &sig).map_err(|_| {
                        operation("the token's signature does not verify against its public key")
                    })?;
                }
                Ok(raw)
            }
            SignAlgorithm::Hmac => {
                let KeyAlgorithm::Hmac { hash, .. } = key.algorithm() else {
                    return Err(operation("not an HMAC key"));
                };
                let (m, mech) = hmac_mechanism(hash);
                self.require(m, MechanismInfo::sign, "sign")?;
                self.session()
                    .sign(&mech, object, data)
                    .map_err(|e| p11("C_Sign (HMAC)", e))
            }
        }
    }

    fn verify(
        &self,
        algorithm: &SignAlgorithm,
        key: &CryptoKey<P11Handle>,
        signature: &[u8],
        data: &[u8],
    ) -> Result<bool> {
        let object = key.handle().object;
        let digest: Vec<u8>;
        let eddsa = Mechanism::Eddsa(EddsaParams::new(EddsaSignatureScheme::Pure));
        let hmac = match key.algorithm() {
            KeyAlgorithm::Hmac { hash, .. } => hmac_mechanism(hash),
            _ => hmac_mechanism(HashAlgorithm::Sha384),
        };
        let (m, mech, input): (_, &Mechanism, &[u8]) = match algorithm {
            SignAlgorithm::Ecdsa(_) => {
                digest = ecdsa_digest(Curve::of(&key.algorithm()), data)?;
                (MechanismType::ECDSA, &Mechanism::Ecdsa, &digest)
            }
            SignAlgorithm::Ed25519 => (MechanismType::EDDSA, &eddsa, data),
            SignAlgorithm::Hmac => (hmac.0, &hmac.1, data),
        };
        self.require(m, MechanismInfo::verify, "verify")?;
        match self.session().verify(mech, object, input, signature) {
            Ok(()) => Ok(true),
            Err(P11Error::Pkcs11(RvError::SignatureInvalid | RvError::SignatureLenRange, _)) => {
                Ok(false)
            }
            Err(e) => Err(p11("C_Verify", e)),
        }
    }

    fn wrap_native(
        &self,
        format: KeyFormat,
        key: &CryptoKey<P11Handle>,
        wrapping_key: &CryptoKey<P11Handle>,
        algorithm: &WrapAlgorithm<'_>,
    ) -> Result<Option<Vec<u8>>> {
        if format == KeyFormat::Spki {
            return Ok(None); // public: the host has it; export + encrypt
        }
        let (mut iv, aad) = match algorithm {
            WrapAlgorithm::AesGcm(p) => (p.iv.to_vec(), p.additional_data),
            WrapAlgorithm::AesKw => (vec![], &[][..]),
        };
        let (m, mech) = wrap_mechanism(algorithm, &mut iv, aad)?;
        if !self.info(m).is_some_and(|i| i.wrap()) {
            if *algorithm == WrapAlgorithm::AesKw {
                return Err(not_supported(format!("the token's {m} cannot wrap keys")));
            }
            return Ok(None);
        }
        self.session()
            .wrap_key(&mech, wrapping_key.handle().object, key.handle().object)
            .map(Some)
            .map_err(|e| match e {
                P11Error::Pkcs11(RvError::KeySizeRange | RvError::DataLenRange, _) => {
                    operation(format!(
                        "{}: the key's {} encoding is not a multiple of 8 bytes",
                        algorithm.name(),
                        format.name()
                    ))
                }
                e => p11("C_WrapKey", e),
            })
    }

    fn unwrap_native(
        &self,
        _format: KeyFormat,
        wrapped: &[u8],
        unwrapping_key: &CryptoKey<P11Handle>,
        algorithm: &WrapAlgorithm<'_>,
        kind: KeyType,
        key_algorithm: &ImportAlgorithm,
        extractable: bool,
        usages: KeyUsages,
    ) -> Result<Option<(P11Handle, KeyAlgorithm)>> {
        if kind == KeyType::Public {
            return Ok(None); // public: decrypt + import
        }
        let (mut iv, aad) = match algorithm {
            WrapAlgorithm::AesGcm(p) => (p.iv.to_vec(), p.additional_data),
            WrapAlgorithm::AesKw => (vec![], &[][..]),
        };
        let (m, mech) = wrap_mechanism(algorithm, &mut iv, aad)?;
        if !self.info(m).is_some_and(|i| i.unwrap()) {
            if *algorithm == WrapAlgorithm::AesKw {
                return Err(not_supported(format!("the token's {m} cannot unwrap keys")));
            }
            return Ok(None);
        }
        let name = key_algorithm.name();
        self.check_gcm_wrapping(name, usages)?;
        let asymmetric = rules::asymmetric_algorithm(key_algorithm);
        let curve = asymmetric.and_then(|a| Curve::of(&a));
        // A raw secret's length follows from the wrapped length; check it
        // before the token makes the key.
        let secret = match curve {
            Some(_) => None,
            None => {
                let overhead = if *algorithm == WrapAlgorithm::AesKw {
                    8
                } else {
                    16
                };
                let len = wrapped
                    .len()
                    .checked_sub(overhead)
                    .ok_or_else(|| operation("too short to be a wrapped key"))?;
                Some((len, rules::secret_algorithm(key_algorithm, len)?))
            }
        };
        let made = match (asymmetric, &secret) {
            (Some(a), _) => a,
            (None, Some((_, a))) => *a,
            (None, None) => return Err(operation("no algorithm for the unwrapped key")),
        };
        let storage = self.storage()?;
        let object = self
            .attempt(&made, |allowed| {
                let mut t = storage.clone();
                t.push(Attribute::Class(class_of(kind)));
                match curve {
                    Some(c) => {
                        t.push(Attribute::KeyType(ec_key_type(c)));
                        t.extend(private_usage_attrs(usages));
                    }
                    None => {
                        t.push(Attribute::KeyType(secret_key_type(name)));
                        t.extend(self.secret_usage_attrs(name, usages));
                    }
                }
                t.extend(secrecy(extractable));
                t.extend(allowed);
                self.session()
                    .unwrap_key(&mech, unwrapping_key.handle().object, wrapped, &t)
            })
            .map_err(|e| match e {
                P11Error::Pkcs11(
                    RvError::WrappedKeyInvalid
                    | RvError::EncryptedDataInvalid
                    | RvError::WrappedKeyLenRange,
                    _,
                ) => operation(format!(
                    "{}: the wrapped key does not unwrap",
                    algorithm.name()
                )),
                e => p11("C_UnwrapKey", e),
            })?;
        let checked = (|| -> Result<(P11Handle, KeyAlgorithm)> {
            match curve {
                None => {
                    let (len, alg) = secret.ok_or_else(|| operation("no secret length"))?;
                    match self.attr(object, AttributeType::ValueLen)? {
                        // SoftHSM 2.6 leaves CKA_VALUE_LEN 0 on an
                        // unwrapped key (and read-only).
                        Some(Attribute::ValueLen(n)) if n == 0.into() => {}
                        Some(Attribute::ValueLen(n)) if u64::from(n) as usize != len => {
                            return Err(data("the unwrapped key has another length"));
                        }
                        _ => {}
                    }
                    Ok((
                        P11Handle {
                            object,
                            public: None,
                        },
                        alg,
                    ))
                }
                Some(c) => {
                    let alg = rules::asymmetric_algorithm(key_algorithm)
                        .ok_or_else(|| operation("not a key-pair algorithm"))?;
                    match self.attr(object, AttributeType::EcParams)? {
                        Some(Attribute::EcParams(p))
                            if p == curve_params(c)
                                || (c == Curve::Ed25519 && p == ED25519_NAME_PARAMS) => {}
                        _ => return Err(data("the unwrapped key is not on the requested curve")),
                    }
                    // The public half, for the verify-before-return of
                    // signatures: readable from an extractable key.
                    let public = if extractable {
                        Some(PrivateMaterial::from_value(c, &self.value(object)?)?.public())
                    } else {
                        None
                    };
                    Ok((P11Handle { object, public }, alg))
                }
            }
        })();
        if checked.is_err() {
            self.destroy(object);
        }
        checked.map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_file_lines_are_read_by_name() {
        let f = "# c\nPKCS11_PIN_OLD=1\nexport PKCS11_PIN='12 34'\nPKCS11_MODULE=\"/m.so\"\n";
        assert_eq!(env_file_value(f, "PKCS11_PIN").as_deref(), Some("12 34"));
        assert_eq!(env_file_value(f, "PKCS11_MODULE").as_deref(), Some("/m.so"));
        assert_eq!(env_file_value(f, "PKCS11_TOKEN"), None);
        assert_eq!(env_file_value("A=1\nA=2\n", "A").as_deref(), Some("2"));
        assert_eq!(env_file_value("AB=1\n", "A"), None);
    }

    #[test]
    fn a_missing_pin_names_the_variable_only() {
        let e = pin("MW_KEY_TEST_NO_SUCH_PIN_VAR").unwrap_err();
        assert!(e.to_string().contains("MW_KEY_TEST_NO_SUCH_PIN_VAR"));
    }

    #[test]
    fn a_missing_module_is_an_error_not_a_panic() {
        let at = Location {
            module: PathBuf::from("/nonexistent/no-such-pkcs11.so"),
            token: None,
        };
        let e = Pkcs11Crypto::open(&at, &AuthPin::new("secret-pin-42".into())).unwrap_err();
        assert!(!e.to_string().contains("secret-pin-42"));
    }
}
