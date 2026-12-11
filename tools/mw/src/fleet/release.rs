//! `mw fleet fetch`: a GitHub release's assets, verified before use.
//!
//! Never trust the network: nothing this module downloads is written to
//! disk, let alone to a device, until it has passed every check the
//! release offers —
//!
//! 1. the size the release's own listing gives;
//! 2. its line in the release's `SHA256SUMS` (an asset with no line is
//!    refused, not waved through);
//! 3. its `<name>.sha256` sidecar, when the release has one;
//! 4. for the `mw-<arch>-linux` executables, the GitHub build-provenance
//!    attestation, through `gh attestation verify` — the one signature
//!    the release carries. Without `gh` that is an error unless
//!    `--no-attestation` accepts the checksums alone.
//!
//! The checksums prove the download is the file the release lists; they
//! are fetched from the same place, so they prove nothing about who made
//! the release. That is what the attestation is for (executables), and
//! what the **device** is for (firmware): a claimed board verifies every
//! image against the key it pinned at install time, whatever the host
//! believed (docs/home-infra.md, "Who signs what").
//!
//! No credential is needed for a public repository. `GH_TOKEN` or
//! `GITHUB_TOKEN`, when set, is sent to the API host only.

use super::run::{Cmd, Runner};
use super::settings::url_ok;
use sha2::{Digest as _, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// The repository releases come from unless `--repo`/`MW_RELEASE_REPO`
/// names another (a fork, a mirror).
pub const DEFAULT_REPO: &str = "jvishnefske/middleware";
/// The API root unless `MW_RELEASE_API` names another (GitHub Enterprise,
/// or a test's local server).
pub const DEFAULT_API: &str = "https://api.github.com";

/// HTTP GET, as the fetcher needs it.
pub trait Fetch {
    /// The body of `url`. `api` marks a request to the API host: the only
    /// kind a token may accompany.
    fn get(&mut self, url: &str, api: bool) -> Result<Vec<u8>, String>;
}

/// The real client: rustls; redirects followed (asset downloads redirect
/// to the storage host — reqwest drops the Authorization header when a
/// redirect leaves the host it was meant for).
pub struct Github {
    pub token: Option<String>,
}

impl Fetch for Github {
    fn get(&mut self, url: &str, api: bool) -> Result<Vec<u8>, String> {
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(600))
            .user_agent(concat!("mw/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| format!("HTTP client: {e}"))?;
        let mut req = client.get(url);
        if api {
            req = req.header("Accept", "application/vnd.github+json");
            if let Some(t) = self.token.as_deref().filter(|t| !t.is_empty()) {
                req = req.bearer_auth(t);
            }
        }
        let resp = req.send().map_err(|e| e.without_url().to_string())?;
        let status = resp.status();
        if !status.is_success() {
            return Err(format!("HTTP {}", status.as_u16()));
        }
        resp.bytes()
            .map(|b| b.to_vec())
            .map_err(|e| e.without_url().to_string())
    }
}

/// One file of a release.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asset {
    pub name: String,
    pub url: String,
    pub size: Option<u64>,
}

fn name_ok(s: &str, extra: &str) -> bool {
    !s.is_empty()
        && !s.starts_with(['.', '-'])
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || extra.contains(c))
}

/// `owner/name`, each part plain.
pub fn repo_ok(repo: &str) -> bool {
    repo.split_once('/')
        .is_some_and(|(o, n)| name_ok(o, "-_.") && name_ok(n, "-_."))
}

/// A tag that is safe as a URL segment and a directory name.
pub fn tag_ok(tag: &str) -> bool {
    name_ok(tag, "-_.+")
}

/// The API URL of a release: `latest`, or a tag.
pub fn release_url(api: &str, repo: &str, tag: &str) -> String {
    let api = api.trim_end_matches('/');
    if tag == "latest" {
        format!("{api}/repos/{repo}/releases/latest")
    } else {
        format!("{api}/repos/{repo}/releases/tags/{tag}")
    }
}

/// The tag and assets in the API's answer for one release.
pub fn parse_release(json: &[u8]) -> Result<(String, Vec<Asset>), String> {
    let v: serde_json::Value = serde_json::from_slice(json)
        .map_err(|e| format!("the release listing is not JSON: {e}"))?;
    let tag = v
        .get("tag_name")
        .and_then(|t| t.as_str())
        .unwrap_or_default();
    if !tag_ok(tag) {
        return Err(format!("the release listing names no usable tag ({tag:?})"));
    }
    let list = v
        .get("assets")
        .and_then(|a| a.as_array())
        .ok_or("the release listing has no assets")?;
    let mut assets = Vec::new();
    for a in list {
        let name = a.get("name").and_then(|s| s.as_str()).unwrap_or_default();
        let url = a
            .get("browser_download_url")
            .and_then(|s| s.as_str())
            .unwrap_or_default();
        // A name becomes a file name: no separators, no dot-files.
        if !name_ok(name, "-_.+") || !url_ok(url) {
            return Err(format!(
                "the release lists an asset this tool will not fetch: {name:?} at {url:?}"
            ));
        }
        assets.push(Asset {
            name: name.to_string(),
            url: url.to_string(),
            size: a.get("size").and_then(serde_json::Value::as_u64),
        });
    }
    Ok((tag.to_string(), assets))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn is_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit())
}

/// `SHA256SUMS` as name → lowercase hex digest. A line that is not
/// `<64 hex>  <name>` is an error: a damaged list verifies nothing.
pub fn parse_sums(text: &str) -> Result<BTreeMap<String, String>, String> {
    let mut out = BTreeMap::new();
    for (n, line) in text
        .lines()
        .enumerate()
        .filter(|(_, l)| !l.trim().is_empty())
    {
        let (digest, name) = line
            .split_once(char::is_whitespace)
            .ok_or_else(|| format!("SHA256SUMS line {}: expected `<sha256>  <name>`", n + 1))?;
        // `*name` is sha256sum's binary-mode marker.
        let name = name.trim().trim_start_matches('*');
        if !is_sha256(digest) || name.is_empty() {
            return Err(format!(
                "SHA256SUMS line {}: expected `<sha256>  <name>`",
                n + 1
            ));
        }
        out.insert(name.to_string(), digest.to_lowercase());
    }
    Ok(out)
}

/// `pattern` with `*` wildcards against the whole of `name`.
pub fn glob(pattern: &str, name: &str) -> bool {
    let mut parts = pattern.split('*');
    let first = parts.next().unwrap_or("");
    let Some(mut rest) = name.strip_prefix(first) else {
        return false;
    };
    let mut parts: Vec<&str> = parts.collect();
    let Some(last) = parts.pop() else {
        return rest.is_empty(); // no `*` at all: an exact name
    };
    for mid in parts {
        match rest.find(mid) {
            Some(at) => rest = &rest[at + mid.len()..],
            None => return false,
        }
    }
    rest.ends_with(last)
}

/// What `mw fleet fetch` takes without `--only`: every firmware image a
/// board can be given, and no disk image (those are gigabytes, and are
/// written with `dd`, not this tool).
pub const FIRMWARE: &[&str] = &[
    "esp-base-*",
    "rp-base-*",
    "imxrt-*",
    "firmware-nrf52-*",
    "firmware-stm32-*",
];

/// A `mw-<arch>-linux` executable: the assets that carry an attestation.
pub fn is_executable(name: &str) -> bool {
    name.strip_prefix("mw-")
        .and_then(|r| r.strip_suffix("-linux"))
        .is_some_and(|arch| !arch.is_empty() && !arch.contains('.'))
}

/// The options of `mw fleet fetch`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Args {
    pub tag: String,
    pub repo: String,
    pub api: String,
    /// Where the verified files go (a directory per tag is made in it).
    pub dir: PathBuf,
    /// Name patterns; empty means [`FIRMWARE`].
    pub only: Vec<String>,
    pub no_attestation: bool,
}

/// The cache directory releases are kept in:
/// `$XDG_CACHE_HOME/mw/releases`, else `~/.cache/mw/releases`.
pub fn cache_dir(var: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let set = |k: &str| var(k).filter(|v| !v.is_empty());
    let base = set("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| set("HOME").map(|h| PathBuf::from(h).join(".cache")))?;
    Some(base.join("mw").join("releases"))
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let tmp = path.with_extension("partial");
    std::fs::write(&tmp, bytes)
        .and_then(|()| std::fs::rename(&tmp, path))
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// What a fetch yields: the directory holding the verified files, and
/// their names.
pub type Fetched = Result<(PathBuf, Vec<String>), String>;

/// Fetches and verifies; returns the directory holding the files and
/// their names. Nothing is written for an asset that fails a check, and
/// the first failure stops the fetch.
pub fn fetch(
    a: &Args,
    net: &mut dyn Fetch,
    run: &mut dyn Runner,
    say: &mut dyn FnMut(String),
) -> Fetched {
    if !repo_ok(&a.repo) {
        return Err(format!("{:?} is not a repository (owner/name)", a.repo));
    }
    if !tag_ok(&a.tag) {
        return Err(format!("{:?} is not a release tag", a.tag));
    }
    if !url_ok(&a.api) {
        return Err(format!(
            "the release API must be https://<host> (plain http only to localhost), not {}",
            a.api
        ));
    }
    let listing = net
        .get(&release_url(&a.api, &a.repo, &a.tag), true)
        .map_err(|e| format!("release {} of {}: {e}", a.tag, a.repo))?;
    let (tag, assets) = parse_release(&listing)?;
    let by_name: BTreeMap<&str, &Asset> = assets.iter().map(|x| (x.name.as_str(), x)).collect();
    let sums_asset = by_name
        .get("SHA256SUMS")
        .ok_or_else(|| format!("release {tag} has no SHA256SUMS: nothing in it can be verified"))?;
    let sums_raw = net
        .get(&sums_asset.url, false)
        .map_err(|e| format!("SHA256SUMS: {e}"))?;
    let sums = parse_sums(&String::from_utf8_lossy(&sums_raw))?;

    let patterns: Vec<&str> = if a.only.is_empty() {
        FIRMWARE.to_vec()
    } else {
        a.only.iter().map(String::as_str).collect()
    };
    let wanted: Vec<&Asset> = assets
        .iter()
        .filter(|x| x.name != "SHA256SUMS" && !x.name.ends_with(".sha256"))
        .filter(|x| patterns.iter().any(|p| glob(p, &x.name)))
        .collect();
    if wanted.is_empty() {
        return Err(format!(
            "release {tag} has no asset matching {}",
            patterns.join(", ")
        ));
    }
    let dir = a.dir.join(&tag);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    say(format!(
        "release {tag} of {}: {} asset(s) into {}",
        a.repo,
        wanted.len(),
        dir.display()
    ));
    let mut names = Vec::new();
    for asset in wanted {
        let name = &asset.name;
        let expected = sums
            .get(name)
            .ok_or_else(|| format!("{name}: not listed in SHA256SUMS, so it cannot be verified"))?;
        let bytes = net
            .get(&asset.url, false)
            .map_err(|e| format!("{name}: {e}"))?;
        if let Some(size) = asset.size
            && bytes.len() as u64 != size
        {
            return Err(format!(
                "{name}: {} bytes arrived, the release lists {size}",
                bytes.len()
            ));
        }
        let digest = hex(&Sha256::digest(&bytes));
        if digest != *expected {
            return Err(format!(
                "{name}: SHA-256 is {digest}, SHA256SUMS says {expected}"
            ));
        }
        let mut checks = "size, SHA256SUMS".to_string();
        if let Some(sidecar) = by_name.get(format!("{name}.sha256").as_str()) {
            let raw = net
                .get(&sidecar.url, false)
                .map_err(|e| format!("{name}.sha256: {e}"))?;
            let text = String::from_utf8_lossy(&raw);
            let said = text
                .split_whitespace()
                .next()
                .unwrap_or_default()
                .to_lowercase();
            if said != digest {
                return Err(format!(
                    "{name}: its .sha256 sidecar says {said}, the file is {digest}"
                ));
            }
            checks.push_str(", .sha256");
        }
        let path = dir.join(name);
        if is_executable(name) && !a.no_attestation {
            // gh verifies a file on disk: under a name that is not the
            // final one, so a refused executable is never left in place.
            let held = dir.join(format!("{name}.unverified"));
            std::fs::write(&held, &bytes).map_err(|e| format!("{}: {e}", held.display()))?;
            let held_s = held.display().to_string();
            let verdict = run.capture(
                &Cmd::new("gh", ["attestation", "verify", &held_s, "--repo", &a.repo]),
                None,
            );
            let _ = std::fs::remove_file(&held);
            match verdict {
                Ok(o) if o.code == 0 => checks.push_str(", attestation"),
                Ok(o) => {
                    return Err(format!(
                        "{name}: the build-provenance attestation did not verify: {}",
                        o.why()
                    ));
                }
                Err(e) => {
                    return Err(format!(
                        "{name}: cannot verify its attestation ({e}); install gh, or pass --no-attestation to accept the checksums alone"
                    ));
                }
            }
        }
        write_atomic(&path, &bytes)?;
        say(format!("  ok  {name}  ({} bytes; {checks})", bytes.len()));
        names.push(name.clone());
    }
    Ok((dir, names))
}

#[cfg(test)]
pub mod testnet {
    use super::*;

    /// A release served from memory.
    #[derive(Default)]
    pub struct FakeNet {
        pub pages: BTreeMap<String, Vec<u8>>,
        /// Every URL asked for, with whether it was an API request.
        pub asked: Vec<(String, bool)>,
    }

    impl Fetch for FakeNet {
        fn get(&mut self, url: &str, api: bool) -> Result<Vec<u8>, String> {
            self.asked.push((url.to_string(), api));
            self.pages
                .get(url)
                .cloned()
                .ok_or_else(|| "HTTP 404".to_string())
        }
    }

    pub fn sha(bytes: &[u8]) -> String {
        hex(&Sha256::digest(bytes))
    }

    /// A release `tag` holding `files`, with a correct `SHA256SUMS` and a
    /// `.sha256` sidecar for every `mw-*` executable.
    pub fn release(tag: &str, files: &[(&str, &[u8])]) -> FakeNet {
        let base = format!("https://github.com/o/r/releases/download/{tag}");
        let mut net = FakeNet::default();
        let mut sums = String::new();
        let mut listed = Vec::new();
        let mut add = |net: &mut FakeNet, name: &str, body: Vec<u8>| {
            listed.push(serde_json::json!({
                "name": name, "browser_download_url": format!("{base}/{name}"), "size": body.len()
            }));
            net.pages.insert(format!("{base}/{name}"), body);
        };
        for (name, body) in files {
            sums.push_str(&format!("{}  {name}\n", sha(body)));
            add(&mut net, name, body.to_vec());
            if is_executable(name) {
                add(
                    &mut net,
                    &format!("{name}.sha256"),
                    format!("{}  {name}\n", sha(body)).into_bytes(),
                );
            }
        }
        add(&mut net, "SHA256SUMS", sums.into_bytes());
        let listing = serde_json::json!({ "tag_name": tag, "assets": listed }).to_string();
        net.pages
            .insert(release_url(DEFAULT_API, "o/r", tag), listing.into_bytes());
        net
    }
}

#[cfg(test)]
mod tests {
    use super::testnet::*;
    use super::*;
    use crate::fleet::run::fake::Fake;
    use std::io::{Read as _, Write as _};

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mw-fleet-rel-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn args(tag: &str, dir: &Path) -> Args {
        Args {
            tag: tag.into(),
            repo: "o/r".into(),
            api: DEFAULT_API.into(),
            dir: dir.to_path_buf(),
            only: Vec::new(),
            no_attestation: false,
        }
    }

    const FILES: &[(&str, &[u8])] = &[
        ("rp-base-rp2040.uf2", b"uf2 bytes"),
        ("esp-base-esp32.bin", b"esp image"),
        ("mw-x86_64-linux", b"\x7fELF executable"),
        ("x86-base.img.zst", b"a disk image, not fetched by default"),
    ];

    fn go(a: &Args, net: &mut FakeNet, run: &mut Fake) -> (Fetched, Vec<String>) {
        let mut said = Vec::new();
        let r = fetch(a, net, run, &mut |l| said.push(l));
        (r, said)
    }

    #[test]
    fn firmware_is_fetched_verified_and_written() {
        let dir = scratch("ok");
        let mut net = release("v1.2", FILES);
        let mut run = Fake::default();
        let (r, said) = go(&args("v1.2", &dir), &mut net, &mut run);
        let (out, names) = r.unwrap();
        assert_eq!(out, dir.join("v1.2"));
        assert_eq!(names, ["rp-base-rp2040.uf2", "esp-base-esp32.bin"]);
        assert_eq!(
            std::fs::read(out.join("rp-base-rp2040.uf2")).unwrap(),
            b"uf2 bytes"
        );
        assert!(!out.join("mw-x86_64-linux").exists() && !out.join("x86-base.img.zst").exists());
        assert!(!out.join("rp-base-rp2040.partial").exists());
        assert!(
            said[0].starts_with("release v1.2 of o/r: 2 asset(s) into"),
            "{said:?}"
        );
        assert_eq!(
            said[1],
            "  ok  rp-base-rp2040.uf2  (9 bytes; size, SHA256SUMS)"
        );
        // Only the listing is an API request (the only one a token may ride).
        assert_eq!(net.asked.iter().filter(|(_, api)| *api).count(), 1);
        assert!(net.asked[0].0.ends_with("/repos/o/r/releases/tags/v1.2"));
        assert!(run.seen.is_empty(), "no attestation for firmware");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_executable_needs_its_attestation() {
        let dir = scratch("exe");
        let only = |no_attestation| Args {
            only: vec!["mw-*-linux".into()],
            no_attestation,
            ..args("v1.2", &dir)
        };
        let out = dir.join("v1.2/mw-x86_64-linux");

        let mut run = Fake::default();
        let (r, said) = go(&only(false), &mut release("v1.2", FILES), &mut run);
        assert_eq!(r.unwrap().1, ["mw-x86_64-linux"]);
        assert_eq!(
            run.seen,
            [format!(
                "gh attestation verify {}.unverified --repo o/r",
                out.display()
            )]
        );
        assert!(
            said[1].ends_with("(15 bytes; size, SHA256SUMS, .sha256, attestation)"),
            "{said:?}"
        );
        assert!(out.exists() && !dir.join("v1.2/mw-x86_64-linux.unverified").exists());
        std::fs::remove_file(&out).unwrap();

        // gh says no: nothing is left under the executable's name.
        let mut run = Fake::default().on("attestation", 1, "", "no attestations found\n");
        let e = go(&only(false), &mut release("v1.2", FILES), &mut run)
            .0
            .unwrap_err();
        assert_eq!(
            e,
            "mw-x86_64-linux: the build-provenance attestation did not verify: no attestations found"
        );
        assert!(!out.exists() && !dir.join("v1.2/mw-x86_64-linux.unverified").exists());
        // No gh: an error that says how to proceed; --no-attestation does.
        let e = go(
            &only(false),
            &mut release("v1.2", FILES),
            &mut Fake::default().missing("gh"),
        )
        .0
        .unwrap_err();
        assert!(
            e.contains("cannot verify its attestation") && e.contains("--no-attestation"),
            "{e}"
        );
        assert!(!out.exists());
        let mut run = Fake::default().missing("gh");
        let (r, said) = go(&only(true), &mut release("v1.2", FILES), &mut run);
        assert!(r.is_ok() && run.seen.is_empty());
        assert!(
            said[1].ends_with("(15 bytes; size, SHA256SUMS, .sha256)"),
            "{said:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_wrong_byte_anywhere_is_refused_and_nothing_is_written() {
        let dir = scratch("bad");
        let a = Args {
            only: vec!["*".into()],
            no_attestation: true,
            ..args("v1.2", &dir)
        };
        let base = "https://github.com/o/r/releases/download/v1.2";
        let run = |net: &mut FakeNet| go(&a, net, &mut Fake::default()).0.unwrap_err();

        // The download differs from SHA256SUMS (same length, so the size passes).
        let mut net = release("v1.2", FILES);
        net.pages
            .insert(format!("{base}/rp-base-rp2040.uf2"), b"uf2 bytez".to_vec());
        let e = run(&mut net);
        assert!(
            e.starts_with("rp-base-rp2040.uf2: SHA-256 is ") && e.contains("SHA256SUMS says"),
            "{e}"
        );
        assert!(!dir.join("v1.2/rp-base-rp2040.uf2").exists());
        // A truncated download.
        let mut net = release("v1.2", FILES);
        net.pages
            .insert(format!("{base}/rp-base-rp2040.uf2"), b"uf2".to_vec());
        assert_eq!(
            run(&mut net),
            "rp-base-rp2040.uf2: 3 bytes arrived, the release lists 9"
        );
        // The sidecar disagrees.
        let mut net = release("v1.2", FILES);
        net.pages.insert(
            format!("{base}/mw-x86_64-linux.sha256"),
            format!("{}  mw-x86_64-linux\n", "0".repeat(64)).into_bytes(),
        );
        let e = run(&mut net);
        assert!(
            e.starts_with("mw-x86_64-linux: its .sha256 sidecar says 000"),
            "{e}"
        );
        // An asset SHA256SUMS does not list.
        let mut net = release("v1.2", FILES);
        net.pages.insert(
            format!("{base}/SHA256SUMS"),
            format!("{}  other\n", sha(b"x")).into_bytes(),
        );
        assert_eq!(
            run(&mut net),
            "rp-base-rp2040.uf2: not listed in SHA256SUMS, so it cannot be verified"
        );
        // A damaged list; no list at all; a missing file; a missing sidecar.
        let mut net = release("v1.2", FILES);
        net.pages.insert(
            format!("{base}/SHA256SUMS"),
            b"not a checksum line\n".to_vec(),
        );
        assert!(run(&mut net).starts_with("SHA256SUMS line 1"));
        let mut net = release("v1.2", FILES);
        net.pages.remove(&format!("{base}/SHA256SUMS"));
        assert_eq!(run(&mut net), "SHA256SUMS: HTTP 404");
        let mut net = release("v1.2", FILES);
        net.pages.remove(&format!("{base}/esp-base-esp32.bin"));
        assert_eq!(run(&mut net), "esp-base-esp32.bin: HTTP 404");
        let mut net = release("v1.2", FILES);
        net.pages.remove(&format!("{base}/mw-x86_64-linux.sha256"));
        assert_eq!(run(&mut net), "mw-x86_64-linux.sha256: HTTP 404");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_listing_and_the_arguments_are_checked() {
        let dir = scratch("args");
        let run = |a: &Args, net: &mut FakeNet| go(a, net, &mut Fake::default()).0.unwrap_err();
        let mut net = release("v1.2", FILES);
        assert_eq!(
            run(
                &Args {
                    repo: "nope".into(),
                    ..args("v1.2", &dir)
                },
                &mut net
            ),
            "\"nope\" is not a repository (owner/name)"
        );
        assert_eq!(
            run(&args("../etc", &dir), &mut net),
            "\"../etc\" is not a release tag"
        );
        let e = run(
            &Args {
                api: "http://api.example".into(),
                ..args("v1.2", &dir)
            },
            &mut net,
        );
        assert!(
            e.starts_with("the release API must be https://<host>"),
            "{e}"
        );
        assert!(
            net.asked.is_empty(),
            "nothing was fetched for bad arguments"
        );
        assert_eq!(
            run(&args("v9", &dir), &mut net),
            "release v9 of o/r: HTTP 404"
        );
        let e = run(
            &Args {
                only: vec!["nothing-*".into()],
                ..args("v1.2", &dir)
            },
            &mut net,
        );
        assert_eq!(e, "release v1.2 has no asset matching nothing-*");
        // A release without SHA256SUMS verifies nothing.
        let mut bare = FakeNet::default();
        bare.pages.insert(
            release_url(DEFAULT_API, "o/r", "v1"),
            br#"{"tag_name":"v1","assets":[]}"#.to_vec(),
        );
        assert_eq!(
            run(&args("v1", &dir), &mut bare),
            "release v1 has no SHA256SUMS: nothing in it can be verified"
        );
        // `latest` asks the latest endpoint and files under the tag it names.
        let mut net = release("v2.0", FILES);
        let listing = net.pages[&release_url(DEFAULT_API, "o/r", "v2.0")].clone();
        net.pages
            .insert(release_url(DEFAULT_API, "o/r", "latest"), listing);
        let (out, _) = go(&args("latest", &dir), &mut net, &mut Fake::default())
            .0
            .unwrap();
        assert_eq!(out, dir.join("v2.0"));
        assert!(net.asked[0].0.ends_with("/repos/o/r/releases/latest"));
        // A directory that cannot be made.
        let file = dir.join("a-file");
        std::fs::write(&file, b"").unwrap();
        let e = run(&args("v2.0", &file), &mut net);
        assert!(e.contains("a-file/v2.0"), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn listings_that_would_escape_are_refused() {
        let one = |name: &str, url: &str| {
            let j = serde_json::json!({ "tag_name": "v1", "assets": [{ "name": name, "browser_download_url": url }] });
            parse_release(j.to_string().as_bytes())
        };
        assert_eq!(
            one("a.bin", "https://h.example/a.bin").unwrap().1[0].size,
            None
        );
        for (name, url) in [
            ("../a.bin", "https://h.example/a"),
            ("dir/a.bin", "https://h.example/a"),
            (".hidden", "https://h.example/a"),
            ("-rf", "https://h.example/a"),
            ("", "https://h.example/a"),
            ("a.bin", "http://h.example/a"),
            ("a.bin", "file:///etc/passwd"),
            ("a.bin", ""),
        ] {
            let e = one(name, url).unwrap_err();
            assert!(e.contains("will not fetch"), "{name} {url}: {e}");
        }
        assert!(parse_release(b"<html>").unwrap_err().contains("not JSON"));
        assert!(
            parse_release(br#"{"assets":[]}"#)
                .unwrap_err()
                .contains("no usable tag")
        );
        assert!(
            parse_release(br#"{"tag_name":"a/b","assets":[]}"#)
                .unwrap_err()
                .contains("no usable tag")
        );
        assert_eq!(
            parse_release(br#"{"tag_name":"v1"}"#).unwrap_err(),
            "the release listing has no assets"
        );
    }

    #[test]
    fn names_sums_and_globs() {
        assert!(repo_ok("o/r") && repo_ok("my-org/my_repo.rs"));
        for bad in ["", "o", "o/", "/r", "o/r/x", "o r/x", "../x", "o/.x"] {
            assert!(!repo_ok(bad), "{bad}");
        }
        assert!(tag_ok("v1.2.3") && tag_ok("main-latest") && tag_ok("1.0+build"));
        assert!(!tag_ok("") && !tag_ok("a/b") && !tag_ok("..") && !tag_ok("a b"));

        let d = "AB".repeat(32);
        let sums = parse_sums(&format!("{d}  a.bin\n\n{d} *b.bin\n")).unwrap();
        assert_eq!(sums["a.bin"], d.to_lowercase());
        assert_eq!(sums["b.bin"], d.to_lowercase());
        for bad in [
            "nospace",
            "abc  a.bin",
            &format!("{d}  "),
            &format!("{}  a", "z".repeat(64)),
        ] {
            assert!(parse_sums(bad).is_err(), "{bad}");
        }
        assert!(glob("rp-base-*", "rp-base-rp2040.uf2"));
        assert!(glob("*", "anything") && glob("*", ""));
        assert!(
            glob("mw-*-linux", "mw-x86_64-linux") && !glob("mw-*-linux", "mw-x86_64-linux.sha256")
        );
        assert!(glob("a*b*c", "a1b2c") && !glob("a*b*c", "a1c") && !glob("a*b*c", "a1b2d"));
        assert!(glob("exact", "exact") && !glob("exact", "exactly") && !glob("x*", "y"));
        assert!(is_executable("mw-aarch64-linux"));
        assert!(
            !is_executable("mw--linux")
                && !is_executable("mw-x86_64-linux.sha256")
                && !is_executable("rp-base-rp2040.uf2")
        );
        assert!(!is_executable("mw-a.b-linux"));
    }

    #[test]
    fn the_cache_follows_xdg() {
        let xdg = |k: &str| (k == "XDG_CACHE_HOME").then(|| "/c".to_string());
        assert_eq!(cache_dir(&xdg), Some(PathBuf::from("/c/mw/releases")));
        let home = |k: &str| (k == "HOME").then(|| "/h".to_string());
        assert_eq!(
            cache_dir(&home),
            Some(PathBuf::from("/h/.cache/mw/releases"))
        );
        assert_eq!(cache_dir(&|_| None), None);
    }

    /// The real client against a socket: the token rides API requests
    /// only, and an HTTP error is an error.
    #[test]
    fn the_real_client_sends_the_token_to_the_api_only() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let mut seen = Vec::new();
            for reply in ["HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok"; 2]
                .into_iter()
                .chain(["HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"])
            {
                let (mut s, _) = listener.accept().unwrap();
                let mut req = Vec::new();
                let mut buf = [0u8; 1024];
                while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = s.read(&mut buf).unwrap();
                    assert!(n > 0);
                    req.extend_from_slice(&buf[..n]);
                }
                seen.push(String::from_utf8_lossy(&req).to_lowercase());
                s.write_all(reply.as_bytes()).unwrap();
            }
            seen
        });
        let url = format!("http://127.0.0.1:{port}/x");
        let mut gh = Github {
            token: Some("tok-secret".into()),
        };
        assert_eq!(gh.get(&url, true).unwrap(), b"ok");
        assert_eq!(gh.get(&url, false).unwrap(), b"ok");
        assert_eq!(gh.get(&url, false).unwrap_err(), "HTTP 404");
        let seen = server.join().unwrap();
        assert!(
            seen[0].contains("authorization: bearer tok-secret")
                && seen[0].contains("application/vnd.github+json"),
            "{}",
            seen[0]
        );
        assert!(!seen[1].contains("authorization"), "{}", seen[1]);
        assert!(seen[1].contains("user-agent: mw/"), "{}", seen[1]);
        let e = Github { token: None }
            .get("http://127.0.0.1:1/x", true)
            .unwrap_err();
        assert!(!e.is_empty());
    }
}
