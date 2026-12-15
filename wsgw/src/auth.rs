//! The OIDC bearer check: RFC 7662 introspection and the eight refusals
//! over its answer (brief §4).
//!
//! The page signs in to the provider itself (M8 already does this) and
//! presents the access token as `Authorization: Bearer <token>` on the
//! upgrade request. This module turns that header and the provider's
//! answer into one [`Decision`], in a fixed order, with a distinct
//! refusal for each thing that can be wrong. The order is the brief's and
//! is not an implementation detail: a page that is refused has to be told
//! *which* thing to fix, and an operator reading
//! `wsgw_auth_decisions_total` has to be able to tell "the IdP is down"
//! from "that person is not an operator here".
//!
//! # Never logged, at any level
//!
//! **The token, any part of the token, its length, and the introspection
//! client secret are never logged, never formatted, and never put in an
//! error message.** Not at `debug`, not in a panic message, not in a
//! metric label. Two things make that structural rather than a rule
//! people have to remember:
//!
//! * **No type here holds a token.** [`bearer`] hands back a borrowed
//!   `&str` that the caller passes straight to the introspection request
//!   and drops; [`Introspection`] is the provider's *answer*, which by
//!   RFC 7662 does not echo the token, and it keeps no catch-all member,
//!   so a provider that invented one could not smuggle it into a `Debug`
//!   either (there is a test for exactly that).
//! * Anything that must be held — the introspection client secret, or a
//!   token the async shell chooses to keep for the session's lifetime —
//!   goes in a [`Secret`], whose `Debug` and `Display` print
//!   `<redacted>` and whose only way out is [`Secret::expose`], named so
//!   that a reviewer can grep for every place it happens.
//!
//! What *is* logged: the [`Decision`], the subject's email, `azp`, the
//! node, the key and a per-connection id.
//!
//! # Why the introspection seam is blocking-shaped
//!
//! [`BlockingIntrospect`] is a plain `fn`, so [`check`] can run the whole
//! numbered list — header, reachability, then the six claim checks — as
//! one pure function with one fake, which is what keeps the *order*
//! tested in one place. The production path is `async` (`reqwest`'s async
//! client, brief §5) and cannot implement a `fn` that returns an answer,
//! so the shell reproduces the two lines [`check`] wraps: [`bearer`],
//! `await` the introspection, then [`decide`] — or [`Decision::
//! IdpUnreachable`] if the provider did not answer. That duplication is
//! two lines and it is deliberate: the alternative is `block_on` inside a
//! runtime thread, which is the same mistake `wsgw/Cargo.toml` refuses
//! `mwctl::zlink::ZenohLink` for.

use serde::Deserialize;

/// The issuer URL, as every other tool in this repository names it
/// (`mwctl::auth::ENV_ISSUER`, same spelling, same value).
pub const ENV_ISSUER: &str = "MW_AUTH_ISSUER";
/// The OIDC clients whose tokens this gateway accepts, comma-separated.
pub const ENV_CLIENTS: &str = "MW_WSGW_CLIENTS";
/// The audience this gateway must be named as in a token.
pub const ENV_AUDIENCE: &str = "MW_WSGW_AUDIENCE";
/// The email addresses allowed to operate nodes here, comma-separated.
pub const ENV_ALLOW: &str = "MW_WSGW_ALLOW";

/// The shortest string accepted as a bearer token.
///
/// Sixteen bytes. Nothing shorter is a JWT or an opaque Keycloak token,
/// so a shorter one is a misconfigured client, a probe or a copy-paste
/// accident — refused here rather than sent to the provider, so an
/// unauthenticated socket cannot make this gateway make an HTTP request.
/// It is a *shape* check and not a strength check: the provider decides
/// whether the token is real.
pub const MIN_TOKEN_LEN: usize = 16;

/// Something that must never be printed: the introspection client
/// secret, or a token the shell keeps for the session's lifetime.
///
/// `Debug` and `Display` both print `<redacted>`; [`Secret::expose`] is
/// the only way to the bytes and is named so that every use of it is one
/// grep away.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    /// Wraps `value`.
    #[must_use]
    pub const fn new(value: String) -> Secret {
        Secret(value)
    }

    /// The value, for the one caller that has to send it.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Whether there is anything here at all. Safe to log: an empty
    /// secret is a configuration mistake worth reporting, and "empty" is
    /// not a fact about a non-empty one.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl core::fmt::Debug for Secret {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("<redacted>")
    }
}

impl core::fmt::Display for Secret {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("<redacted>")
    }
}

/// An `aud` claim, which is one string or an array of them.
///
/// Both shapes are real: RFC 7519 §4.1.3 allows either, and Keycloak
/// emits a bare string when a token has one audience and an array when it
/// has several. A parser that handled only the array shape would accept
/// every single-audience token as having *no* audience, which with check
/// 6 below is either "nobody can connect" or — if the check were written
/// the other way round — "any audience will do". Hence both shapes, and
/// a test for each.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum Aud {
    /// `"aud": "mw-wsgw"`
    One(String),
    /// `"aud": ["mw-wsgw", "account"]`
    Many(Vec<String>),
}

impl Aud {
    /// The audiences, whichever shape they arrived in.
    pub fn iter(&self) -> impl Iterator<Item = &str> {
        let (one, many): (Option<&String>, &[String]) = match self {
            Aud::One(s) => (Some(s), &[]),
            Aud::Many(v) => (None, v.as_slice()),
        };
        one.into_iter().chain(many.iter()).map(String::as_str)
    }

    /// Whether `audience` is one of them. Exact match: an audience is an
    /// identifier the provider was configured with, not a name a human
    /// types.
    #[must_use]
    pub fn contains(&self, audience: &str) -> bool {
        self.iter().any(|a| a == audience)
    }
}

/// The provider's answer to an RFC 7662 introspection request.
///
/// Only the members this gateway decides on, which is also what keeps a
/// token out of every `Debug` of it: there is no catch-all member, so a
/// provider that echoed the token in a field of its own invention would
/// have it dropped here rather than carried into a log line.
///
/// Every member defaults, `active` included, so an answer that is
/// missing a claim fails *closed*: a missing `active` reads as
/// [`Decision::Inactive`], a missing `email_verified` as
/// [`Decision::EmailUnverified`]. The alternative — refusing to
/// deserialise — would turn a provider's added claim into
/// [`Decision::IdpUnreachable`], which is a different thing and would be
/// the wrong thing to page someone about.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Introspection {
    /// RFC 7662's one required member: whether the token is live.
    pub active: bool,
    /// The issuer that minted the token.
    pub iss: Option<String>,
    /// The client the token was issued to (RFC 7662).
    pub client_id: Option<String>,
    /// The "authorized party" (OIDC Core), which is what Keycloak fills
    /// in for a public client; `client_id` and `azp` are checked
    /// together, either one may be absent.
    pub azp: Option<String>,
    /// Who the token is for ([`Aud`]).
    pub aud: Option<Aud>,
    /// The subject's email. The one identifier of a person that is
    /// logged, and the one the allowlist is written in.
    pub email: Option<String>,
    /// Whether the provider has verified that email. An unverified
    /// address is a claim about an address, not proof of one, and the
    /// allowlist is written in addresses.
    pub email_verified: bool,
    /// Expiry, Unix seconds. Not a check here — `active` is the
    /// provider's own verdict on expiry — but brief §3 caps the session
    /// at this or 15 minutes, whichever is sooner, and that is the
    /// member it reads.
    pub exp: Option<u64>,
    /// The granted scopes, space-separated, for the log line.
    pub scope: Option<String>,
}

/// Which provider, which clients, which audience and which operators.
///
/// Four values with no defaults. Each one absent would mean "refuse
/// everybody" (no client, no audience and no allowed address can match an
/// empty list), and a service that starts and then refuses every operator
/// is worse than one that will not start: hence [`Policy::from_env`]
/// fails rather than running with a hole where a decision should be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    /// `MW_AUTH_ISSUER`, without a trailing `/`.
    pub issuer: String,
    /// `MW_WSGW_CLIENTS`: the OIDC clients whose tokens are accepted.
    pub clients: Vec<String>,
    /// `MW_WSGW_AUDIENCE`: what a token must name this gateway as.
    pub audience: String,
    /// `MW_WSGW_ALLOW`: the operators' email addresses.
    pub allow: Vec<String>,
}

/// `https://` with a host, or plain `http://` to this machine only.
///
/// The rule is `mwctl::auth::check_url`'s, and the intent was to call it
/// rather than restate it — but that module is behind mwctl's `auth`
/// feature (`tools/mwctl/src/lib.rs`: `#[cfg(feature = "auth")] pub mod
/// auth;`), which pulls in `reqwest` with `blocking`, and brief §5's
/// dependency table takes `mwctl` for "`zlink`'s pure helpers only". The
/// brief asks for both and they do not fit: adding `"auth"` to this
/// crate's `mwctl` dependency is a one-word change to `wsgw/Cargo.toml`,
/// and when it is made, this function should be deleted and
/// `mwctl::auth::check_url` called in its place. Until then the test
/// below pins the same vectors mwctl's own test pins, so the two cannot
/// drift unnoticed.
///
/// # Errors
///
/// The URL, as a sentence naming the rule it broke.
fn check_issuer_url(url: &str) -> Result<(), String> {
    if url
        .strip_prefix("https://")
        .is_some_and(|rest| !rest.is_empty() && !rest.starts_with('/'))
    {
        return Ok(());
    }
    if let Some(rest) = url.strip_prefix("http://") {
        let authority = rest.split('/').next().unwrap_or("");
        let host = authority.rsplit_once(':').map_or(authority, |(h, _)| h);
        if !authority.contains('@') && (host == "localhost" || host == "127.0.0.1") {
            return Ok(());
        }
    }
    Err(format!(
        "'{url}' is not an https URL (plain http is allowed only to localhost)"
    ))
}

impl Policy {
    /// From the environment (`var` looks a name up), the same shape as
    /// `mwctl::auth::Config::from_env` so that a unit file's
    /// `EnvironmentFile` is the only place these four values live.
    ///
    /// # Errors
    ///
    /// A sentence naming the variable and what it is for, for any of the
    /// four that is unset, empty, or — for the issuer — not a URL this
    /// gateway will talk to.
    pub fn from_env(var: impl Fn(&str) -> Option<String>) -> Result<Policy, String> {
        let get = |name: &str| {
            var(name)
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
        };
        let issuer = get(ENV_ISSUER).ok_or_else(|| {
            format!(
                "{ENV_ISSUER} is not set: the OpenID Connect issuer, e.g. https://<auth host>/realms/<realm>"
            )
        })?;
        // Trailing slashes trimmed on the way in, and again from the
        // token's `iss` when they are compared: Keycloak emits the issuer
        // without one, and a deployment that configured one must not
        // refuse every token for a punctuation mark.
        let issuer = issuer.trim_end_matches('/').to_owned();
        check_issuer_url(&issuer)?;
        let list = |name: &str, what: &str| -> Result<Vec<String>, String> {
            let raw = get(name).ok_or_else(|| format!("{name} is not set: {what}"))?;
            let items: Vec<String> = raw
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect();
            if items.is_empty() {
                return Err(format!("{name} is empty: {what}"));
            }
            Ok(items)
        };
        let clients = list(
            ENV_CLIENTS,
            "the OIDC clients whose tokens this gateway accepts, comma-separated",
        )?;
        let audience = get(ENV_AUDIENCE).ok_or_else(|| {
            format!("{ENV_AUDIENCE} is not set: what a token must name this gateway as")
        })?;
        // One audience, not a list: check 6 asks whether this gateway is
        // in the token's `aud`, and a gateway that answered to several
        // names would be a gateway nobody can reason about. A comma here
        // is a configuration mistake and is named as one.
        if audience.contains(',') {
            return Err(format!(
                "{ENV_AUDIENCE} is one audience, not a list: {audience:?}"
            ));
        }
        let allow = list(ENV_ALLOW, "the operators' email addresses, comma-separated")?;
        Ok(Policy {
            issuer,
            clients,
            audience,
            allow,
        })
    }
}

/// What the bearer check decided. One variant per numbered refusal in
/// brief §4, plus [`Decision::Ok`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// Everything checked out.
    Ok,
    /// 1. No `Authorization: Bearer <token>` worth sending to a provider.
    NoToken,
    /// 2. The provider did not answer. **Not a refusal of the user**: a
    ///    502, and a page for whoever runs the IdP.
    IdpUnreachable,
    /// 3. `active` was not true.
    Inactive,
    /// 4. The token was minted by another issuer.
    WrongIssuer,
    /// 5. Neither `client_id` nor `azp` is a client this gateway accepts.
    WrongClient,
    /// 6. This gateway is not in the token's `aud`.
    WrongAudience,
    /// 7. `email_verified` was not true.
    EmailUnverified,
    /// 8. A verified address that is not on the allowlist.
    NotAnOperator,
}

impl Decision {
    /// Every variant, for iterating the metric's label values
    /// (`wsgw_auth_decisions_total{decision=...}`).
    pub const ALL: [Decision; 9] = [
        Decision::Ok,
        Decision::NoToken,
        Decision::IdpUnreachable,
        Decision::Inactive,
        Decision::WrongIssuer,
        Decision::WrongClient,
        Decision::WrongAudience,
        Decision::EmailUnverified,
        Decision::NotAnOperator,
    ];

    /// The label a metric, a log line and the `error` envelope carry.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Decision::Ok => "ok",
            Decision::NoToken => "no-token",
            Decision::IdpUnreachable => "idp-unreachable",
            Decision::Inactive => "inactive",
            Decision::WrongIssuer => "wrong-issuer",
            Decision::WrongClient => "wrong-client",
            Decision::WrongAudience => "wrong-audience",
            Decision::EmailUnverified => "email-unverified",
            Decision::NotAnOperator => "not-an-operator",
        }
    }

    /// The HTTP status the upgrade request is answered with.
    ///
    /// Exactly brief §4's mapping, and the three groups mean three
    /// different things:
    ///
    /// * **401** — the *token* is the problem (absent, dead, or from
    ///   another issuer). Signing in again can fix it, which is what 401
    ///   tells a page to try.
    /// * **403** — the *identity* is the problem (the wrong client, the
    ///   wrong audience, an unverified address, or a person who is not
    ///   an operator here). A fresh token will not help, so a page must
    ///   not loop on it.
    /// * **502** — *this gateway's* problem: the provider did not
    ///   answer. Refusing the user with a 401 or 403 for an outage would
    ///   send an operator to reset their password over a dead IdP.
    #[must_use]
    pub const fn http_status(self) -> u16 {
        match self {
            Decision::Ok => 200,
            Decision::NoToken | Decision::Inactive | Decision::WrongIssuer => 401,
            Decision::IdpUnreachable => 502,
            Decision::WrongClient
            | Decision::WrongAudience
            | Decision::EmailUnverified
            | Decision::NotAnOperator => 403,
        }
    }
}

impl core::fmt::Display for Decision {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The token out of an `Authorization` header value.
///
/// The scheme is matched case-insensitively (RFC 7235 §2.1: the scheme is
/// case-insensitive, and `bearer` in lower case is what some clients
/// send), the token is taken after exactly one space, and anything
/// shorter than [`MIN_TOKEN_LEN`] is refused unsent.
///
/// # Errors
///
/// [`Decision::NoToken`] for a missing header, another scheme, an empty
/// token or one too short to be real. One refusal and not four: a client
/// that got the header wrong is told the header is wrong, and a prober is
/// told nothing it did not already know.
pub fn bearer(header: Option<&str>) -> Result<&str, Decision> {
    let value = header.ok_or(Decision::NoToken)?;
    let (scheme, token) = value.split_once(' ').ok_or(Decision::NoToken)?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return Err(Decision::NoToken);
    }
    // Trimmed because a header value may carry optional whitespace, and
    // `Bearer  <token>` is a client with a formatting bug rather than an
    // attacker.
    let token = token.trim();
    if token.len() < MIN_TOKEN_LEN {
        return Err(Decision::NoToken);
    }
    Ok(token)
}

/// Checks `i` against `p`: brief §4's checks 3 to 8, in that order.
///
/// Checks 1 and 2 are [`bearer`] and whether the provider answered at
/// all; [`check`] is the three of them together.
///
/// The order is the point. Every check that could narrow the set of
/// people who can connect runs before the one that names a person
/// ([`Decision::NotAnOperator`]), so the refusal an operator reads is the
/// most specific true one, and so `wsgw_auth_decisions_total` counts a
/// misconfigured audience as a misconfigured audience rather than as
/// eight people who are suddenly not operators.
#[must_use]
pub fn decide(p: &Policy, i: &Introspection) -> Decision {
    // 3. The provider's own verdict first: an inactive token is a dead
    //    token and none of its claims are worth reading.
    if !i.active {
        return Decision::Inactive;
    }
    // 4. Minted by the issuer this gateway trusts. Compared without a
    //    trailing slash on either side (see `Policy::from_env`).
    let iss = i.iss.as_deref().unwrap_or_default().trim_end_matches('/');
    if iss != p.issuer {
        return Decision::WrongIssuer;
    }
    // 5. `client_id` or `azp`: RFC 7662 names the first, OIDC Core the
    //    second, and Keycloak fills in whichever fits the client. Either
    //    one matching is enough; a token with neither matches nothing.
    let client_named = [i.client_id.as_deref(), i.azp.as_deref()]
        .into_iter()
        .flatten()
        .any(|c| p.clients.iter().any(|allowed| allowed == c));
    if !client_named {
        return Decision::WrongClient;
    }
    // 6. This gateway is named in the audience. A token minted for some
    //    other service must not work here, whoever holds it -- that is
    //    what makes a stolen token from elsewhere useless.
    if !i.aud.as_ref().is_some_and(|aud| aud.contains(&p.audience)) {
        return Decision::WrongAudience;
    }
    // 7. The address is verified before it is trusted as an identifier.
    if !i.email_verified {
        return Decision::EmailUnverified;
    }
    // 8. And it is on the allowlist. Compared case-insensitively: a
    //    domain is case-insensitive by RFC 5321 and every provider worth
    //    using normalises the local part, so `A@x.test` and `a@x.test`
    //    are one operator and an allowlist that refused one of them
    //    would be a trap, not a security boundary.
    let email = i.email.as_deref().unwrap_or_default();
    if email.is_empty() || !p.allow.iter().any(|a| a.eq_ignore_ascii_case(email)) {
        return Decision::NotAnOperator;
    }
    Decision::Ok
}

/// The introspection call, as a seam a test can fill (module docs explain
/// why it is blocking-shaped and why the async shell does not implement
/// it).
///
/// Not `server::Introspect`, the `async` shape of the same seam: a
/// different shape gets a different name (`docs/trait-style.md` rule 5).
pub trait BlockingIntrospect {
    /// Why the provider could not be asked or did not answer usefully —
    /// a timeout, a TLS failure, a 500, an unparseable body. The caller
    /// turns this into [`Decision::IdpUnreachable`]; it must not contain
    /// the token (`reqwest`'s `Error::without_url` is how mwctl keeps
    /// URLs with query strings out of its own messages).
    type Error: core::fmt::Display;

    /// Introspects `token` at the provider.
    ///
    /// # Errors
    ///
    /// [`Self::Error`] when the provider could not be asked or did not
    /// answer usefully.
    fn introspect(&self, token: &str) -> Result<Introspection, Self::Error>;
}

/// The whole of brief §4 in order: the header, the provider, the claims.
#[must_use]
pub fn check<I: BlockingIntrospect + ?Sized>(p: &Policy, i: &I, header: Option<&str>) -> Decision {
    // 1. A header with a token worth sending.
    let token = match bearer(header) {
        Ok(t) => t,
        Err(d) => return d,
    };
    // 2. An answer at all.
    match i.introspect(token) {
        // The reason is the shell's to log beside the connection id; it
        // is deliberately not folded into the decision, which is a label
        // on a metric with a bounded set of values.
        Err(_) => Decision::IdpUnreachable,
        Ok(answer) => decide(p, &answer),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ISSUER: &str = "https://auth.example/realms/fleet";
    const TOKEN: &str = "eyJhbGciOiJSUzI1NiJ9.a-long-enough-token";

    fn policy() -> Policy {
        Policy {
            issuer: ISSUER.to_owned(),
            clients: vec!["mw-web".to_owned(), "mwctl".to_owned()],
            audience: "mw-wsgw".to_owned(),
            allow: vec!["op@example.test".to_owned()],
        }
    }

    /// An answer that passes every check; each test spoils one member.
    fn good() -> Introspection {
        Introspection {
            active: true,
            iss: Some(ISSUER.to_owned()),
            client_id: Some("mw-web".to_owned()),
            azp: None,
            aud: Some(Aud::One("mw-wsgw".to_owned())),
            email: Some("op@example.test".to_owned()),
            email_verified: true,
            exp: Some(1_767_225_600),
            scope: Some("openid email".to_owned()),
        }
    }

    fn env<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| {
            pairs
                .iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| (*v).to_owned())
        }
    }

    /// A provider that answers `answer`, or nothing at all.
    struct Fake(Option<Introspection>);

    impl BlockingIntrospect for Fake {
        type Error = String;

        fn introspect(&self, token: &str) -> Result<Introspection, String> {
            assert_eq!(token, TOKEN, "the token is passed through unchanged");
            self.0
                .clone()
                .ok_or_else(|| "connection refused".to_owned())
        }
    }

    #[test]
    fn a_bearer_header_is_read_or_refused_as_no_token() {
        let header = format!("Bearer {TOKEN}");
        assert_eq!(bearer(Some(&header)), Ok(TOKEN));
        // The scheme is case-insensitive (RFC 7235), the padding is not
        // the client's fault.
        assert_eq!(bearer(Some(&format!("bearer {TOKEN}"))), Ok(TOKEN));
        assert_eq!(bearer(Some(&format!("BEARER {TOKEN}"))), Ok(TOKEN));
        assert_eq!(bearer(Some(&format!("Bearer  {TOKEN} "))), Ok(TOKEN));
        // Exactly 16 bytes is a token; 15 is not.
        assert_eq!(MIN_TOKEN_LEN, 16);
        assert_eq!(
            bearer(Some("Bearer 0123456789abcdef")),
            Ok("0123456789abcdef")
        );
        assert_eq!(
            bearer(Some("Bearer 0123456789abcde")),
            Err(Decision::NoToken)
        );
        for bad in [
            None,
            Some(""),
            Some(" "),
            Some("Bearer"),
            Some("Bearer "),
            Some("Bearer    "),
            // Another scheme, a stray comma, no scheme at all, and a tab
            // instead of the one space RFC 7235 asks for.
            Some("Basic eyJhbGciOiJSUzI1NiJ9.a-long-enough-token"),
            Some("Bearer, eyJhbGciOiJSUzI1NiJ9.a-long-enough-token"),
            Some("eyJhbGciOiJSUzI1NiJ9.a-long-enough-token"),
            Some("bearer\teyJhbGciOiJSUzI1NiJ9.a-long-enough-token"),
        ] {
            assert_eq!(bearer(bad), Err(Decision::NoToken), "{bad:?}");
        }
    }

    #[test]
    fn every_one_of_the_eight_refusals_has_its_own_decision_and_status() {
        let p = policy();
        // 1. no token
        assert_eq!(check(&p, &Fake(Some(good())), None), Decision::NoToken);
        // 2. the provider did not answer -- not the user's fault
        let header = format!("Bearer {TOKEN}");
        assert_eq!(
            check(&p, &Fake(None), Some(&header)),
            Decision::IdpUnreachable
        );
        // 3..8, each by spoiling exactly one member of a good answer.
        // One way to spoil an otherwise good answer.
        type Spoil = fn(&mut Introspection);
        let spoilt: [(Spoil, Decision); 6] = [
            (|i| i.active = false, Decision::Inactive),
            (
                |i| i.iss = Some("https://evil.example/realms/fleet".to_owned()),
                Decision::WrongIssuer,
            ),
            (
                |i| i.client_id = Some("some-other-client".to_owned()),
                Decision::WrongClient,
            ),
            (
                |i| i.aud = Some(Aud::One("mw-updates".to_owned())),
                Decision::WrongAudience,
            ),
            (|i| i.email_verified = false, Decision::EmailUnverified),
            (
                |i| i.email = Some("stranger@example.test".to_owned()),
                Decision::NotAnOperator,
            ),
        ];
        for (spoil, want) in spoilt {
            let mut i = good();
            spoil(&mut i);
            assert_eq!(decide(&p, &i), want);
            assert_eq!(check(&p, &Fake(Some(i)), Some(&header)), want);
        }
        // And a good one is accepted, through both entry points.
        assert_eq!(decide(&p, &good()), Decision::Ok);
        assert_eq!(check(&p, &Fake(Some(good())), Some(&header)), Decision::Ok);

        // The labels and the statuses, every variant, exactly.
        let seen: Vec<(&str, u16)> = Decision::ALL
            .iter()
            .map(|d| (d.as_str(), d.http_status()))
            .collect();
        assert_eq!(
            seen,
            [
                ("ok", 200),
                ("no-token", 401),
                ("idp-unreachable", 502),
                ("inactive", 401),
                ("wrong-issuer", 401),
                ("wrong-client", 403),
                ("wrong-audience", 403),
                ("email-unverified", 403),
                ("not-an-operator", 403),
            ]
        );
        assert_eq!(Decision::WrongClient.to_string(), "wrong-client");
    }

    #[test]
    fn the_checks_run_in_the_brief_s_order() {
        let p = policy();
        // An answer with everything wrong is refused on the first thing
        // that is wrong, not the last: an operator reading the refusal
        // has to be told what to fix first.
        let all_wrong = Introspection::default();
        assert_eq!(decide(&p, &all_wrong), Decision::Inactive);
        let mut i = all_wrong;
        i.active = true;
        assert_eq!(decide(&p, &i), Decision::WrongIssuer);
        i.iss = Some(ISSUER.to_owned());
        assert_eq!(decide(&p, &i), Decision::WrongClient);
        i.azp = Some("mwctl".to_owned());
        assert_eq!(decide(&p, &i), Decision::WrongAudience);
        i.aud = Some(Aud::Many(vec!["mw-wsgw".to_owned()]));
        assert_eq!(decide(&p, &i), Decision::EmailUnverified);
        i.email_verified = true;
        assert_eq!(decide(&p, &i), Decision::NotAnOperator);
        i.email = Some("op@example.test".to_owned());
        assert_eq!(decide(&p, &i), Decision::Ok);
    }

    #[test]
    fn an_audience_is_one_string_or_an_array_of_them() {
        // Both shapes, parsed from the JSON a provider really sends.
        let one: Introspection =
            serde_json::from_str(r#"{"active":true,"aud":"mw-wsgw"}"#).expect("parses");
        assert_eq!(one.aud, Some(Aud::One("mw-wsgw".to_owned())));
        let many: Introspection =
            serde_json::from_str(r#"{"active":true,"aud":["account","mw-wsgw"]}"#).expect("parses");
        assert_eq!(
            many.aud,
            Some(Aud::Many(vec!["account".to_owned(), "mw-wsgw".to_owned()]))
        );
        let none: Introspection = serde_json::from_str(r#"{"active":true}"#).expect("parses");
        assert_eq!(none.aud, None);

        // And both shapes decide the same way.
        let p = policy();
        for aud in [
            Aud::One("mw-wsgw".to_owned()),
            Aud::Many(vec!["mw-wsgw".to_owned()]),
            Aud::Many(vec!["account".to_owned(), "mw-wsgw".to_owned()]),
        ] {
            assert!(aud.contains("mw-wsgw"));
            assert!(!aud.contains("mw-updates"));
            assert_eq!(
                decide(
                    &p,
                    &Introspection {
                        aud: Some(aud),
                        ..good()
                    }
                ),
                Decision::Ok
            );
        }
        for aud in [
            None,
            Some(Aud::One(String::new())),
            Some(Aud::Many(Vec::new())),
            Some(Aud::Many(vec!["mw-wsgw-staging".to_owned()])),
            // A prefix is not a match: `contains` is over the list, not
            // over the characters.
            Some(Aud::One("mw-wsgw ".to_owned())),
        ] {
            assert_eq!(
                decide(&p, &Introspection { aud, ..good() }),
                Decision::WrongAudience
            );
        }
        assert_eq!(
            Aud::Many(vec!["a".to_owned(), "b".to_owned()])
                .iter()
                .collect::<Vec<_>>(),
            ["a", "b"]
        );
        assert_eq!(Aud::One("a".to_owned()).iter().collect::<Vec<_>>(), ["a"]);
    }

    #[test]
    fn either_client_id_or_azp_names_the_client() {
        let p = policy();
        let cases = [
            (Some("mw-web"), None, Decision::Ok),
            (None, Some("mw-web"), Decision::Ok),
            (Some("mw-web"), Some("mw-web"), Decision::Ok),
            // One of the two matching is enough, whichever it is: a
            // Keycloak public client answers with `azp` set and
            // `client_id` naming the introspecting client.
            (Some("mw-wsgw"), Some("mwctl"), Decision::Ok),
            (Some("mwctl"), Some("mw-wsgw"), Decision::Ok),
            (None, None, Decision::WrongClient),
            (Some("other"), None, Decision::WrongClient),
            (None, Some("other"), Decision::WrongClient),
            (Some("other"), Some("another"), Decision::WrongClient),
            // Exact, and case-sensitive: a client id is an identifier
            // the provider was configured with.
            (Some("MW-WEB"), None, Decision::WrongClient),
            (Some("mw-web "), None, Decision::WrongClient),
        ];
        for (client_id, azp, want) in cases {
            let i = Introspection {
                client_id: client_id.map(str::to_owned),
                azp: azp.map(str::to_owned),
                ..good()
            };
            assert_eq!(decide(&p, &i), want, "{client_id:?} {azp:?}");
        }
    }

    #[test]
    fn an_operator_is_a_verified_address_on_the_list() {
        let p = Policy {
            allow: vec!["Op@Example.test".to_owned(), "two@example.test".to_owned()],
            ..policy()
        };
        for email in ["Op@Example.test", "op@example.test", "OP@EXAMPLE.TEST"] {
            let i = Introspection {
                email: Some(email.to_owned()),
                ..good()
            };
            assert_eq!(decide(&p, &i), Decision::Ok, "{email}");
        }
        for email in [None, Some(""), Some("op@example.test.evil"), Some("op")] {
            let i = Introspection {
                email: email.map(str::to_owned),
                ..good()
            };
            assert_eq!(decide(&p, &i), Decision::NotAnOperator, "{email:?}");
        }
        // An empty allowlist allows nobody, rather than everybody.
        let none = Policy {
            allow: Vec::new(),
            ..policy()
        };
        assert_eq!(decide(&none, &good()), Decision::NotAnOperator);
    }

    #[test]
    fn the_four_values_come_only_from_the_environment() {
        let all = [
            (ENV_ISSUER, "https://auth.example/realms/fleet/"),
            (ENV_CLIENTS, " mw-web , mwctl "),
            (ENV_AUDIENCE, " mw-wsgw "),
            (ENV_ALLOW, "op@example.test,,two@example.test"),
        ];
        let p = Policy::from_env(env(&all)).expect("configured");
        assert_eq!(
            p,
            Policy {
                issuer: ISSUER.to_owned(),
                clients: vec!["mw-web".to_owned(), "mwctl".to_owned()],
                audience: "mw-wsgw".to_owned(),
                allow: vec!["op@example.test".to_owned(), "two@example.test".to_owned()],
            },
            "trailing slash trimmed, entries trimmed, empties dropped"
        );
        // Each of the four, missing, names itself.
        for (name, _) in all {
            let rest: Vec<(&str, &str)> = all.iter().copied().filter(|(n, _)| *n != name).collect();
            let e = Policy::from_env(env(&rest)).expect_err("refused");
            assert!(e.contains(name), "{e}");
            // Empty is the same as unset: a variable set to "" is a
            // decision nobody made.
            let mut blank: Vec<(&str, &str)> = all.to_vec();
            for pair in &mut blank {
                if pair.0 == name {
                    pair.1 = "  ";
                }
            }
            let e = Policy::from_env(env(&blank)).expect_err("refused");
            assert!(e.contains(name), "{e}");
        }
        // A list that is nothing but separators is empty, not a list.
        let mut commas: Vec<(&str, &str)> = all.to_vec();
        commas[1].1 = " , , ";
        let e = Policy::from_env(env(&commas)).expect_err("refused");
        assert!(e.contains(ENV_CLIENTS) && e.contains("empty"), "{e}");
        // The audience is one value.
        let mut two: Vec<(&str, &str)> = all.to_vec();
        two[2].1 = "mw-wsgw,mw-updates";
        let e = Policy::from_env(env(&two)).expect_err("refused");
        assert!(e.contains("not a list"), "{e}");
    }

    #[test]
    fn the_issuer_must_be_https_or_local_http() {
        let with = |issuer: &str| {
            Policy::from_env(env(&[
                (ENV_ISSUER, issuer),
                (ENV_CLIENTS, "mw-web"),
                (ENV_AUDIENCE, "mw-wsgw"),
                (ENV_ALLOW, "op@example.test"),
            ]))
        };
        // The same vectors `mwctl::auth`'s own test pins, so the rule
        // this restates (see `check_issuer_url`) cannot drift unseen.
        for ok in [
            "https://auth.example/realms/r",
            "http://localhost:8080/r",
            "http://127.0.0.1/x",
        ] {
            assert!(with(ok).is_ok(), "{ok}");
            assert_eq!(check_issuer_url(ok), Ok(()), "{ok}");
        }
        for bad in [
            "http://auth.example/r",
            "http://localhost.evil.example/r",
            "http://127.0.0.1@evil.example/r",
            "ftp://x",
            "https://",
            "https:///path",
            "auth.example",
        ] {
            let e = with(bad).expect_err("refused");
            assert!(e.contains("not an https URL"), "{bad}: {e}");
            assert!(check_issuer_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_trailing_slash_on_either_side_is_not_a_wrong_issuer() {
        let p = Policy {
            issuer: ISSUER.to_owned(),
            ..policy()
        };
        for iss in [ISSUER, "https://auth.example/realms/fleet/"] {
            let i = Introspection {
                iss: Some(iss.to_owned()),
                ..good()
            };
            assert_eq!(decide(&p, &i), Decision::Ok, "{iss}");
        }
        for iss in [
            None,
            Some(""),
            Some("https://auth.example/realms/other"),
            Some("https://auth.example"),
            Some("http://auth.example/realms/fleet"),
        ] {
            let i = Introspection {
                iss: iss.map(str::to_owned),
                ..good()
            };
            assert_eq!(decide(&p, &i), Decision::WrongIssuer, "{iss:?}");
        }
    }

    #[test]
    fn a_missing_member_fails_closed() {
        // Keycloak's shortest honest answer, and the one a provider
        // gives for a token it has never heard of.
        let dead: Introspection = serde_json::from_str(r#"{"active":false}"#).expect("parses");
        assert_eq!(decide(&policy(), &dead), Decision::Inactive);
        let empty: Introspection = serde_json::from_str("{}").expect("parses");
        assert!(!empty.active, "a missing `active` is not active");
        assert_eq!(decide(&policy(), &empty), Decision::Inactive);
        // A real Keycloak answer, members in its order, with the three
        // claims brief §4 added to the demo IdP (`aud`, `azp`,
        // `email_verified`).
        let real: Introspection = serde_json::from_str(
            r#"{"exp":1767225600,"iat":1767225300,"jti":"3c0f","iss":"https://auth.example/realms/fleet",
                "aud":["mw-wsgw","account"],"sub":"b6f1","typ":"Bearer","azp":"mw-web",
                "session_state":"7a2","scope":"openid email","sid":"7a2","email_verified":true,
                "email":"op@example.test","client_id":"mw-web","username":"op","active":true}"#,
        )
        .expect("parses");
        assert_eq!(decide(&policy(), &real), Decision::Ok);
        assert_eq!(real.exp, Some(1_767_225_600));
        assert_eq!(real.scope.as_deref(), Some("openid email"));
        // A member that is the wrong JSON type is an answer this gateway
        // cannot read, and `IdpUnreachable` (not a user refusal) is what
        // the shell reports for it.
        assert!(
            serde_json::from_str::<Introspection>(r#"{"active":"yes"}"#).is_err(),
            "a string is not a bool"
        );
        assert!(serde_json::from_str::<Introspection>(r#"{"aud":7}"#).is_err());
    }

    #[test]
    fn nothing_here_can_print_a_token_or_a_client_secret() {
        // A provider that echoed the token in a member of its own
        // invention: unknown members are dropped, so no `Debug` of the
        // answer can carry it.
        let body = format!(
            r#"{{"active":true,"email":"op@example.test","access_token":"{TOKEN}","token":"{TOKEN}"}}"#
        );
        let i: Introspection = serde_json::from_str(&body).expect("parses");
        let shown = format!("{i:?}");
        assert!(!shown.contains("a-long-enough-token"), "{shown}");
        assert!(!shown.contains("eyJhbGciOiJSUzI1NiJ9"), "{shown}");
        assert!(shown.contains("op@example.test"), "the email is logged");

        // The secret: `Debug`, `Display` and anything built from them.
        let s = Secret::new(TOKEN.to_owned());
        assert_eq!(format!("{s:?}"), "<redacted>");
        assert_eq!(format!("{s}"), "<redacted>");
        assert_eq!(
            format!("the secret is {s} and that is all"),
            "the secret is <redacted> and that is all"
        );
        assert!(!format!("{s:?} {s}").contains("token"));
        assert_eq!(s.expose(), TOKEN, "exactly one way out, and it is named");
        assert!(!s.is_empty());
        assert!(Secret::new(String::new()).is_empty());

        // The decision carries no token either -- it is nine words.
        for d in Decision::ALL {
            let text = format!("{d:?} {d}");
            assert!(!text.contains(TOKEN), "{text}");
        }
        // And the policy, which is configuration and is logged at start,
        // holds no secret of any kind.
        let p = format!("{:?}", policy());
        assert!(!p.contains("token") && !p.contains("secret"), "{p}");
    }
}
