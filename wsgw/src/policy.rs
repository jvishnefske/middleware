//! What a page may ask a node for, decided here and nowhere else.
//!
//! Two layers, and the first of them is not configurable:
//!
//! 1. [`classify`] refuses whole families of key outright —
//!    `sys/trust/**`, `sys/fw/**`, `sys/os/**`, `sys/cert/**` — whatever
//!    any allowlist says. `sys/trust/claim` is refused *by
//!    classification*, not by being left off a list, because claiming a
//!    node needs physical presence and no configuration mistake should be
//!    able to open it (`docs/fleet-rung.md` §4). The *shape* is
//!    `mw_gateway::update::classify`'s — an unconditional classification
//!    under a configurable allowlist — but not the same families: the
//!    serial gateway's `Never` is `sys/trust/**` and `sys/fw/**`, it
//!    reaches `sys/trust/info` through its update classification first,
//!    and it says nothing about `sys/os/` or `sys/cert/`. This endpoint
//!    refuses all four, because none of them can cross this protocol
//!    anyway (a root chunk is 64 KiB against a 1024-byte frame) and a
//!    refusal is better than a truncation.
//! 2. [`KeyAllow`] is the operator-facing allowlist: exact request keys,
//!    and separately the telemetry prefixes a page may subscribe to and
//!    publish on. It can only ever *narrow* what layer 1 permits.
//!
//! There is a decision here for every frame kind the page can send —
//! [`KeyAllow::request`], [`KeyAllow::subscribe`], [`KeyAllow::publish`]
//! — so no kind reaches the mesh having been gated only by the router.
//!
//! # Why not reuse `mw_gateway::bridge::SysAllow`
//!
//! Its shape is right — exact match, constructor-validated, bounded — but
//! `MAX_SYS_ALLOW` is eight keys and the default set here is ten: six
//! deploy keys ([`DEPLOY`]) and four read-only ones ([`READ`]). So this
//! is the same shape with a bound that fits the job, and nothing is
//! borrowed but the idea.
//!
//! # Why an allowlist at all, when the router has an ACL
//!
//! The router decides what the *gateway's* certificate may reach. This
//! decides what a *page* may ask the gateway for, and it is deliberately
//! narrower: a compromised page must not be able to reach a key merely
//! because the gateway's own identity could. Defence in depth, with the
//! two decisions made by different parties.
//!
//! The two gates are independent and the router's is the outer one, which
//! has a consequence worth stating: **telemetry this list permits can
//! still be refused by the router**, and that is the right way round. A
//! zenoh ACL rule covers a message only if the rule's key expression
//! *includes* the message's key, so a rule granting
//! `app/proc/*/state` does not grant `app/**`. The committed test router
//! (`deploy/zenoh/mtls/zenohd.json5`) grants a `tool` subject
//! `app/proc/*/state`, `app/telemetry/**` and `app/log/**` and nothing
//! else; a deployment whose payload publishes elsewhere — aluda's C6 rig
//! publishes `app/robot/**` and widens its own test router for exactly
//! this reason — needs that rule widened as a separate change to the
//! router's configuration. So [`KeyAllow`]'s telemetry list is **empty by
//! default**: a deployment states which expressions it means, and the
//! router independently agrees or does not. Defaulting it to all of
//! `app/` would have been a list wider than the ACL, which is the one
//! thing this module must not be.

use middleware::Key;
use middleware::loader::keys as loader_keys;

/// The one segment every telemetry key sits below: a page reads
/// application topics, and nothing under `sys/` is a telemetry topic.
pub const APP_ROOT: &str = "app";

/// The most keys an allowlist may carry. Room for the default set twice
/// over; a configuration longer than this is a mistake, not a policy.
pub const MAX_ALLOW: usize = 32;

/// What [`classify`] decided about a key, before any allowlist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    /// Never through this endpoint, whatever the allowlist says.
    Never,
    /// Not refused outright; the allowlist decides.
    Allowed,
}

/// Why a key was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// A family this endpoint never forwards ([`classify`]).
    Never,
    /// Not on this deployment's allowlist.
    NotListed,
}

impl Refusal {
    /// The label a metric and a log line carry.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Refusal::Never => "never",
            Refusal::NotListed => "not-listed",
        }
    }
}

/// The key families this endpoint never forwards, whatever is configured.
///
/// * `sys/trust/**` — claiming and re-keying need presence. This is the
///   one that matters most: it is what keeps the endpoint a transport
///   rather than a second authority.
/// * `sys/fw/**` — a firmware update is not an operator-from-a-browser
///   operation; it has its own signed path (`mw-updates`).
/// * `sys/os/**`, `sys/cert/**` — the node's own operating system and
///   certificate lifecycle, likewise.
#[must_use]
pub fn classify(key: Key<'_>) -> Class {
    let s = key.as_str();
    if s.starts_with("sys/trust/")
        || s.starts_with("sys/fw/")
        || s.starts_with("sys/os/")
        || s.starts_with("sys/cert/")
        // Belt and braces. `Key`'s `PartialEq` compares the text, so
        // anything equal to this already matched the prefix above; it is
        // here so that a reader looking for the claim key finds it named,
        // and so that moving the constant cannot quietly move the rule.
        || key == loader_keys::TRUST_CLAIM
    {
        Class::Never
    } else {
        Class::Allowed
    }
}

/// What a page may ask for: exact request keys, and the telemetry
/// expressions it may subscribe to (module docs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyAllow {
    keys: Vec<String>,
    telemetry: Vec<String>,
}

/// The deploy keys, as a page's upload sequence sends them. The same six
/// `mw_posix_node::sysnode::DEPLOY_KEYS` routes straight to the node's
/// controller, which is what makes a signed deploy over the mesh possible
/// at all (`docs/fleet-rung.md` §7).
pub const DEPLOY: [Key<'static>; 6] = [
    loader_keys::BEGIN,
    loader_keys::CHUNK,
    loader_keys::COMMIT,
    loader_keys::BIND,
    loader_keys::START,
    loader_keys::STOP,
];

/// The read-only keys a Deploy pane and a Scope pane need: what the node
/// is, what it is running, and what it is bound to.
pub const READ: [Key<'static>; 4] = [
    loader_keys::INFO,
    loader_keys::MANIFEST,
    loader_keys::BINDING,
    Key::from_static("sys/node/status"),
];

impl Default for KeyAllow {
    /// The deploy keys and the read-only keys, and **no telemetry**: what
    /// a page may subscribe to is named per deployment, because the
    /// router has to grant it too (module docs).
    fn default() -> Self {
        // Through `new`, so the sorted-and-deduplicated invariant is
        // established in exactly one place.
        let keys = DEPLOY.into_iter().chain(READ);
        KeyAllow::new(keys, []).unwrap_or(KeyAllow {
            keys: Vec::new(),
            telemetry: Vec::new(),
        })
    }
}

impl KeyAllow {
    /// An allowlist of request `keys`, plus the `telemetry` **prefixes** a
    /// page may subscribe to.
    ///
    /// A telemetry entry is a key, not a glob: `app/robot` admits
    /// `app/robot` and everything below it, segment-wise, exactly as
    /// `middleware::key::Filter::Prefix` defines it and as the
    /// subscription the endpoint declares will mean. `app` on its own is
    /// all of it. Matching is **segment-wise** on purpose — a string
    /// prefix would let `app/robotics/x` in on an entry meaning
    /// `app/robot`, which is not what anyone writing that entry meant.
    ///
    /// `None` when a request key is one [`classify`] refuses anyway
    /// (listing it would read as permission that is not there) or sits
    /// under [`APP_ROOT`] (telemetry is the other
    /// argument's business — two ways to say one thing is one too many);
    /// when a telemetry entry is not under [`APP_ROOT`]; or when either
    /// list is longer than [`MAX_ALLOW`].
    #[must_use]
    pub fn new<'k>(
        keys: impl IntoIterator<Item = Key<'k>>,
        telemetry: impl IntoIterator<Item = Key<'k>>,
    ) -> Option<Self> {
        let mut out: Vec<String> = Vec::new();
        for k in keys {
            if classify(k) == Class::Never || under_app(k.as_str()) {
                return None;
            }
            out.push(k.as_str().to_owned());
        }
        let mut tel: Vec<String> = Vec::new();
        for t in telemetry {
            if !under_app(t.as_str()) {
                return None;
            }
            tel.push(t.as_str().to_owned());
        }
        if out.len() > MAX_ALLOW || tel.len() > MAX_ALLOW {
            return None;
        }
        out.sort_unstable();
        out.dedup();
        tel.sort_unstable();
        tel.dedup();
        Some(KeyAllow {
            keys: out,
            telemetry: tel,
        })
    }

    /// Parses the two comma-separated lists, `MW_WSGW_ALLOW_KEYS` and
    /// `MW_WSGW_ALLOW_TELEMETRY`. A telemetry entry may be written with a
    /// trailing `/**`, which is how a router ACL spells the same thing;
    /// it is read as the prefix it names.
    ///
    /// # Errors
    ///
    /// The offending entry, as a sentence naming what is wrong with it.
    pub fn parse(keys_spec: &str, telemetry_spec: &str) -> Result<Self, String> {
        let mut keys: Vec<String> = Vec::new();
        for raw in keys_spec
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let key = Key::new(raw).map_err(|e| format!("{raw:?} is not a key ({e:?})"))?;
            if classify(key) == Class::Never {
                return Err(format!(
                    "{raw:?} is a key this endpoint never forwards; it cannot be allowed"
                ));
            }
            if under_app(key.as_str()) {
                return Err(format!(
                    "{raw:?} is telemetry; name it in MW_WSGW_ALLOW_TELEMETRY instead"
                ));
            }
            keys.push(key.as_str().to_owned());
        }
        let mut tel: Vec<String> = Vec::new();
        for raw in telemetry_spec
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            // `app/robot/**` and `app/robot` name the same prefix; the
            // first is how a router ACL spells it, so both are accepted
            // and nobody has to remember which form this wants.
            let trimmed = raw
                .strip_suffix("/**")
                .or_else(|| raw.strip_suffix('/'))
                .unwrap_or(raw);
            let key =
                Key::new(trimmed).map_err(|e| format!("{raw:?} is not a key prefix ({e:?})"))?;
            if !under_app(key.as_str()) {
                return Err(format!(
                    "{raw:?} is not telemetry; every prefix must be {APP_ROOT:?} or below it"
                ));
            }
            tel.push(key.as_str().to_owned());
        }
        if keys.len() > MAX_ALLOW {
            return Err(format!("at most {MAX_ALLOW} keys, got {}", keys.len()));
        }
        if tel.len() > MAX_ALLOW {
            return Err(format!(
                "at most {MAX_ALLOW} telemetry expressions, got {}",
                tel.len()
            ));
        }
        keys.sort_unstable();
        keys.dedup();
        tel.sort_unstable();
        tel.dedup();
        Ok(KeyAllow {
            keys,
            telemetry: tel,
        })
    }

    /// The exact keys listed, for the `ready` envelope the page is sent.
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.keys.iter().map(String::as_str)
    }

    /// The telemetry prefixes a page may subscribe to, for the `ready`
    /// envelope and for the mesh subscriptions the endpoint declares on
    /// the page's behalf.
    pub fn telemetry(&self) -> impl Iterator<Item = &str> {
        self.telemetry.iter().map(String::as_str)
    }

    /// Whether `key` may be forwarded as a *request* to the node.
    ///
    /// # Errors
    ///
    /// [`Refusal::Never`] for a family this endpoint never forwards,
    /// [`Refusal::NotListed`] for anything else absent from the list.
    pub fn request(&self, key: Key<'_>) -> Result<(), Refusal> {
        if classify(key) == Class::Never {
            return Err(Refusal::Never);
        }
        if self.keys.iter().any(|k| k == key.as_str()) {
            return Ok(());
        }
        Err(Refusal::NotListed)
    }

    /// Whether `key` may be *published* by the page.
    ///
    /// The same rule as [`KeyAllow::subscribe`], deliberately: a page may
    /// publish exactly where it may read, and nothing under `sys/` at
    /// all. It is a separate method rather than a second caller of
    /// `subscribe` because a publication is a different decision that
    /// happens to have the same answer, and a reader of the session code
    /// should see the decision being made rather than inferring it.
    ///
    /// A page's publication is how a closed control loop would eventually
    /// drive a plant (aluda's rig publishes `app/robot/pose` and
    /// `app/robot/goal`), so this exists even though M9's scope is deploy
    /// and read-only telemetry: leaving the frame kind ungated until it
    /// was needed would be leaving it ungated.
    ///
    /// # Errors
    ///
    /// [`Refusal::Never`] outside [`APP_ROOT`], [`Refusal::NotListed`]
    /// inside it but outside the configured prefixes.
    pub fn publish(&self, key: Key<'_>) -> Result<(), Refusal> {
        self.subscribe(key)
    }

    /// Whether `key` may be *subscribed* to for telemetry.
    ///
    /// Anything outside [`APP_ROOT`] is [`Refusal::Never`] — a page reads
    /// application topics and nothing under `sys/` is one. Inside it, the
    /// configured prefixes decide, segment-wise.
    ///
    /// # Errors
    ///
    /// [`Refusal`], as above.
    pub fn subscribe(&self, key: Key<'_>) -> Result<(), Refusal> {
        if !under_app(key.as_str()) {
            return Err(Refusal::Never);
        }
        if self
            .telemetry
            .iter()
            .any(|t| below(key.as_str(), t.as_str()))
        {
            Ok(())
        } else {
            Err(Refusal::NotListed)
        }
    }
}

/// Whether `key` is [`APP_ROOT`] or a key below it, segment-wise.
#[must_use]
pub fn under_app(key: &str) -> bool {
    below(key, APP_ROOT)
}

/// Whether `key` is `prefix` or sits below it **segment-wise**, which is
/// what `middleware::key::Filter::Prefix` means: `app` matches `app` and
/// `app/x`, and does not match `apple`. A plain `starts_with` would, and
/// an allowlist that admitted `app/robotics/secret` on an entry reading
/// `app/robot` would be wrong in the direction that matters.
#[must_use]
fn below(key: &str, prefix: &str) -> bool {
    key == prefix
        || (key.len() > prefix.len()
            && key.starts_with(prefix)
            && key.as_bytes().get(prefix.len()) == Some(&b'/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn k(s: &'static str) -> Key<'static> {
        Key::from_static(s)
    }

    #[test]
    fn trust_fw_os_and_cert_families_are_never_forwarded() {
        for key in [
            "sys/trust/claim",
            "sys/trust/info",
            "sys/trust/propose",
            "sys/fw/begin",
            "sys/fw/commit",
            "sys/os/info",
            "sys/cert/install",
        ] {
            assert_eq!(classify(k(key)), Class::Never, "{key}");
            assert_eq!(
                KeyAllow::default().request(k(key)),
                Err(Refusal::Never),
                "{key}"
            );
        }
        // And the loader's own constant for claiming, named rather than
        // spelled, so moving it cannot quietly move the rule.
        assert_eq!(classify(loader_keys::TRUST_CLAIM), Class::Never);
    }

    #[test]
    fn the_default_list_is_the_deploy_keys_and_the_read_keys_with_no_telemetry() {
        let a = KeyAllow::default();
        for key in DEPLOY {
            assert_eq!(a.request(key), Ok(()), "{}", key.as_str());
        }
        for key in READ {
            assert_eq!(a.request(key), Ok(()), "{}", key.as_str());
        }
        // No telemetry by default: the router has to grant it too, so a
        // deployment names it rather than inheriting it (module docs).
        assert_eq!(a.telemetry().count(), 0);
        assert_eq!(a.subscribe(k("app/telemetry/x")), Err(Refusal::NotListed));
        // Ten keys, and every one of them named: a list that grew by
        // accident is a list nobody checked.
        let listed: Vec<&str> = a.keys().collect();
        assert_eq!(
            listed,
            [
                "sys/info",
                "sys/loader/begin",
                "sys/loader/chunk",
                "sys/loader/commit",
                "sys/manifest",
                "sys/node/status",
                "sys/payload/bind",
                "sys/payload/binding",
                "sys/payload/start",
                "sys/payload/stop",
            ]
        );
    }

    #[test]
    fn a_key_not_on_the_list_is_refused_as_unlisted_not_as_never() {
        let a = KeyAllow::default();
        // A real key, served by a node, deliberately not offered here.
        assert_eq!(a.request(k("sys/peers")), Err(Refusal::NotListed));
        assert_eq!(a.request(k("app/telemetry/x")), Err(Refusal::NotListed));
        assert_eq!(Refusal::NotListed.as_str(), "not-listed");
        assert_eq!(Refusal::Never.as_str(), "never");
    }

    #[test]
    fn telemetry_is_subscribable_only_where_it_was_named_and_only_under_app() {
        let on = KeyAllow::new([loader_keys::INFO], [k("app/robot")]).expect("list");
        assert_eq!(on.subscribe(k("app/robot")), Ok(()), "the prefix itself");
        assert_eq!(on.subscribe(k("app/robot/wheels")), Ok(()));
        // Segment-wise, not a string prefix: this is the one that would
        // have let a neighbouring topic in.
        assert_eq!(on.subscribe(k("app/robotics/x")), Err(Refusal::NotListed));
        // Named narrowly, so a sibling topic is not swept in.
        assert_eq!(on.subscribe(k("app/telemetry/x")), Err(Refusal::NotListed));
        // Never, not NotListed: `sys/` is not telemetry whatever is listed.
        assert_eq!(on.subscribe(k("sys/log")), Err(Refusal::Never));
        assert_eq!(on.telemetry().collect::<Vec<_>>(), ["app/robot"]);

        // All of it is sayable, for a deployment whose router grants it.
        let wide = KeyAllow::new([loader_keys::INFO], [k("app")]).expect("list");
        assert_eq!(wide.subscribe(k("app/anything")), Ok(()));
        assert_eq!(wide.subscribe(k("app")), Ok(()));
        // And `apple` is not `app`, which is the whole point.
        assert_eq!(wide.subscribe(k("apple")), Err(Refusal::Never));
    }

    #[test]
    fn a_never_key_cannot_be_listed_and_the_two_lists_do_not_overlap() {
        assert_eq!(KeyAllow::new([k("sys/trust/claim")], []), None);
        assert_eq!(
            KeyAllow::new([k("app/x")], []),
            None,
            "telemetry is not a request key"
        );
        assert_eq!(
            KeyAllow::new([loader_keys::INFO], [k("sys/log")]),
            None,
            "a key outside app is not telemetry"
        );
        let many: Vec<Key<'static>> =
            core::iter::repeat_n(loader_keys::INFO, MAX_ALLOW + 1).collect();
        assert_eq!(KeyAllow::new(many, []), None, "bounded before dedup");
    }

    #[test]
    fn parse_reads_a_list_and_names_what_is_wrong_with_a_bad_one() {
        let a = KeyAllow::parse(
            " sys/info , sys/manifest , sys/info ",
            "app/robot/** , app/log/ , app/telemetry ",
        )
        .expect("parses");
        assert_eq!(a.keys().collect::<Vec<_>>(), ["sys/info", "sys/manifest"]);
        // All three spellings land on the prefix they name.
        assert_eq!(
            a.telemetry().collect::<Vec<_>>(),
            ["app/log", "app/robot", "app/telemetry"]
        );

        let e = KeyAllow::parse("sys/trust/claim", "").expect_err("refused");
        assert!(e.contains("never forwards"), "{e}");
        let e = KeyAllow::parse("not a key", "").expect_err("refused");
        assert!(e.contains("is not a key"), "{e}");
        let e = KeyAllow::parse("app/robot/x", "").expect_err("refused");
        assert!(e.contains("MW_WSGW_ALLOW_TELEMETRY"), "{e}");
        let e = KeyAllow::parse("", "sys/log").expect_err("refused");
        assert!(e.contains("not telemetry"), "{e}");
        let long = core::iter::repeat_n("sys/info", MAX_ALLOW + 1)
            .collect::<Vec<_>>()
            .join(",");
        let e = KeyAllow::parse(&long, "").expect_err("refused");
        assert!(e.contains("at most"), "{e}");
        let long_tel = core::iter::repeat_n("app/x", MAX_ALLOW + 1)
            .collect::<Vec<_>>()
            .join(",");
        let e = KeyAllow::parse("", &long_tel).expect_err("refused");
        assert!(e.contains("telemetry expressions"), "{e}");
    }

    #[test]
    fn a_page_may_publish_exactly_where_it_may_read_and_never_under_sys() {
        let a = KeyAllow::new([loader_keys::INFO], [k("app/robot")]).expect("list");
        assert_eq!(a.publish(k("app/robot/goal")), Ok(()));
        assert_eq!(a.publish(k("app/other/x")), Err(Refusal::NotListed));
        assert_eq!(a.publish(k("sys/log")), Err(Refusal::Never));
        // The claim key is refused as a publication too, which matters:
        // a `put` is not a query, but an ungated one would be a hole of
        // its own shape.
        assert_eq!(a.publish(loader_keys::TRUST_CLAIM), Err(Refusal::Never));
        // And the default list, having no telemetry, publishes nothing.
        assert_eq!(
            KeyAllow::default().publish(k("app/robot/goal")),
            Err(Refusal::NotListed)
        );
    }

    #[test]
    fn an_empty_list_allows_nothing_rather_than_everything() {
        let a = KeyAllow::parse("", "").expect("parses");
        assert_eq!(a.keys().count(), 0);
        assert_eq!(a.telemetry().count(), 0);
        assert_eq!(a.request(loader_keys::INFO), Err(Refusal::NotListed));
        assert_eq!(a.subscribe(k("app/x")), Err(Refusal::NotListed));
    }
}
