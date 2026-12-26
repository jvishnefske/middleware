//! The page's side of `mw-wsgw`: what makes an endpoint address usable,
//! which keys a session must carry before a deploy is offered, how a
//! refusal is read, and what the endpoint has actually been measured at.
//!
//! None of the protocol is here, and none of it may be. The frame
//! protocol, the ticket exchange, the sign-in and the upload sequence are
//! middleware's (`web/src/mesh/wsgw.ts` adapts the socket to the byte-stream
//! seam `deploy()` already injects, so `trustedUpload` and the published
//! `deploy()` run over the mesh **unchanged**), and the whole value of that
//! arrangement is that there is exactly **one** implementation of the
//! upload sequence. Everything in this module is a question aluda has to
//! answer about its own UI: is this address one a page can reach, is this
//! session able to carry a deploy, and does this refusal mean "sign in
//! again" or "the link dropped".
//!
//! Where a check mirrors one of middleware's, it says so and it is the
//! *page's* check, not the authority: the endpoint re-checks everything
//! (`middleware/docs/wsgw.md` §4), and the point of checking here is to
//! save an operator a round trip and a confusing refusal, never to decide.

use middleware::loader::keys;

/// A node id as the mesh writes it: 16 lowercase hex digits.
///
/// Mirrors `NODE_RE` in middleware's `web/src/mesh/wsgw.ts`, which refuses
/// a mistyped id before it costs a sign-in.
pub const NODE_ID_LEN: usize = 16;

/// Why `base_url` is not an endpoint address a page may post a token to,
/// or `None` when it is one.
///
/// Mirrors `urlOk` / `checkUrl` in middleware's `web/src/trust/oidc.ts`
/// (itself the mirror of `auth.rs`'s `check_url`): https anywhere, plain
/// http only to this machine. A bearer token must not cross a plain HTTP
/// hop, and the one exception is a local provider in front of a test.
#[must_use]
pub fn endpoint_problem(base_url: &str) -> Option<String> {
    let url = base_url.trim_end_matches('/');
    if url.is_empty() {
        return Some("no endpoint address: the `mw-wsgw` base URL is empty".to_owned());
    }
    if let Some(rest) = url.strip_prefix("https://")
        && !rest.is_empty()
        && !rest.starts_with('/')
    {
        return None;
    }
    if let Some(rest) = url.strip_prefix("http://") {
        let authority = rest.split('/').next().unwrap_or_default();
        let host = match authority.rsplit_once(':') {
            Some((host, _port)) => host,
            None => authority,
        };
        if !authority.contains('@') && (host == "localhost" || host == "127.0.0.1") {
            return None;
        }
    }
    Some(format!(
        "`{base_url}` is not an https URL (plain http is allowed only to localhost): the \
         access token is sent as a header on a normal HTTPS request, and a plain hop would \
         put it in reach of anything on the path"
    ))
}

/// Why `node` is not a node id, or `None` when it is one.
#[must_use]
pub fn node_problem(node: &str) -> Option<String> {
    if node.is_empty() {
        return Some("no node id: name the node this page should reach".to_owned());
    }
    let hex = |b: u8| b.is_ascii_digit() || (b.is_ascii_lowercase() && b <= b'f');
    if node.len() == NODE_ID_LEN && node.bytes().all(hex) {
        return None;
    }
    Some(format!(
        "`{node}` is not a node id: {NODE_ID_LEN} lowercase hex digits"
    ))
}

/// The six keys a signed deploy sends, in the order the upload sequence
/// sends them.
///
/// Taken from `middleware::loader::keys`, not spelled out here: these are
/// the same constants `mw_wsgw::policy::DEPLOY` lists and the same ones
/// `mw_posix_node::sysnode::DEPLOY_KEYS` routes to the node's controller,
/// so a renamed key is a compile error rather than a page that asks for a
/// key nothing serves.
pub const DEPLOY_KEYS: [&str; 6] = [
    keys::BEGIN.as_str(),
    keys::CHUNK.as_str(),
    keys::COMMIT.as_str(),
    keys::BIND.as_str(),
    keys::START.as_str(),
    keys::STOP.as_str(),
];

/// The read-only keys the Deploy and Scope panes ask for.
///
/// `sys/payload/binding` is deliberately in this list and deliberately
/// *not* required: `middleware/docs/wsgw.md` §8 measured that a posix-node
/// with the default `MW_GATEWAY_SYS_ALLOW` declares no responder for it,
/// so a page that required it would refuse to work against a correctly
/// configured node.
pub const READ_KEYS: [&str; 4] = [
    keys::INFO.as_str(),
    keys::MANIFEST.as_str(),
    keys::BINDING.as_str(),
    "sys/node/status",
];

/// The deploy keys the session's `ready` envelope did not list.
///
/// The endpoint sends the page the exact allowlist it holds, so a key
/// missing from it is a refusal the page can make **before it sends the
/// first frame** rather than a query that times out half way through an
/// upload (AL-WEB-17).
#[must_use]
pub fn missing_deploy_keys(listed: &[String]) -> Vec<&'static str> {
    DEPLOY_KEYS
        .iter()
        .copied()
        .filter(|key| !listed.iter().any(|k| k == key))
        .collect()
}

/// Why this session cannot carry a signed deploy, or `None` when it can.
///
/// The message names the missing keys **and both gates that could be
/// refusing them**, because `middleware/docs/wsgw.md` §8 records that a
/// denial at either one looks identical from a page — a query that times
/// out — and that neither failure logs anything anywhere. Naming them
/// turns "the deploy hung" into two things to go and look at.
#[must_use]
pub fn deploy_refusal(listed: &[String]) -> Option<String> {
    let missing = missing_deploy_keys(listed);
    if missing.is_empty() {
        return None;
    }
    Some(format!(
        "this endpoint session does not carry {}: a deploy would stall at the first \
         request, so it is not offered. Two independent gates can withhold a key and \
         neither logs anything: the router's ACL for this endpoint's certificate, and \
         the node's own served-key list (`MW_GATEWAY_SYS_ALLOW`). Add the key to \
         `MW_WSGW_ALLOW_KEYS` and check both.",
        missing.join(", ")
    ))
}

/// Whether a key may be asked for at all in this session.
///
/// Only the allowlist is checked here. The families the endpoint refuses
/// outright (`sys/trust/**`, `sys/fw/**`, `sys/os/**`, `sys/cert/**`) are
/// `mw_wsgw::policy::classify`'s decision and are tested there; a second
/// copy of that rule in a page would be a classification the deployment
/// could not change and would read as authority this side does not have.
///
/// # Errors
///
/// The sentence to show, naming the key.
pub fn check_key(listed: &[String], key: &str) -> Result<(), String> {
    if listed.iter().any(|k| k == key) {
        return Ok(());
    }
    Err(format!(
        "`{key}` is not on this endpoint's allowlist, so the page does not ask for it"
    ))
}

/// What a refusal from the endpoint or the sign-in actually means.
///
/// The distinction is the whole of AL-WEB-16: an expired session and an
/// unreachable node need opposite things from the operator, and reporting
/// the first as the second sends them to the board with a multimeter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// The sign-in is absent, expired or refused: the operator signs in
    /// again. Never reported as a node being offline.
    SignIn(String),
    /// Everything else: the link, the endpoint or the node.
    Transport(String),
}

impl Refusal {
    /// The refusal text, verbatim as middleware wrote it.
    #[must_use]
    pub fn text(&self) -> &str {
        match self {
            Refusal::SignIn(t) | Refusal::Transport(t) => t,
        }
    }

    /// What the operator should do about it.
    #[must_use]
    pub fn advice(&self) -> &'static str {
        match self {
            Refusal::SignIn(_) => {
                "the sign-in is what expired, not the node: sign in again and retry"
            }
            Refusal::Transport(_) => {
                "the connection is what failed: nothing was retried for you, because a \
                 resent signed commit is a replay the node refuses — reconnect and retry \
                 the step yourself"
            }
        }
    }

    /// Whether this is a sign-in to redo.
    #[must_use]
    pub fn needs_sign_in(&self) -> bool {
        matches!(self, Refusal::SignIn(_))
    }
}

/// Reads a failure text as a [`Refusal`].
///
/// Keyed on the three phrases middleware's own refusals end with — "sign
/// in again" (`web/src/trust/oidc.ts` `EXPIRED` and `OidcSession::token`,
/// and `web/src/mesh/wsgw.ts`'s HTTP 401 sentence), "sign in first"
/// (`OidcSession::token` with no token at all) and the 401 status itself —
/// rather than on the word "expired", which also appears in the socket
/// failure sentence ("check the URL, the certificate and whether the
/// ticket had expired") where it is *not* a sign-in to redo.
/// `the_sign_in_wordings_are_middlewares` pins those phrases against the
/// sibling checkout so a rewording there fails here instead of silently
/// reclassifying an expired session as a dead node.
#[must_use]
pub fn classify_refusal(text: &str) -> Refusal {
    let lower = text.to_ascii_lowercase();
    if lower.contains("sign in again")
        || lower.contains("sign in first")
        || lower.contains("http 401")
    {
        Refusal::SignIn(text.to_owned())
    } else {
        Refusal::Transport(text.to_owned())
    }
}

/// One measured path through the endpoint, in milliseconds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Measured {
    /// Samples.
    pub n: usize,
    /// Smallest.
    pub min_ms: f64,
    /// Mean.
    pub mean_ms: f64,
    /// Median.
    pub p50_ms: f64,
    /// 95th percentile.
    pub p95_ms: f64,
    /// 99th percentile.
    pub p99_ms: f64,
    /// Largest.
    pub max_ms: f64,
}

/// Page → endpoint → router → node → back, separate processes, **release
/// builds of both ends**, 10 ms between requests.
///
/// `middleware/docs/wsgw.md` §7, measured against a real
/// `eclipse/zenoh:1.10.1` with the shipped mutual-TLS router config and a
/// real `mw-posix-node`. Held here as data so the browser's own figures can
/// be shown beside what the endpoint has been measured at, and pinned
/// against that document by `the_measured_endpoint_figures_are_the_pinned_ones`.
pub const ROUND_TRIP: Measured = Measured {
    n: 400,
    min_ms: 0.600,
    mean_ms: 1.014,
    p50_ms: 0.905,
    p95_ms: 1.847,
    p99_ms: 2.304,
    max_ms: 3.261,
};

/// Node publication → endpoint → page, one way, mean (§7).
pub const ONE_WAY_TELEMETRY_MEAN_MS: f64 = 1.065;

/// The WebSocket hop alone, answered in the endpoint, mean (§7).
pub const WS_HOP_MEAN_MS: f64 = 0.366;

/// The cadence every §7 figure was measured at: an idle link between
/// requests, which is the honest cadence for a control loop.
pub const MEASURED_CADENCE_MS: f64 = 10.0;

/// The build profile §7's figures belong to. Naming it is not pedantry:
/// the same measurement against debug binaries reads about four times
/// worse, and that is codegen rather than transport.
pub const MEASURED_PROFILE: &str = "release";

/// What the endpoint has been measured at, as the pane says it.
#[must_use]
pub fn measured_note() -> String {
    format!(
        "endpoint measured ({MEASURED_PROFILE} builds both ends, real zenohd 1.10.1 and a \
         real mw-posix-node, {MEASURED_CADENCE_MS:.0} ms cadence, n = {}): round trip mean \
         {:.3} ms, p95 {:.3}, p99 {:.3}, max {:.3}; one-way telemetry mean \
         {ONE_WAY_TELEMETRY_MEAN_MS:.3}; the WebSocket hop alone {WS_HOP_MEAN_MS:.3}. Debug \
         builds read about four times worse, which is codegen and not the transport.",
        ROUND_TRIP.n, ROUND_TRIP.mean_ms, ROUND_TRIP.p95_ms, ROUND_TRIP.p99_ms, ROUND_TRIP.max_ms,
    )
}

/// What this transport is claimed to do, and what it is not.
///
/// Read it as the refusal it is: a 10 ms `Ts` has roughly four times the
/// p99 round trip as headroom, which makes a closed loop *look*
/// sustainable, and nobody has run one against the goldens through the
/// endpoint. So there is no new rung here, not a provisional one and not
/// one "pending confirmation" — `middleware/docs/wsgw.md` §7 and
/// `docs/fleet-rung.md` §10.4 property 5 both say what that would be worth.
pub const CLAIMED_SCOPE: &str = "what this reaches a node for: a signed deploy, and read-only \
     telemetry. No closed-loop run against the goldens has been made through this endpoint, so \
     no rung is claimed by it — the live trace below is an observation, not a verdict on the \
     transport.";

/// Why a browser figure below about a millisecond is "about".
pub const CLOCK_NOTE: &str = "measured with performance.now(), which the browser coarsens \
     deliberately: without cross-origin isolation it is quantised to the order of 100 µs and \
     may be clamped to a whole millisecond. Read these as approximate, and take the numbers \
     that matter from the endpoint's own measurement.";

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use std::path::PathBuf;

    use super::*;

    /// The sibling middleware checkout: a path dependency of this
    /// workspace, so it is always beside this one.
    fn middleware_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../middleware")
    }

    #[test]
    fn an_endpoint_address_must_be_https_or_local() {
        assert_eq!(endpoint_problem("https://wsgw.example.com"), None);
        assert_eq!(endpoint_problem("https://wsgw.example.com/"), None);
        assert_eq!(endpoint_problem("http://localhost:8099"), None);
        assert_eq!(endpoint_problem("http://127.0.0.1:8099"), None);

        let e = endpoint_problem("").expect("an empty address is not one");
        assert!(e.contains("empty"), "{e}");
        // Plain http anywhere else: refused, with the reason.
        let e = endpoint_problem("http://wsgw.example.com").expect("plain http is refused");
        assert!(e.contains("only to localhost"), "{e}");
        assert!(
            e.contains("header"),
            "the reason is the token, not a style rule: {e}"
        );
        // A userinfo component would make `localhost` the password, not the
        // host (middleware's `urlOk` refuses it for the same reason).
        assert!(endpoint_problem("http://evil.example.com@localhost").is_some());
        assert!(endpoint_problem("https://").is_some(), "no host");
        assert!(
            endpoint_problem("wss://wsgw.example.com").is_some(),
            "the page posts to https"
        );
    }

    #[test]
    fn a_node_id_is_sixteen_lowercase_hex_digits() {
        assert_eq!(node_problem("00000000000000a1"), None);
        assert_eq!(node_problem("0123456789abcdef"), None);
        for bad in [
            "",
            "00000000000000A1",
            "0000000000000a1",
            "00000000000000a12",
            "00000000000000g1",
            "0000000000000 a1",
        ] {
            let e = node_problem(bad).unwrap_or_else(|| panic!("{bad:?} must be refused"));
            assert!(
                e.contains("16 lowercase hex digits") || e.contains("no node id"),
                "{e}"
            );
        }
    }

    /// The six deploy keys are middleware's constants, not strings typed
    /// here — the compile is the check, and this pins what they spell so a
    /// rename is visible in the diff of this test too.
    #[test]
    fn the_deploy_keys_are_middlewares_own_constants() {
        assert_eq!(
            DEPLOY_KEYS,
            [
                "sys/loader/begin",
                "sys/loader/chunk",
                "sys/loader/commit",
                "sys/payload/bind",
                "sys/payload/start",
                "sys/payload/stop",
            ]
        );
        assert_eq!(
            READ_KEYS,
            [
                "sys/info",
                "sys/manifest",
                "sys/payload/binding",
                "sys/node/status",
            ]
        );
    }

    #[test]
    fn a_session_missing_a_deploy_key_is_refused_before_the_first_frame() {
        let full: Vec<String> = DEPLOY_KEYS
            .iter()
            .chain(READ_KEYS.iter())
            .map(|s| (*s).to_owned())
            .collect();
        assert_eq!(missing_deploy_keys(&full), Vec::<&str>::new());
        assert_eq!(deploy_refusal(&full), None);

        // The endpoint's default list without `sys/loader/commit`: the
        // upload would reach the last step and stall there.
        let without_commit: Vec<String> = full
            .iter()
            .filter(|k| *k != "sys/loader/commit")
            .cloned()
            .collect();
        assert_eq!(missing_deploy_keys(&without_commit), ["sys/loader/commit"]);
        let text = deploy_refusal(&without_commit).expect("a deploy must be refused");
        assert!(text.contains("sys/loader/commit"), "{text}");
        assert!(text.contains("MW_WSGW_ALLOW_KEYS"), "{text}");
        assert!(text.contains("MW_GATEWAY_SYS_ALLOW"), "{text}");
        assert!(
            text.contains("neither logs anything"),
            "both gates are silent, and the message has to say so: {text}"
        );

        // An empty list refuses, and names every key rather than the first.
        let text = deploy_refusal(&[]).expect("an empty allowlist carries no deploy");
        for key in DEPLOY_KEYS {
            assert!(text.contains(key), "{key} missing from: {text}");
        }

        // `sys/payload/binding` is read-only and absent on a default
        // posix-node (wsgw.md §8): it must NOT block a deploy.
        let no_binding: Vec<String> = full
            .iter()
            .filter(|k| *k != "sys/payload/binding")
            .cloned()
            .collect();
        assert_eq!(deploy_refusal(&no_binding), None);
    }

    #[test]
    fn a_key_off_the_allowlist_is_not_asked_for() {
        let listed = vec!["sys/info".to_owned()];
        assert_eq!(check_key(&listed, "sys/info"), Ok(()));
        let e = check_key(&listed, "sys/trust/claim").expect_err("claiming needs presence");
        assert!(e.contains("sys/trust/claim"), "{e}");
        assert!(e.contains("allowlist"), "{e}");
        let e = check_key(&[], "sys/info").expect_err("an empty list allows nothing");
        assert!(e.contains("sys/info"), "{e}");
    }

    /// AL-WEB-16's rule: an expired sign-in is a sign-in to redo, and a
    /// dropped socket is not. Both arrive as the same `Failed(text)`.
    #[test]
    fn an_expired_session_is_told_apart_from_a_dead_link() {
        for text in [
            "the sign-in to https://idp.example.com has expired: sign in again (this page \
             keeps no refresh token)",
            "not signed in to https://idp.example.com: sign in first",
            "the gateway did not accept this sign-in (HTTP 401 — inactive): sign in again",
            "the code expired before it was approved; sign in again",
        ] {
            let r = classify_refusal(text);
            assert!(r.needs_sign_in(), "must read as a sign-in: {text}");
            assert_eq!(r.text(), text, "the refusal is shown verbatim");
            assert!(r.advice().contains("sign in again"));
            assert!(
                !r.advice().contains("offline"),
                "an expired session is never reported as an offline node"
            );
        }

        for text in [
            // The word "expired" appears here and means the ticket, not
            // the sign-in: classifying it as a sign-in would send the
            // operator to the wrong place.
            "the gateway socket failed (the browser does not say why; check the URL, the \
             certificate and whether the ticket had expired)",
            "the gateway closed the connection (code 1006): reconnect by calling wsgwPort() \
             again",
            "the gateway refused (HTTP 403 — not-an-operator): you may not operate node \
             00000000000000a1",
        ] {
            let r = classify_refusal(text);
            assert!(!r.needs_sign_in(), "must not read as a sign-in: {text}");
            assert!(
                r.advice().contains("replay"),
                "the advice says why nothing was retried for you: {}",
                r.advice()
            );
        }
    }

    /// The phrases [`classify_refusal`] keys on are middleware's, so they
    /// are asserted against the sibling checkout rather than trusted.
    #[test]
    fn the_sign_in_wordings_are_middlewares() {
        let oidc = std::fs::read_to_string(middleware_dir().join("web/src/trust/oidc.ts"))
            .expect("middleware's web/src/trust/oidc.ts must exist beside this checkout");
        assert!(
            oidc.contains("sign in again"),
            "an expired OIDC session must still end in `sign in again`"
        );
        assert!(
            oidc.contains("sign in first"),
            "a session with no token at all must still end in `sign in first`"
        );
        let wsgw = std::fs::read_to_string(middleware_dir().join("web/src/mesh/wsgw.ts"))
            .expect("middleware's web/src/mesh/wsgw.ts must exist beside this checkout");
        assert!(
            wsgw.contains("sign in again"),
            "the endpoint's 401 sentence must still end in `sign in again`"
        );
        // And the transport sentence this must NOT read as a sign-in.
        assert!(
            wsgw.contains("whether the ticket had expired"),
            "the socket failure sentence is the one `expired` would mis-classify"
        );
        // No reconnect loop upstream, which is why there is none here.
        assert!(
            wsgw.contains("No reconnect loop"),
            "the adapter must still refuse to reconnect; aluda's retry policy follows it"
        );
    }

    /// §7 of `middleware/docs/wsgw.md` is where these numbers come from.
    /// Pinned against the document: a re-measurement that moves them has
    /// to move them here too, rather than leaving the pane quoting a figure
    /// nobody measured.
    #[test]
    fn the_measured_endpoint_figures_are_the_pinned_ones() {
        let raw = std::fs::read_to_string(middleware_dir().join("docs/wsgw.md"))
            .expect("middleware's docs/wsgw.md must exist beside this checkout");
        // Prose wraps and emphasis marks sit mid-phrase, so the phrases
        // below are matched against the document with its whitespace and
        // its `**` collapsed. The figures are in a table and need neither.
        let doc = raw
            .replace('*', "")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        for figure in [
            ROUND_TRIP.min_ms,
            ROUND_TRIP.mean_ms,
            ROUND_TRIP.p50_ms,
            ROUND_TRIP.p95_ms,
            ROUND_TRIP.p99_ms,
            ROUND_TRIP.max_ms,
            ONE_WAY_TELEMETRY_MEAN_MS,
            WS_HOP_MEAN_MS,
        ] {
            let text = format!("{figure:.3}");
            assert!(
                doc.contains(&text),
                "{text} is not in middleware/docs/wsgw.md any more: re-read §7"
            );
        }
        assert!(
            doc.contains("release builds of both ends"),
            "the profile is half the figure"
        );
        assert!(
            doc.contains("No rung is claimed yet"),
            "if upstream ever claims a rung, this side's wording has to be revisited"
        );
        assert_eq!(ROUND_TRIP.n, 400);

        // The note the pane shows carries the figures and the profile.
        let note = measured_note();
        assert!(note.contains("1.014"), "{note}");
        assert!(note.contains("2.304"), "{note}");
        assert!(note.contains("release"), "{note}");
        assert!(note.contains("four times worse"), "{note}");
    }

    /// Nothing in this crate may claim, imply or reserve a rung for the
    /// browser transport. The constant is the place that would be tempted.
    #[test]
    fn the_claimed_scope_is_a_deploy_and_telemetry_and_not_a_rung() {
        assert!(CLAIMED_SCOPE.contains("signed deploy"));
        assert!(CLAIMED_SCOPE.contains("read-only telemetry"));
        assert!(CLAIMED_SCOPE.contains("no rung is claimed"));
        assert!(
            !CLAIMED_SCOPE.contains("C7"),
            "no rung may be named here, not even as one to come"
        );
        assert!(CLOCK_NOTE.contains("performance.now()"));
        assert!(CLOCK_NOTE.contains("coarsen"));
    }
}
