//! `mw-pki`: the Zenoh mesh's root of trust on a PKCS#11 token.
//!
//! The CA's private key is generated on, and never leaves, a PKCS#11 token:
//! SoftHSM in CI, an HSM or a TPM (tpm2-pkcs11) in production. `mw-pki`
//! signs through the token (`mwctl::pkcs11`, the same signer `mwctl` uses for
//! releases) and writes PEM files. The procedure, and the M-of-N ceremony for
//! production, are in `docs/pki-ceremony.md`.
//!
//! ```text
//! mw-pki ca     --key <LABEL> <OUT-DIR> <CN>           # the root certificate (ca.crt)
//! mw-pki csr    --key <LABEL> [--org <O>] <CN> <OUT>   # a request for the token's own key
//! mw-pki client --key <LABEL> <CA.crt> <CSR> <CN> <OUT> # a kd240-<id> or tool-<id> cert
//! mw-pki server --key <LABEL> <CA.crt> <CSR> <OUT> <SAN>...  # the router's cert
//! ```
//!
//! `csr` is the three-layer model's air gap (`docs/pki-three-layer.md`): the
//! issuing CA's key stays in the Wyse's TPM, and only its certification
//! request travels to the offline root, which certifies it as a CA. `ca`
//! self-signs instead, which is the single-tier arrangement.
//!
//! `client` and `server` are unchanged by the extra layer. They check that
//! `CA.crt` is a certificate *of the token's key*, which a root-signed
//! issuing-CA certificate still is, so the same code issues leaves under
//! either arrangement; only the chain the holder is given grows by one.
//!
//! The device's own key is never an input: `client` and `server` take only a
//! CSR, so a certificate is always for a key its holder made (MESH.md).
//! Token settings: `PKCS11_MODULE` and `PKCS11_TOKEN` (read by mwctl's
//! `Location::from_settings`; `--module` overrides the module), and the PIN
//! in `MW_PKI_PIN` (or in `~/.env`, mode 0600).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

use middleware::secure_chip::{SecureChip, Slot};
use mwctl::pkcs11::{Location, Pkcs11Chip, pin};
use p256::elliptic_curve::rand_core::{OsRng, RngCore};
use p256::elliptic_curve::sec1::ToEncodedPoint;
use rcgen::{
    BasicConstraints, CertificateParams, CertificateSigningRequestParams, DistinguishedName,
    DnType, ExtendedKeyUsagePurpose, IsCa, Issuer, KeyUsagePurpose, PublicKeyData, SanType,
    SerialNumber, SignatureAlgorithm, SigningKey,
};
use std::cell::RefCell;
use std::fmt::Display;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use x509_parser::certification_request::X509CertificationRequest;
use x509_parser::der_parser::asn1_rs::{Integer, Sequence};
use x509_parser::oid_registry::{OID_EC_P256, OID_KEY_TYPE_EC_PUBLIC_KEY, OID_PKCS1_RSAENCRYPTION};
use x509_parser::prelude::{FromDer, X509Certificate};
use x509_parser::x509::SubjectPublicKeyInfo;

/// The PIN variable `mw-pki` reads unless `--pin-env` names another.
const PIN_VAR: &str = "MW_PKI_PIN";

/// The CA's key as rcgen signs with it. The key is on a [`SecureChip`] (the
/// token, [`Pkcs11Chip`], in production: a TPM or an HSM), and every use of
/// it goes through the trait. mw-pki never makes a CA key: the slot must
/// already hold one (`mwctl key new --pkcs11 <LABEL>`, docs/pki-ceremony.md).
struct ChipKey<C: SecureChip> {
    chip: RefCell<C>,
    /// The uncompressed SEC1 point (65 bytes) of the chip's public key.
    point: Vec<u8>,
}

impl<C: SecureChip> ChipKey<C>
where
    C::Error: Display,
{
    /// The key in `chip`'s device slot; `name` says which key in errors.
    fn open(mut chip: C, name: &str) -> Result<Self, String> {
        if !chip.has_key(Slot::DEVICE).map_err(|e| e.to_string())? {
            return Err(format!(
                "no key '{name}' on the token (create it with `mwctl key new --pkcs11 {name}`; mw-pki never makes a CA key)"
            ));
        }
        let compressed = chip.public_key(Slot::DEVICE).map_err(|e| e.to_string())?;
        let point = p256::PublicKey::from_sec1_bytes(&compressed)
            .map_err(|e| e.to_string())?
            .to_encoded_point(false)
            .as_bytes()
            .to_vec();
        Ok(ChipKey {
            chip: RefCell::new(chip),
            point,
        })
    }
}

impl<C: SecureChip> PublicKeyData for ChipKey<C> {
    fn der_bytes(&self) -> &[u8] {
        &self.point
    }
    fn algorithm(&self) -> &'static SignatureAlgorithm {
        &rcgen::PKCS_ECDSA_P256_SHA256
    }
}

impl<C: SecureChip> SigningKey for ChipKey<C> {
    fn sign(&self, msg: &[u8]) -> Result<Vec<u8>, rcgen::Error> {
        // The chip hashes with SHA-256 and returns raw r||s; certificates
        // carry the DER form.
        let raw = self
            .chip
            .borrow_mut()
            .sign(Slot::DEVICE, msg)
            .map_err(|_| rcgen::Error::RemoteKeyError)?;
        Ok(der_ecdsa(&raw))
    }
}

/// The token key `label` at `loc`, unlocked with the PIN in `pin_var`.
fn token_key(loc: &Location, label: &str, pin_var: &str) -> Result<ChipKey<Pkcs11Chip>, String> {
    let pin = pin(pin_var).map_err(|e| e.to_string())?;
    ChipKey::open(Pkcs11Chip::new(loc.clone(), label, pin), label)
}

/// The self-signed CA certificate (PEM) for `key`, named `cn`.
fn ca_cert<C: SecureChip>(key: &ChipKey<C>, cn: &str) -> Result<String, String> {
    let mut params = CertificateParams::default();
    params.distinguished_name = dn(cn);
    params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    validity(&mut params, 730);
    params.serial_number = Some(random_serial());
    Ok(params.self_signed(key).map_err(|e| e.to_string())?.pem())
}

/// A PKCS#10 certification request (PEM) for the token's own key, subject
/// `cn` under organisation `org`.
///
/// This is how a key that cannot travel asks a higher CA to certify it: the
/// issuing CA's key stays in the Wyse's TPM and only this request crosses to
/// the offline root. The request carries the subject and the public key and
/// nothing else -- the root applies its own profile (`docs/pki-three-layer.md`).
///
/// A request is self-signed by definition, which is also the proof that the
/// token holds the private half.
fn csr_for_key<C: SecureChip>(
    key: &ChipKey<C>,
    cn: &str,
    org: Option<&str>,
) -> Result<String, String> {
    let mut params = CertificateParams::default();
    params.distinguished_name = subject_dn(cn, org);
    params
        .serialize_request(key)
        .map_err(|e| e.to_string())?
        .pem()
        .map_err(|e| e.to_string())
}

/// What a certificate is for.
enum Role {
    /// A `kd240-<id>` or `tool-<id>` client.
    Client,
    /// The router, with these SANs (DNS names or IP addresses).
    Server(Vec<String>),
}

/// The certificate (PEM) for the key in `csr_pem`, named `cn` and signed by
/// `key` as the CA in `ca_pem`. Everything in it is set here: the subject,
/// SANs, key usages, EKU and the not-a-CA constraint. Nothing the CSR asks
/// for besides its public key is carried over, so a device cannot request a
/// CA certificate, another name, or extra extensions.
///
/// The CSR's key must be one this role is allowed to hold ([`csr_key_ok`]),
/// and `ca_pem` must be the certificate of `key` itself: a certificate
/// signed by the chip under another CA's name would not chain to anything.
fn issue<C: SecureChip>(
    key: &ChipKey<C>,
    ca_pem: &str,
    csr_pem: &str,
    cn: &str,
    role: &Role,
) -> Result<String, String> {
    ca_holds_key(ca_pem, &key.point)?;
    csr_key_ok(csr_pem, role)?;
    let issuer = Issuer::from_ca_cert_pem(ca_pem, key).map_err(|e| e.to_string())?;
    let mut csr = CertificateSigningRequestParams::from_pem(csr_pem).map_err(|e| e.to_string())?;
    let mut params = CertificateParams::default();
    match role {
        Role::Server(sans) => {
            params.subject_alt_names = sans
                .iter()
                .map(|s| match s.parse::<std::net::IpAddr>() {
                    Ok(ip) => Ok(SanType::IpAddress(ip)),
                    Err(_) => s
                        .clone()
                        .try_into()
                        .map(SanType::DnsName)
                        .map_err(|e| format!("SAN {s}: {e}")),
                })
                .collect::<Result<_, _>>()?;
            params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
        }
        Role::Client => {
            if !client_cn_ok(cn) {
                return Err(format!(
                    "CN '{cn}' is not kd240-<16 lowercase hex digits> or tool-<id> (id [a-z0-9-], at most 63, no leading, trailing or doubled dash)"
                ));
            }
            params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
        }
    }
    params.distinguished_name = dn(cn);
    params.is_ca = IsCa::ExplicitNoCa;
    params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
    // Name the issuing key. RFC 5280 requires it on anything not self-signed,
    // and `openssl verify -x509_strict` refuses a leaf without it ("Missing
    // Authority Key Identifier"), which is how the three-layer chain is
    // checked in CI. With one CA above a leaf it was merely absent; with two
    // it is what tells a verifier which of them signed this.
    params.use_authority_key_identifier_extension = true;
    validity(&mut params, 365);
    params.serial_number = Some(random_serial());
    // Only the CSR's public key survives; its requested subject and
    // extensions are dropped with the rest of its parameters.
    csr.params = params;
    Ok(csr.signed_by(&issuer).map_err(|e| e.to_string())?.pem())
}

/// `kd240-<node id>`, the node id exactly 16 lowercase hex digits, or
/// `tool-<id>`, the id 1 to 63 of `[a-z0-9-]` starting with `[a-z0-9]`,
/// with no trailing or doubled dash.
fn client_cn_ok(cn: &str) -> bool {
    let lower_alnum = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    if let Some(id) = cn.strip_prefix("kd240-") {
        return id.len() == 16
            && id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    }
    if let Some(id) = cn.strip_prefix("tool-") {
        let b = id.as_bytes();
        return (1..=63).contains(&b.len())
            && lower_alnum(b[0])
            && !id.ends_with('-')
            && !id.contains("--")
            && b.iter().all(|&c| lower_alnum(c) || c == b'-');
    }
    false
}

/// A fresh random serial number: 20 bytes (RFC 5280's maximum) from the OS
/// CSPRNG, the top bit cleared so it is positive. rcgen would otherwise
/// derive it from the subject key, so every certificate for one CSR would
/// share it.
fn random_serial() -> SerialNumber {
    let mut b = [0u8; 20];
    OsRng.fill_bytes(&mut b);
    b[0] &= 0x7f;
    SerialNumber::from_slice(&b)
}

/// The P-256 public key in `spki`, if it is one.
fn p256_key(spki: &SubjectPublicKeyInfo<'_>) -> Option<p256::PublicKey> {
    let curve = spki.algorithm.parameters.as_ref()?.as_oid().ok()?;
    if spki.algorithm.algorithm != OID_KEY_TYPE_EC_PUBLIC_KEY || curve != OID_EC_P256 {
        return None;
    }
    p256::PublicKey::from_sec1_bytes(&spki.subject_public_key.data).ok()
}

/// The DER of the first PEM block in `pem`.
fn pem_der(pem: &str, what: &str) -> Result<Vec<u8>, String> {
    x509_parser::pem::parse_x509_pem(pem.as_bytes())
        .map(|(_, p)| p.contents)
        .map_err(|e| format!("{what}: not PEM ({e})"))
}

/// The smallest RSA modulus a server request may carry. 2048 is what the
/// Wyse's TPM can do at all -- it is a Nuvoton, and `TPM2_TestParms` says
/// rsa3072 and rsa4096 are unsupported -- so it is also the floor.
const MIN_RSA_BITS: usize = 2048;

/// The RSA modulus size in bits of `spki`, if it is an RSA key.
///
/// The modulus is the first INTEGER of `RSAPublicKey ::= SEQUENCE { modulus
/// INTEGER, publicExponent INTEGER }`, and DER pads a positive integer whose
/// top bit is set with a leading zero byte, so the significant length is
/// what gets counted.
fn rsa_bits(spki: &SubjectPublicKeyInfo<'_>) -> Option<usize> {
    if spki.algorithm.algorithm != OID_PKCS1_RSAENCRYPTION {
        return None;
    }
    let (_, seq) = Sequence::from_der(&spki.subject_public_key.data).ok()?;
    let (_, modulus) = Integer::from_der(seq.content.as_ref()).ok()?;
    let bytes = modulus.as_ref();
    let significant = bytes
        .iter()
        .position(|b| *b != 0)
        .map_or(0, |i| bytes.len() - i);
    Some(significant * 8)
}

/// The CSR's key is one this role may hold.
///
/// A **client** key must be P-256: that is what the mesh's devices make, and
/// `middleware::secure_chip` verifies nothing else.
///
/// A **server** key may also be RSA of at least [`MIN_RSA_BITS`], because the
/// mesh router's key lives in the Wyse's TPM and is served by HAProxy through
/// OpenSSL 3's pkcs11-provider, which cannot sign with a token EC key at all:
/// it fails in `EVP_DigestSignUpdate` and then segfaults, `CKM_ECDSA` having
/// no multi-part form (`docs/pki-three-layer.md`). Nothing about the issued
/// certificate changes -- the issuing CA still signs it with ECDSA P-256
/// through the token -- only the subject public key it carries.
fn csr_key_ok(csr_pem: &str, role: &Role) -> Result<(), String> {
    let der = pem_der(csr_pem, "the CSR")?;
    let (_, req) = X509CertificationRequest::from_der(&der).map_err(|e| format!("the CSR: {e}"))?;
    let spki = &req.certification_request_info.subject_pki;
    if p256_key(spki).is_some() {
        return Ok(());
    }
    match (role, rsa_bits(spki)) {
        (Role::Server(_), Some(bits)) if bits >= MIN_RSA_BITS => Ok(()),
        (Role::Server(_), Some(bits)) => Err(format!(
            "the CSR's RSA key is {bits} bits; a server key must be at least {MIN_RSA_BITS}"
        )),
        (Role::Server(_), None) => Err(format!(
            "the CSR's key is neither P-256 nor RSA-{MIN_RSA_BITS}-or-larger (the router's key is RSA, in the TPM)"
        )),
        (Role::Client, _) => {
            Err("the CSR's key is not a P-256 key (the mesh's devices make P-256 keys)".into())
        }
    }
}

/// `ca_pem` is the certificate of the key whose uncompressed point is `point`.
fn ca_holds_key(ca_pem: &str, point: &[u8]) -> Result<(), String> {
    let der = pem_der(ca_pem, "the CA certificate")?;
    let (_, ca) =
        X509Certificate::from_der(&der).map_err(|e| format!("the CA certificate: {e}"))?;
    let chip = p256::PublicKey::from_sec1_bytes(point).map_err(|e| e.to_string())?;
    match p256_key(ca.public_key()) {
        Some(k) if k == chip => Ok(()),
        _ => Err(
            "the CA certificate is not for the token's key (wrong CA.crt or wrong --key)".into(),
        ),
    }
}

/// Validity of a new certificate: from an hour ago (clock skew) for `days`.
/// rcgen's default runs 1975 to 4096, which some verifiers refuse.
fn validity(params: &mut CertificateParams, days: i64) {
    let now = time::OffsetDateTime::now_utc();
    params.not_before = now - time::Duration::hours(1);
    params.not_after = now + time::Duration::days(days);
}

/// `SEQUENCE { INTEGER r, INTEGER s }` from raw `r || s` (32 bytes each).
fn der_ecdsa(raw: &[u8; 64]) -> Vec<u8> {
    fn int(b: &[u8]) -> Vec<u8> {
        let mut v: &[u8] = b;
        while v.len() > 1 && v[0] == 0 {
            v = &v[1..];
        }
        let mut out = vec![0x02];
        if v[0] & 0x80 != 0 {
            out.push(v.len() as u8 + 1);
            out.push(0);
        } else {
            out.push(v.len() as u8);
        }
        out.extend_from_slice(v);
        out
    }
    let body = [int(&raw[..32]), int(&raw[32..])].concat();
    let mut out = vec![0x30, body.len() as u8];
    out.extend_from_slice(&body);
    out
}

struct Args {
    module: Option<PathBuf>,
    key: Option<String>,
    pin_var: String,
    org: Option<String>,
    positional: Vec<String>,
    san: Vec<String>,
}

fn parse(argv: &[String]) -> Result<(String, Args), String> {
    let cmd = argv.first().ok_or_else(usage)?.clone();
    let mut a = Args {
        module: None,
        key: None,
        pin_var: PIN_VAR.to_owned(),
        org: None,
        positional: Vec::new(),
        san: Vec::new(),
    };
    let mut it = argv[1..].iter();
    while let Some(x) = it.next() {
        match x.as_str() {
            "--module" => a.module = Some(it.next().ok_or("--module needs a path")?.into()),
            "--key" => a.key = Some(it.next().ok_or("--key needs a token key label")?.clone()),
            "--pin-env" => a.pin_var = it.next().ok_or("--pin-env needs a name")?.clone(),
            "--org" => a.org = Some(it.next().ok_or("--org needs an organisation name")?.clone()),
            other => a.positional.push(other.to_owned()),
        }
    }
    if cmd == "server" {
        // server: CA.crt CSR OUT SAN... (the first three stay positional).
        a.san = a.positional.split_off(a.positional.len().min(3));
    }
    Ok((cmd, a))
}

fn usage() -> String {
    "usage: mw-pki ca --key LABEL OUT-DIR CN | csr --key LABEL [--org O] CN OUT | client --key LABEL CA.crt CSR CN OUT | server --key LABEL CA.crt CSR OUT SAN...".into()
}

fn read(p: &str) -> Result<String, String> {
    std::fs::read_to_string(p).map_err(|e| format!("{p}: {e}"))
}

fn write_pem(p: &Path, pem: &str) -> Result<(), String> {
    std::fs::write(p, pem).map_err(|e| format!("{}: {e}", p.display()))
}

fn run(argv: &[String]) -> Result<String, String> {
    let (cmd, a) = parse(argv)?;
    let mut loc = Location::from_settings();
    if let Some(m) = &a.module {
        loc.module = m.clone();
    }
    let key_label = a
        .key
        .clone()
        .ok_or("--key is required: the token's key label")?;
    let p = a.positional.clone();
    match cmd.as_str() {
        "ca" => {
            if p.len() != 2 {
                return Err(usage());
            }
            let (out, cn) = (PathBuf::from(&p[0]), p[1].clone());
            let key = token_key(&loc, &key_label, &a.pin_var)?;
            let pem = ca_cert(&key, &cn)?;
            std::fs::create_dir_all(&out).map_err(|e| e.to_string())?;
            write_pem(&out.join("ca.crt"), &pem)?;
            Ok(format!(
                "CA {cn}: {}/ca.crt (key on the token, label {key_label})",
                out.display()
            ))
        }
        "csr" => {
            if p.len() != 2 {
                return Err(usage());
            }
            let (cn, out) = (p[0].clone(), PathBuf::from(&p[1]));
            let key = token_key(&loc, &key_label, &a.pin_var)?;
            let pem = csr_for_key(&key, &cn, a.org.as_deref())?;
            write_pem(&out, &pem)?;
            Ok(format!(
                "request for {cn}: {} (key stays on the token, label {key_label})",
                out.display()
            ))
        }
        "client" | "server" => {
            // client: CA.crt CSR CN OUT      server: CA.crt CSR OUT SAN...
            let is_server = cmd == "server";
            let (ca_path, csr_path, out, cn, role) = if is_server {
                if p.len() < 3 || a.san.is_empty() {
                    return Err(usage());
                }
                (
                    p[0].clone(),
                    p[1].clone(),
                    PathBuf::from(&p[2]),
                    a.san[0].clone(),
                    Role::Server(a.san.clone()),
                )
            } else {
                if p.len() != 4 {
                    return Err(usage());
                }
                (
                    p[0].clone(),
                    p[1].clone(),
                    PathBuf::from(&p[3]),
                    p[2].clone(),
                    Role::Client,
                )
            };
            let key = token_key(&loc, &key_label, &a.pin_var)?;
            let pem = issue(&key, &read(&ca_path)?, &read(&csr_path)?, &cn, &role)?;
            write_pem(&out, &pem)?;
            Ok(format!(
                "issued {cn} ({}) to {}",
                if is_server { "router" } else { "client" },
                out.display()
            ))
        }
        _ => Err(usage()),
    }
}

fn dn(cn: &str) -> DistinguishedName {
    subject_dn(cn, None)
}

/// `O=<org>, CN=<cn>`, or just `CN=<cn>`. The order is the order a verifier
/// prints, and `ceremony sign-csr` keeps a request's subject verbatim, so an
/// existing CA's name is preserved by asking for it exactly.
fn subject_dn(cn: &str, org: Option<&str>) -> DistinguishedName {
    let mut d = DistinguishedName::new();
    if let Some(o) = org {
        d.push(DnType::OrganizationName, o);
    }
    d.push(DnType::CommonName, cn);
    d
}

/// Runs `mw-pki` with `args` (argv after the program name) and returns its
/// exit status. `-h` or `--help` anywhere prints the usage to stdout and
/// succeeds; otherwise the result line goes to stdout (exit 0) or
/// `mw-pki: <error>` to stderr (exit 1), exactly as before.
pub fn cli_main(args: Vec<String>) -> ExitCode {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{}", usage());
        return ExitCode::SUCCESS;
    }
    match run(&args) {
        Ok(line) => {
            println!("{line}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("mw-pki: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use middleware::loader::trust::{P256_KEY_LEN, SIGNATURE_LEN};
    use rcgen::KeyPair;
    use x509_parser::pem::parse_x509_pem;

    /// A chip whose key is in memory: the trait's contract without a token.
    struct SoftChip(Option<p256::ecdsa::SigningKey>);

    impl SecureChip for SoftChip {
        type Error = String;
        fn has_key(&mut self, slot: Slot) -> Result<bool, String> {
            Ok(slot == Slot::DEVICE && self.0.is_some())
        }
        fn generate_key(&mut self, _slot: Slot) -> Result<(), String> {
            Err("tests make the key themselves".into())
        }
        fn public_key(&mut self, _slot: Slot) -> Result<[u8; P256_KEY_LEN], String> {
            let k = self.0.as_ref().ok_or("no key")?;
            let mut out = [0u8; P256_KEY_LEN];
            out.copy_from_slice(k.verifying_key().to_encoded_point(true).as_bytes());
            Ok(out)
        }
        fn sign(&mut self, _slot: Slot, message: &[u8]) -> Result<[u8; SIGNATURE_LEN], String> {
            let k = self.0.as_ref().ok_or("no key")?;
            let sig: p256::ecdsa::Signature = p256::ecdsa::signature::Signer::sign(k, message);
            Ok(sig.to_bytes().into())
        }
    }

    fn ca_key() -> ChipKey<SoftChip> {
        let sk = p256::ecdsa::SigningKey::from_bytes(&[0x42; 32].into()).unwrap();
        ChipKey::open(SoftChip(Some(sk)), "test-ca").unwrap()
    }

    fn der(pem: &str) -> Vec<u8> {
        parse_x509_pem(pem.as_bytes()).unwrap().1.contents
    }

    /// A CSR that asks for more than it should get: a CA, another CN, SANs.
    fn greedy_csr(device: &KeyPair) -> String {
        let mut p = CertificateParams::new(vec!["mesh.updates.example".into()]).unwrap();
        p.distinguished_name = dn("kd240-ffffffffffffffff");
        p.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        p.serialize_request(device).unwrap().pem().unwrap()
    }

    #[test]
    fn a_chip_without_a_key_is_refused_and_never_asked_to_make_one() {
        let e = ChipKey::open(SoftChip(None), "mw-zenoh-ca").err().unwrap();
        assert!(e.contains("never makes a CA key"), "{e}");
    }

    #[test]
    fn a_client_certificate_carries_only_what_mw_pki_sets() {
        let key = ca_key();
        let ca_pem = ca_cert(&key, "mw-test-ca").unwrap();
        let device = KeyPair::generate().unwrap();
        let pem = issue(
            &key,
            &ca_pem,
            &greedy_csr(&device),
            "kd240-0a1b2c3d4e5f6071",
            &Role::Client,
        )
        .unwrap();

        let leaf_der = der(&pem);
        let ca_der = der(&ca_pem);
        let (_, leaf) = X509Certificate::from_der(&leaf_der).unwrap();
        let (_, ca) = X509Certificate::from_der(&ca_der).unwrap();
        leaf.verify_signature(Some(ca.public_key()))
            .expect("signed by the chip's CA key");
        assert_eq!(
            leaf.public_key().raw,
            device.subject_public_key_info().as_slice(),
            "the CSR's key"
        );
        let cn: Vec<_> = leaf
            .subject()
            .iter_common_name()
            .map(|a| a.as_str().unwrap())
            .collect();
        assert_eq!(
            cn,
            ["kd240-0a1b2c3d4e5f6071"],
            "one CN, the one mw-pki was given"
        );
        let bc = leaf.basic_constraints().unwrap().map(|b| b.value.ca);
        assert_eq!(
            bc,
            Some(false),
            "explicitly not a CA, whatever the CSR asked"
        );
        assert!(
            leaf.subject_alternative_name().unwrap().is_none(),
            "the CSR's SANs are dropped"
        );
        let eku = leaf.extended_key_usage().unwrap().unwrap().value;
        assert!(eku.client_auth && !eku.server_auth);
    }

    /// The air-gap step: the request carries the token's public key and the
    /// subject asked for, is self-signed (proof the token holds the private
    /// half), and asks for nothing else.
    #[test]
    fn a_request_for_the_tokens_key_carries_the_key_the_subject_and_nothing_else() {
        let key = ca_key();
        let pem = csr_for_key(&key, "example-edge zenoh CA", Some("example-edge")).unwrap();

        let der = pem_der(&pem, "the request").unwrap();
        let (_, req) = X509CertificationRequest::from_der(&der).unwrap();
        req.verify_signature().expect("a request is self-signed");

        let info = &req.certification_request_info;
        assert_eq!(
            info.subject_pki.subject_public_key.data.as_ref(),
            key.point.as_slice(),
            "the token's key, uncompressed"
        );
        assert_eq!(
            info.subject.to_string(),
            "O=example-edge, CN=example-edge zenoh CA",
            "the existing CA's name, in the order a verifier prints"
        );
        // Nothing requested: the root applies its own profile either way, but
        // a request that asks for nothing cannot mislead a reader of it.
        assert!(
            info.attributes().is_empty(),
            "no requested extensions: {:?}",
            info.attributes()
        );
    }

    /// Throwaway RSA requests for the router's name, both made once with
    /// `openssl req -new -newkey rsa:<bits> -nodes -subj
    /// "/O=example-edge/CN=mesh.updates.example.org"`. A request has no
    /// validity period, so neither fixture can rot. The RSA path exists
    /// because the mesh router's key is RSA in the Wyse's TPM; it is proved
    /// end to end, against a real non-extractable SoftHSM key, by
    /// `scripts/mesh-pki-rehearsal.sh` (CI job `mesh-pki`).
    const RSA2048_CSR: &str = "\
-----BEGIN CERTIFICATE REQUEST-----
MIICgjCCAWoCAQAwPTEYMBYGA1UECgwPdmlzaG5lZnNrZS1lZGdlMSEwHwYDVQQD
DBhtZXNoLnVwZGF0ZXMuZXhhbXBsZS5vcmcwggEiMA0GCSqGSIb3DQEBAQUAA4IB
DwAwggEKAoIBAQDJX5JzGbjysy2j9pmtzO1iASfAcexZgL2NsKoPAI4Srtl6LmY4
ktcgcPgv2JiRvbx7iGfn5bFCzoGtMlca9/oHrwhLjb/gmLB0/HJp/yV99fk6o9XZ
GyqKBWwJlQsJtJ9fcdarYWICSuX2t9oeMsZhtmv4NN5f/bD0JBKmEBZAbZRXjjAZ
DHjjjbVIM3CKYb7Tfgv2f8PbKwQ2g8xBTSrSAh6B85qTJbuiJIXleg3EEwhAI6yv
XUOUAB+bUWTpf8Yyn6Un7XBBUGj55TpeB1iMtijUTWbNZ94dxzEIfogpJzAfiUFQ
Y19/yD4yW3dvHtaz/9KHPSHlmMbzK6P3of/3AgMBAAGgADANBgkqhkiG9w0BAQsF
AAOCAQEAXpcpa5ctLgVfWv0gRKqM4Np6omupJL/72MsRP2/SP04Sw0IW1uf4d5Lr
LTOAaD/V9xDcmN7neHL7I3qyHATRPOr9/rc2VbXWcHB27yEJIcC2MrgGs8VixRWT
Gm0fJC12urXHaRs0o91n0x79+RKltBfJNPD9/QyhU0qQCNnP/H3Pan9aHxpZiprX
vgdBjSaKUYN296fvmaDum4154E21dd+wQmaa/RxcZoWA0XW3XaySopeFSsTT/bDY
o4QgOPCClRzLiafoKV2v3D3JRcZzbQQ5M48HSo4FSJmf5SPfUd3bi3XYZ9cSLbVz
ZEHteQhrP/V3rOjK/VDzsV8LMRIYEQ==
-----END CERTIFICATE REQUEST-----
";

    const RSA1024_CSR: &str = "\
-----BEGIN CERTIFICATE REQUEST-----
MIIBfDCB5gIBADA9MRgwFgYDVQQKDA92aXNobmVmc2tlLWVkZ2UxITAfBgNVBAMM
GG1lc2gudXBkYXRlcy5leGFtcGxlLm9yZzCBnzANBgkqhkiG9w0BAQEFAAOBjQAw
gYkCgYEAygtXXLYI1RhM89yuZWdTqugfBuus4XAZUVDoKug9w09pegkJ26rtn63D
umqwy6VS9STfH2r86YFUrRV00ftFupV5TxqV6JeQTCcNQQNP4A+hsyT+g8YnOk4N
93DctqaKAQpYYTd2IVATOdEU6azPZ+jVo7RqS5bBkzXMdzKBokkCAwEAAaAAMA0G
CSqGSIb3DQEBCwUAA4GBACGDCoKi/JbVr2tib44qoc2vnmxx6PsrspHobrN/1iS5
avGWAWnGnA0IENVdqZnxNvNtqNv6eouCVgRbBZkIB/kpv94R02JSGytCKHTebafG
fWcCMiCAW/TaHS023ERLVjzNNyL7nqblSwUe7os6M0l4PW9PbEMWM2ltr5PhBuDD
-----END CERTIFICATE REQUEST-----
";

    fn server_role() -> Role {
        Role::Server(vec!["mesh.updates.example.org".into()])
    }

    /// The modulus size is read off the DER, leading zero byte and all.
    #[test]
    fn an_rsa_modulus_is_measured_in_significant_bits() {
        let der = pem_der(RSA2048_CSR, "the CSR").unwrap();
        let (_, req) = X509CertificationRequest::from_der(&der).unwrap();
        assert_eq!(
            rsa_bits(&req.certification_request_info.subject_pki),
            Some(2048)
        );
        let der = pem_der(RSA1024_CSR, "the CSR").unwrap();
        let (_, req) = X509CertificationRequest::from_der(&der).unwrap();
        assert_eq!(
            rsa_bits(&req.certification_request_info.subject_pki),
            Some(1024)
        );
    }

    /// The router's key is RSA because OpenSSL 3's pkcs11-provider cannot
    /// sign with a token EC key at all, so a server request may carry one.
    #[test]
    fn a_server_request_may_carry_an_rsa_key() {
        csr_key_ok(RSA2048_CSR, &server_role()).expect("RSA-2048 is a server key");
    }

    /// Only the router. A board or an operator makes a P-256 key, and
    /// `middleware::secure_chip` verifies nothing else, so an RSA client
    /// request is refused however large.
    #[test]
    fn a_client_request_may_not_carry_an_rsa_key() {
        let e = csr_key_ok(RSA2048_CSR, &Role::Client).expect_err("RSA is not a client key");
        assert!(e.contains("P-256"), "{e}");
    }

    /// 2048 is the floor because it is all the Wyse's TPM can do, so
    /// anything smaller is a mistake rather than a choice.
    #[test]
    fn a_server_request_below_the_rsa_floor_is_refused() {
        let e = csr_key_ok(RSA1024_CSR, &server_role()).expect_err("1024 is below the floor");
        assert!(e.contains("1024") && e.contains("2048"), "{e}");
    }

    /// A request names only a CN when no organisation is given, and the same
    /// request is what `mw-pki csr` writes for an operator's or a board's key.
    #[test]
    fn a_request_without_an_organisation_is_just_a_common_name() {
        let key = ca_key();
        let pem = csr_for_key(&key, "tool-laptop", None).unwrap();
        let der = pem_der(&pem, "the request").unwrap();
        let (_, req) = X509CertificationRequest::from_der(&der).unwrap();
        assert_eq!(
            req.certification_request_info.subject.to_string(),
            "CN=tool-laptop"
        );
        assert!(csr_key_ok(&pem, &Role::Client).is_ok(), "a P-256 request");
    }

    /// The offline root (P-384, `pathlen:1`, as the ceremony makes it) and
    /// the issuing-CA certificate it makes from `csr_pem`: `CA:TRUE
    /// pathlen:0`, so the hierarchy is exactly three deep. Returns
    /// `(issuing CA, root)` as PEM. A software root stands in for the
    /// air-gapped ceremony.
    fn certified_by_a_root(csr_pem: &str) -> (String, String) {
        let root_kp = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P384_SHA384).unwrap();
        let mut root_params = CertificateParams::new(Vec::new()).unwrap();
        root_params.distinguished_name = dn("example-edge mesh root CA");
        root_params.is_ca = IsCa::Ca(BasicConstraints::Constrained(1));
        root_params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        let root = root_params.self_signed(&root_kp).unwrap();

        let mut req = CertificateSigningRequestParams::from_pem(csr_pem).unwrap();
        let mut ca_params = CertificateParams::new(Vec::new()).unwrap();
        ca_params.distinguished_name = subject_dn("example-edge zenoh CA", Some("example-edge"));
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
        ca_params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        validity(&mut ca_params, 3650);
        ca_params.serial_number = Some(random_serial());
        req.params = ca_params;
        let issuing = req
            .signed_by(&Issuer::from_params(&root_params, &root_kp))
            .unwrap()
            .pem();
        (issuing, root.pem())
    }

    /// The three-layer model's load-bearing property for this tool: once the
    /// root has certified the issuing CA, `client`/`server` still issue under
    /// it, because the issuing-CA certificate is still a certificate of the
    /// token's key. Here a software "root" signs the request, standing in for
    /// the offline ceremony.
    #[test]
    fn leaves_are_issued_under_a_root_signed_issuing_ca() {
        let issuing = ca_key();
        let csr_pem = csr_for_key(&issuing, "example-edge zenoh CA", Some("example-edge"))
            .expect("the request for the token key");

        let (issuing_pem, root_pem) = certified_by_a_root(&csr_pem);

        // The point of the test: the same `issue` call works against it.
        let device = KeyPair::generate().unwrap();
        let leaf_pem = issue(
            &issuing,
            &issuing_pem,
            &greedy_csr(&device),
            "kd240-0a1b2c3d4e5f6071",
            &Role::Client,
        )
        .expect("a root-signed issuing CA is still a certificate of the token's key");

        let (leaf_der, ca_der, root_der) = (der(&leaf_pem), der(&issuing_pem), der(&root_pem));
        let (_, leaf) = X509Certificate::from_der(&leaf_der).unwrap();
        let (_, ca) = X509Certificate::from_der(&ca_der).unwrap();
        let (_, root_cert) = X509Certificate::from_der(&root_der).unwrap();

        leaf.verify_signature(Some(ca.public_key()))
            .expect("leaf signed by the issuing CA");
        ca.verify_signature(Some(root_cert.public_key()))
            .expect("issuing CA signed by the root");
        assert_ne!(ca.subject(), ca.issuer(), "no longer self-signed");
        let bc = ca.basic_constraints().unwrap().unwrap().value;
        assert!(bc.ca && bc.path_len_constraint == Some(0), "{bc:?}");

        // Which of the two CAs signed the leaf: its AKI is the issuing CA's
        // subject key identifier, not the root's.
        let aki = leaf
            .get_extension_unique(&x509_parser::oid_registry::OID_X509_EXT_AUTHORITY_KEY_IDENTIFIER)
            .unwrap()
            .expect("a leaf names its issuer's key (openssl -x509_strict needs it)");
        let ski = ca
            .get_extension_unique(&x509_parser::oid_registry::OID_X509_EXT_SUBJECT_KEY_IDENTIFIER)
            .unwrap()
            .expect("the issuing CA has a subject key identifier");
        assert!(
            aki.value.ends_with(&ski.value[ski.value.len() - 20..]),
            "the leaf's AKI is the issuing CA's SKI"
        );
    }

    #[test]
    fn client_names_are_role_dash_id() {
        let tool63 = format!("tool-{}", "a".repeat(63));
        for ok in [
            "kd240-0a1b2c3d4e5f6071",
            "tool-laptop",
            "tool-a-1",
            "tool-7",
            tool63.as_str(),
        ] {
            assert!(client_cn_ok(ok), "{ok}");
        }
        let tool64 = format!("tool-{}", "a".repeat(64));
        for bad in [
            "kd240-",
            "tool-",
            "admin-1",
            "kd240-AB",
            "kd240-x y",
            "tool-a/b",
            "kd240-x,CN=y",
            "kd240---",
            "kd240-0a1b",
            "kd240-0a1b2c3d4e5f60711",
            "kd240-0A1B2C3D4E5F6071",
            "kd240-0a1b2c3d4e5f607g",
            "kd240-0a1b2c3d-e5f6071",
            "tool--",
            "tool--a",
            "tool-a-",
            "tool-a--b",
            "tool-Laptop",
            tool64.as_str(),
        ] {
            assert!(!client_cn_ok(bad), "{bad}");
        }
        let key = ca_key();
        let ca_pem = ca_cert(&key, "mw-test-ca").unwrap();
        let csr = greedy_csr(&KeyPair::generate().unwrap());
        assert!(issue(&key, &ca_pem, &csr, "backend", &Role::Client).is_err());
    }

    #[test]
    fn a_router_certificate_has_the_given_sans_and_server_auth() {
        let key = ca_key();
        let ca_pem = ca_cert(&key, "mw-test-ca").unwrap();
        let csr = greedy_csr(&KeyPair::generate().unwrap());
        let role = Role::Server(vec!["mesh.example".into(), "10.0.0.7".into()]);
        let pem = issue(&key, &ca_pem, &csr, "mesh.example", &role).unwrap();
        let leaf_der = der(&pem);
        let (_, leaf) = X509Certificate::from_der(&leaf_der).unwrap();
        let sans = leaf
            .subject_alternative_name()
            .unwrap()
            .unwrap()
            .value
            .general_names
            .len();
        assert_eq!(sans, 2, "exactly the SANs given, not the CSR's");
        let eku = leaf.extended_key_usage().unwrap().unwrap().value;
        assert!(eku.server_auth && !eku.client_auth);
    }

    fn serial(pem: &str) -> Vec<u8> {
        let d = der(pem);
        X509Certificate::from_der(&d)
            .unwrap()
            .1
            .raw_serial()
            .to_vec()
    }

    /// The requests `mwctl key csr` makes are the ones this tool signs. They
    /// are for an *enrolling key* -- a board's, an operator's, the router's --
    /// which is what makes them different from `mw-pki csr`, the request for
    /// the token's own key that the root certifies. The board's own
    /// (`middleware::mtls_lite::csr`) and the host's are the same encoding,
    /// and nothing but `mw-pki` ever parses them.
    ///
    /// A leaf issued from one must verify up the **three-layer chain**: leaf
    /// signed by the issuing CA, issuing CA signed by the offline root
    /// (`docs/pki-three-layer.md`), with the profile's own EKU and the SANs
    /// mw-pki was told to give.
    #[test]
    fn a_request_from_mwctl_key_csr_is_signed_into_a_usable_certificate() {
        let dir = std::env::temp_dir().join(format!("mw-pki-mwctl-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut device = mwctl::csr::FileKey::create(&dir.join("id.key")).unwrap().0;
        // The issuing CA is the token's key, certified by the offline root.
        let key = ca_key();
        let (ca_pem, root_pem) =
            certified_by_a_root(&csr_for_key(&key, "example-edge zenoh CA", None).unwrap());
        let ca_der = der(&ca_pem);
        let (_, ca) = X509Certificate::from_der(&ca_der).unwrap();
        let root_der = der(&root_pem);
        let (_, root) = X509Certificate::from_der(&root_der).unwrap();

        // A board's request: one name, no SANs asked for, clientAuth given.
        let csr = mwctl::csr::pem(&mut device, "kd240-0a1b2c3d4e5f6071", &[]).unwrap();
        let pem = issue(&key, &ca_pem, &csr, "kd240-0a1b2c3d4e5f6071", &Role::Client).unwrap();
        let leaf_der = der(&pem);
        let (_, leaf) = X509Certificate::from_der(&leaf_der).unwrap();
        leaf.verify_signature(Some(ca.public_key()))
            .expect("the leaf is signed by the issuing CA");
        ca.verify_signature(Some(root.public_key()))
            .expect("the issuing CA is signed by the root");
        assert!(
            leaf.get_extension_unique(
                &x509_parser::oid_registry::OID_X509_EXT_AUTHORITY_KEY_IDENTIFIER
            )
            .unwrap()
            .is_some(),
            "the leaf names the key that signed it: with two CAs above it, that is what \
             tells a verifier which one did"
        );
        assert_eq!(
            leaf.subject()
                .iter_common_name()
                .next()
                .unwrap()
                .as_str()
                .unwrap(),
            "kd240-0a1b2c3d4e5f6071"
        );
        let eku = leaf.extended_key_usage().unwrap().unwrap().value;
        assert!(eku.client_auth && !eku.server_auth);

        // The router's request: the names it asks for are in the request,
        // and the certificate carries the ones mw-pki was told to give.
        let names = ["mesh.updates.example.com".to_owned()];
        let csr = mwctl::csr::pem(&mut device, &names[0], &names).unwrap();
        let role = Role::Server(names.to_vec());
        let pem = issue(&key, &ca_pem, &csr, &names[0], &role).unwrap();
        let leaf_der = der(&pem);
        let (_, leaf) = X509Certificate::from_der(&leaf_der).unwrap();
        leaf.verify_signature(Some(ca.public_key()))
            .expect("the router's leaf is signed by the issuing CA");
        let eku = leaf.extended_key_usage().unwrap().unwrap().value;
        assert!(eku.server_auth && !eku.client_auth);
        let san = leaf.subject_alternative_name().unwrap().unwrap();
        let dns: Vec<_> = san
            .value
            .general_names
            .iter()
            .filter_map(|n| match n {
                x509_parser::extensions::GeneralName::DNSName(d) => Some(*d),
                _ => None,
            })
            .collect();
        assert_eq!(dns, ["mesh.updates.example.com"]);
        assert_eq!(
            leaf.public_key().raw,
            {
                use middleware::secure_chip::{SecureChip, Slot};
                use p256::elliptic_curve::sec1::ToEncodedPoint;
                let compressed = device.public_key(Slot::DEVICE).unwrap();
                let point = p256::PublicKey::from_sec1_bytes(&compressed).unwrap();
                csr_spki(point.to_encoded_point(false).as_bytes())
            },
            "the key in the certificate is the key in the request"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `SubjectPublicKeyInfo` for an uncompressed P-256 point, as x509-parser
    /// hands back a certificate's raw key: the fixed 26-byte ecPublicKey /
    /// prime256v1 header and the 65-byte point.
    fn csr_spki(point: &[u8]) -> Vec<u8> {
        let mut spki = vec![
            0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06,
            0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
        ];
        spki.extend_from_slice(point);
        spki
    }

    #[test]
    fn every_certificate_gets_its_own_random_serial() {
        let key = ca_key();
        let ca_pem = ca_cert(&key, "mw-test-ca").unwrap();
        assert_ne!(
            serial(&ca_pem),
            serial(&ca_cert(&key, "mw-test-ca").unwrap()),
            "CA certificates too"
        );
        let csr = greedy_csr(&KeyPair::generate().unwrap());
        let cn = "kd240-0a1b2c3d4e5f6071";
        let a = serial(&issue(&key, &ca_pem, &csr, cn, &Role::Client).unwrap());
        let b = serial(&issue(&key, &ca_pem, &csr, cn, &Role::Client).unwrap());
        assert_ne!(a, b, "two certificates for one CSR");
        for s in [&a, &b] {
            assert!(
                s.len() <= 21 && s.len() >= 16,
                "about 20 random bytes: {s:?}"
            );
            assert_eq!(s[0] & 0x80, 0, "positive");
        }
    }

    #[test]
    fn only_p256_csrs_are_signed() {
        let key = ca_key();
        let ca_pem = ca_cert(&key, "mw-test-ca").unwrap();
        for alg in [&rcgen::PKCS_ED25519, &rcgen::PKCS_ECDSA_P384_SHA384] {
            let device = KeyPair::generate_for(alg).unwrap();
            let e = issue(
                &key,
                &ca_pem,
                &greedy_csr(&device),
                "kd240-0a1b2c3d4e5f6071",
                &Role::Client,
            )
            .unwrap_err();
            assert!(e.contains("P-256"), "{e}");
        }
        let e = issue(
            &key,
            &ca_pem,
            "not a csr",
            "kd240-0a1b2c3d4e5f6071",
            &Role::Client,
        )
        .unwrap_err();
        assert!(e.contains("CSR"), "{e}");
    }

    #[test]
    fn the_ca_certificate_must_be_the_chips_own() {
        let key = ca_key();
        let other = ChipKey::open(
            SoftChip(Some(
                p256::ecdsa::SigningKey::from_bytes(&[0x24; 32].into()).unwrap(),
            )),
            "other-ca",
        )
        .unwrap();
        let other_ca = ca_cert(&other, "mw-test-ca").unwrap();
        let csr = greedy_csr(&KeyPair::generate().unwrap());
        let e = issue(
            &key,
            &other_ca,
            &csr,
            "kd240-0a1b2c3d4e5f6071",
            &Role::Client,
        )
        .unwrap_err();
        assert!(e.contains("not for the token's key"), "{e}");
        let e = issue(
            &key,
            "garbage",
            &csr,
            "kd240-0a1b2c3d4e5f6071",
            &Role::Client,
        )
        .unwrap_err();
        assert!(e.contains("CA certificate"), "{e}");
        assert!(
            issue(
                &key,
                &ca_cert(&key, "mw-test-ca").unwrap(),
                &csr,
                "kd240-0a1b2c3d4e5f6071",
                &Role::Client
            )
            .is_ok()
        );
    }

    /// [`ExitCode`] has no `PartialEq`; its `Debug` form carries the code.
    fn code(args: &[&str]) -> String {
        format!(
            "{:?}",
            cli_main(args.iter().map(|s| s.to_string()).collect())
        )
    }

    /// `-h`/`--help` print the usage and succeed without touching a token;
    /// no command at all is still the old usage error (exit 1).
    #[test]
    fn help_exits_zero_and_a_missing_command_still_fails() {
        let success = format!("{:?}", ExitCode::SUCCESS);
        assert_eq!(code(&["--help"]), success);
        assert_eq!(code(&["-h"]), success);
        assert_eq!(code(&["ca", "--help"]), success, "--help anywhere");
        assert_ne!(code(&[]), success, "no command is an error, as before");
    }
}
