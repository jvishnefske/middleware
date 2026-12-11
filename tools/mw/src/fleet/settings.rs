//! Where the remote servers are named.
//!
//! No server is built in. Each name is taken from the process environment
//! first, then — for the four `just remote` stores — from
//! `$XDG_CONFIG_HOME/mwctl/remote.env` (else `~/.config/mwctl/remote.env`,
//! beside mwctl's sign-in), and is otherwise unset, which is an error for
//! the command that needs it. The file is read as text and never run:
//! only `NAME=value` lines for exactly those four names count.
//!
//! ```text
//! MW_AUTH_ISSUER      the OpenID Connect issuer (sign-in, enrolment)
//! MW_ADMIN_URL        the enrolment server
//! MW_ZENOH_ROUTER     the mesh router, tls/host:port
//! MW_ZENOH_TLS_DIR    the directory with ca, cert and key for the router
//! MW_PKI_CA           (environment only) the mesh CA certificate file
//! MW_MESH_CA_SHA256   (environment only) the trust anchor's SHA-256
//! ```

use std::collections::BTreeMap;
use std::path::PathBuf;

/// The names the file may hold.
pub const STORED: [&str; 4] = [
    "MW_AUTH_ISSUER",
    "MW_ADMIN_URL",
    "MW_ZENOH_ROUTER",
    "MW_ZENOH_TLS_DIR",
];

/// The settings in effect: the environment over the file.
pub struct Settings<'a> {
    var: &'a dyn Fn(&str) -> Option<String>,
    file: BTreeMap<String, String>,
}

/// The file's path, when the environment says where a home is.
pub fn path(var: &dyn Fn(&str) -> Option<String>) -> Option<PathBuf> {
    let set = |k: &str| var(k).filter(|v| !v.is_empty());
    let base = set("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| set("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("mwctl").join("remote.env"))
}

/// The four names' values in the file's text; every other line is ignored
/// and no value is expanded or unquoted.
pub fn parse(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter_map(|line| line.trim().split_once('='))
        .filter(|(k, v)| STORED.contains(k) && !v.trim().is_empty())
        .map(|(k, v)| (k.to_string(), v.trim().to_string()))
        .collect()
}

impl<'a> Settings<'a> {
    /// The environment `var`, over the text of the file (when it exists).
    pub fn new(var: &'a dyn Fn(&str) -> Option<String>, file_text: Option<&str>) -> Settings<'a> {
        Settings {
            var,
            file: file_text.map(parse).unwrap_or_default(),
        }
    }

    /// The environment over the file at [`path`].
    pub fn load(var: &'a dyn Fn(&str) -> Option<String>) -> Settings<'a> {
        let text = path(var).and_then(|p| std::fs::read_to_string(p).ok());
        Settings::new(var, text.as_deref())
    }

    /// The value in effect, if any.
    pub fn get(&self, name: &str) -> Option<String> {
        (self.var)(name)
            .filter(|v| !v.is_empty())
            .or_else(|| self.file.get(name).cloned())
    }

    /// The value, or an error naming the variable.
    pub fn require(&self, name: &str) -> Result<String, String> {
        self.get(name).ok_or_else(|| {
            format!("{name} is not set: export it, or store it in mwctl/remote.env (just remote)")
        })
    }
}

/// `https://<host>`, or plain `http://` to this machine only; never with
/// userinfo (`user@`), whitespace or a missing host.
pub fn url_ok(url: &str) -> bool {
    let authority = url.split_once("://").map_or("", |(_, rest)| {
        rest.split(['/', '?', '#']).next().unwrap_or("")
    });
    !authority.is_empty()
        && !authority.contains('@')
        && !url.contains(char::is_whitespace)
        && mwctl::auth::check_url(url).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_file_sits_beside_the_sign_in() {
        let xdg = |k: &str| (k == "XDG_CONFIG_HOME").then(|| "/x".to_string());
        assert_eq!(path(&xdg), Some(PathBuf::from("/x/mwctl/remote.env")));
        let home = |k: &str| match k {
            "HOME" => Some("/h".to_string()),
            "XDG_CONFIG_HOME" => Some(String::new()),
            _ => None,
        };
        assert_eq!(
            path(&home),
            Some(PathBuf::from("/h/.config/mwctl/remote.env"))
        );
        assert_eq!(path(&|_| None), None);
    }

    #[test]
    fn only_the_four_names_count() {
        let m = parse(
            "MW_ADMIN_URL=https://admin.example\n  MW_ZENOH_ROUTER = spaced\nMW_ZENOH_ROUTER=tls/mesh.example:443  \n\
             PATH=/evil\nMW_PKI_CA=/not/stored\nMW_AUTH_ISSUER=\n# MW_ZENOH_TLS_DIR=/c\nnot a line\n",
        );
        assert_eq!(m.len(), 2, "{m:?}");
        assert_eq!(m["MW_ADMIN_URL"], "https://admin.example");
        assert_eq!(m["MW_ZENOH_ROUTER"], "tls/mesh.example:443");
    }

    #[test]
    fn the_environment_wins_over_the_file() {
        let var = |k: &str| match k {
            "MW_ADMIN_URL" => Some("https://env.example".to_string()),
            "MW_AUTH_ISSUER" => Some(String::new()),
            "MW_PKI_CA" => Some("/ca.pem".to_string()),
            _ => None,
        };
        let s = Settings::new(
            &var,
            Some("MW_ADMIN_URL=https://file.example\nMW_AUTH_ISSUER=https://auth.example\n"),
        );
        assert_eq!(s.get("MW_ADMIN_URL").unwrap(), "https://env.example");
        assert_eq!(
            s.get("MW_AUTH_ISSUER").unwrap(),
            "https://auth.example",
            "an empty variable is unset"
        );
        assert_eq!(s.get("MW_PKI_CA").unwrap(), "/ca.pem");
        assert_eq!(s.get("MW_ZENOH_ROUTER"), None);
        let e = s.require("MW_ZENOH_ROUTER").unwrap_err();
        assert!(e.contains("MW_ZENOH_ROUTER is not set"), "{e}");
        assert_eq!(s.require("MW_PKI_CA").unwrap(), "/ca.pem");
    }

    #[test]
    fn load_reads_the_file_when_there_is_one() {
        let dir = std::env::temp_dir().join(format!("mw-fleet-settings-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("mwctl")).unwrap();
        std::fs::write(
            dir.join("mwctl/remote.env"),
            "MW_ZENOH_ROUTER=tls/mesh.example:443\n",
        )
        .unwrap();
        let d = dir.display().to_string();
        let var = move |k: &str| (k == "XDG_CONFIG_HOME").then(|| d.clone());
        assert_eq!(
            Settings::load(&var).get("MW_ZENOH_ROUTER").unwrap(),
            "tls/mesh.example:443"
        );
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(Settings::load(&var).get("MW_ZENOH_ROUTER"), None);
        assert_eq!(Settings::load(&|_| None).get("MW_ZENOH_ROUTER"), None);
    }

    #[test]
    fn urls_are_https_or_local_http_without_userinfo() {
        for ok in [
            "https://admin.example",
            "https://admin.example:8443/x",
            "http://127.0.0.1:18081",
            "http://localhost/x",
        ] {
            assert!(url_ok(ok), "{ok}");
        }
        for bad in [
            "http://admin.example",
            "https://user@admin.example",
            "https://user:pw@admin.example/x",
            "http://127.0.0.1@evil.example",
            "https://",
            "https:///path",
            "ftp://admin.example",
            "admin.example",
            "https://admin.example/a b",
            "",
        ] {
            assert!(!url_ok(bad), "{bad}");
        }
    }
}
