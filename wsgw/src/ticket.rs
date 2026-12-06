//! One-time tickets, because a browser cannot set a header on a
//! WebSocket handshake.
//!
//! `new WebSocket(url)` takes a URL and an optional subprotocol list and
//! nothing else — there is no `Authorization`. The three ways round that
//! are not equal, and the choice is recorded here because it will be
//! questioned again:
//!
//! * **A query parameter carrying the bearer token.** A long-lived
//!   credential in a URL lands in access logs, proxy logs and `Referer`.
//!   No.
//! * **`Sec-WebSocket-Protocol` carrying the token.** The browser does
//!   send that header, and it is a common trick, but it puts the same
//!   credential in a protocol-negotiation field that intermediaries also
//!   log. No.
//! * **A one-time ticket**, which is what this is. `fetch` *can* set a
//!   header, so the bearer is checked on a normal HTTPS request
//!   (`POST /api/session`) and never appears in a URL at all. What does
//!   appear in one is a value that is worth nothing to anyone who finds
//!   it afterwards.
//!
//! A ticket is 32 bytes from the OS CSPRNG, hex-encoded (hex rather than
//! base64 so no dependency is added and the value is URL-safe by
//! construction), and it is:
//!
//! * **single use** — [`Tickets::redeem`] removes it, so a replay finds
//!   nothing;
//! * **short-lived** (30 s), which is a page's connect latency and not an
//!   attacker's working window;
//! * **bound to the node** named when it was minted, so a leaked ticket
//!   cannot be pointed at a different board;
//! * **bound to the subject**, with a per-subject quota so one caller's
//!   flood cannot spend anyone else's;
//! * **bound to the token's `exp`**, which caps the session: a ticket
//!   cannot outlive the credential that bought it, and a deadline longer
//!   than [`MAX_SESSION`] is clamped rather than trusted.
//!
//! The store is in memory and therefore per-process. Two replicas behind
//! one ingress would need sticky routing between the `POST` and the
//! upgrade, or a shared store; that is stated in `docs/wsgw.md` rather
//! than solved here, because one replica is what M9 deploys and a shared
//! store would be a new failure mode for no gain yet.
//!
//! Nothing here holds the bearer token. A ticket records *who* presented
//! one, never the token itself.

use std::collections::HashMap;
use std::time::Duration;

/// How long a freshly minted ticket may be redeemed for.
pub const TTL: Duration = Duration::from_secs(30);

/// Bytes of randomness in a ticket. 256 bits: the value is a bearer
/// credential for its 30 seconds, so it is sized as one.
pub const TICKET_BYTES: usize = 32;

/// The most tickets held at once, across every operator.
///
/// A mint that would exceed it is refused rather than evicting someone
/// else's ticket, and expired ones are swept first, so a pile of
/// abandoned tickets clears itself. Note what this is and is not: it
/// bounds memory, and on its own it would let one authenticated caller
/// minting at about 34 a second (1024 over the 30-second [`TTL`]) keep
/// every other operator at [`MintError::Full`] for as long as it kept
/// going. That is what [`MAX_PER_SUBJECT`] is for — refusing the
/// newcomer is still a denial of service, just pointed the other way.
pub const MAX_OUTSTANDING: usize = 1024;

/// The most tickets one subject may hold at once.
///
/// A page needs one at a time; a few covers a reload, a second tab and a
/// retry. With this in place a flood costs its author its own quota and
/// nobody else's, which is the property [`MAX_OUTSTANDING`] alone does
/// not give.
pub const MAX_PER_SUBJECT: usize = 8;

/// The longest session a ticket may authorise, whatever expiry the caller
/// passes.
///
/// `mint` takes a deadline rather than computing one, so a caller that
/// handed in an absolute Unix `exp` where a monotonic instant was wanted
/// would buy a session decades long — the module's own claim that a
/// ticket cannot outlive the credential that bought it would then be
/// false, and only another module's session cap would catch it. This
/// makes the claim true here: a deadline beyond `now + MAX_SESSION` is
/// clamped to it, so the failure direction is "shorter than asked",
/// never longer.
pub const MAX_SESSION: Duration = Duration::from_secs(15 * 60);

/// What a redeemed ticket authorises.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grant {
    /// The OIDC subject's email, as introspection reported it. Recorded
    /// so a connection's logs name the operator; **transport-asserted**,
    /// never seen by the node.
    pub subject: String,
    /// The node this ticket may reach, and only this node.
    ///
    /// Compared byte for byte on redemption. Both ends are canonical —
    /// `proto::parse_client` accepts only 16 lowercase hex digits and the
    /// mint comes from the same validation — so a case difference cannot
    /// arise in practice; if one ever did it would be a refusal, not an
    /// escalation.
    pub node: String,
    /// When the session must end whatever else happens: the token's own
    /// expiry, as monotonic time in this process.
    pub session_deadline: Duration,
}

/// Why a ticket could not be redeemed. One variant per cause, because
/// "invalid ticket" in a log is not worth writing down.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reject {
    /// No such ticket: never minted, already used, or swept.
    Unknown,
    /// Minted, but its 30 seconds are up.
    Expired,
    /// Minted for a different node than the upgrade asked for.
    WrongNode,
    /// Not 64 hex digits; rejected before any lookup.
    Malformed,
}

impl Reject {
    /// The label a metric and a log line carry.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Reject::Unknown => "unknown",
            Reject::Expired => "expired",
            Reject::WrongNode => "wrong-node",
            Reject::Malformed => "malformed",
        }
    }
}

/// Why a ticket could not be minted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MintError {
    /// The OS randomness source failed. A ticket with predictable bytes
    /// would be worse than no ticket, so this refuses rather than
    /// falling back to anything.
    NoRandomness,
    /// [`MAX_OUTSTANDING`] tickets are already outstanding, across
    /// everyone.
    Full,
    /// This subject already holds [`MAX_PER_SUBJECT`] tickets. Its own
    /// quota, so one caller's flood cannot reach anyone else's.
    SubjectFull,
}

struct Entry {
    subject: String,
    node: String,
    expires: Duration,
    session_deadline: Duration,
}

/// The outstanding tickets (module docs).
///
/// Time is injected: every method takes `now` as monotonic
/// [`Duration`], so the sweep, the expiry and the session cap are all
/// testable without a clock.
#[derive(Default)]
pub struct Tickets {
    by_value: HashMap<String, Entry>,
}

impl Tickets {
    /// An empty store.
    #[must_use]
    pub fn new() -> Self {
        Tickets {
            by_value: HashMap::new(),
        }
    }

    /// Tickets currently outstanding (diagnostic; counts expired ones
    /// that have not been swept yet).
    #[must_use]
    pub fn len(&self) -> usize {
        self.by_value.len()
    }

    /// Whether the store is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.by_value.is_empty()
    }

    /// Drops every ticket whose 30 seconds are up.
    pub fn sweep(&mut self, now: Duration) {
        self.by_value.retain(|_, e| e.expires > now);
    }

    /// Mints a ticket for `subject` to reach `node`, ending the session
    /// at `session_deadline` whatever happens.
    ///
    /// Expired tickets are swept first, so a store that filled with
    /// abandoned tickets recovers on its own.
    ///
    /// `session_deadline` is clamped to `now + `[`MAX_SESSION`], so a
    /// caller that passed an absolute timestamp where a monotonic one was
    /// wanted gets a short session rather than an endless one.
    ///
    /// # Errors
    ///
    /// [`MintError::NoRandomness`] when the OS source fails — a ticket
    /// with predictable bytes is worse than none, so there is no
    /// fallback. [`MintError::SubjectFull`] at [`MAX_PER_SUBJECT`] for
    /// this subject, [`MintError::Full`] at [`MAX_OUTSTANDING`] overall.
    pub fn mint(
        &mut self,
        subject: &str,
        node: &str,
        now: Duration,
        session_deadline: Duration,
    ) -> Result<String, MintError> {
        self.sweep(now);
        if self
            .by_value
            .values()
            .filter(|e| e.subject == subject)
            .count()
            >= MAX_PER_SUBJECT
        {
            return Err(MintError::SubjectFull);
        }
        if self.by_value.len() >= MAX_OUTSTANDING {
            return Err(MintError::Full);
        }
        let session_deadline = session_deadline.min(now.saturating_add(MAX_SESSION));
        let mut bytes = [0u8; TICKET_BYTES];
        getrandom::fill(&mut bytes).map_err(|_| MintError::NoRandomness)?;
        let value = hex(&bytes);
        self.by_value.insert(
            value.clone(),
            Entry {
                subject: subject.to_owned(),
                node: node.to_owned(),
                expires: now.saturating_add(TTL),
                session_deadline,
            },
        );
        Ok(value)
    }

    /// Redeems `value` for `node`, removing it: a second attempt with the
    /// same ticket is [`Reject::Unknown`] whatever else is true of it.
    ///
    /// # Errors
    ///
    /// [`Reject`], one variant per cause.
    pub fn redeem(&mut self, value: &str, node: &str, now: Duration) -> Result<Grant, Reject> {
        if !well_formed(value) {
            return Err(Reject::Malformed);
        }
        // Removed before anything else is decided, so no path through
        // this function can leave a redeemed ticket usable.
        let e = self.by_value.remove(value).ok_or(Reject::Unknown)?;
        if e.expires <= now {
            return Err(Reject::Expired);
        }
        if e.node != node {
            return Err(Reject::WrongNode);
        }
        Ok(Grant {
            subject: e.subject,
            node: e.node,
            session_deadline: e.session_deadline,
        })
    }
}

/// Whether `value` has a ticket's shape: exactly `2 * TICKET_BYTES`
/// lowercase hex digits. Checked before any lookup, so a malformed
/// value never reaches the store.
#[must_use]
pub fn well_formed(value: &str) -> bool {
    value.len() == TICKET_BYTES * 2
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Lowercase hex of `bytes`.
///
/// The `unwrap_or` fallbacks are unreachable: both arguments are masked
/// below 16 and `from_digit` is total there. They are spelled rather than
/// `expect`ed because this crate denies `expect`, and `'0'` rather than
/// anything louder because a panic in the middle of minting a credential
/// is worse than a value `well_formed` would still accept — and if it
/// could ever be reached it would weaken the ticket, which is why the
/// masks are right next to it.
fn hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push(char::from_digit(u32::from(b >> 4), 16).unwrap_or('0'));
        s.push(char::from_digit(u32::from(b & 0x0f), 16).unwrap_or('0'));
    }
    s
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;

    const NODE: &str = "a1da000000000001";
    const OTHER: &str = "a1da000000000002";
    const WHO: &str = "operator@example.com";
    fn s(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn a_ticket_is_sixty_four_lowercase_hex_digits_and_unpredictable() {
        let mut t = Tickets::new();
        let a = t.mint(WHO, NODE, s(0), s(600)).expect("mint");
        let b = t.mint(WHO, NODE, s(0), s(600)).expect("mint");
        assert_eq!(a.len(), TICKET_BYTES * 2);
        assert!(well_formed(&a), "{a}");
        assert_ne!(a, b, "two mints must not collide");
        assert_eq!(t.len(), 2);
    }

    #[test]
    fn redeeming_consumes_the_ticket_so_a_replay_finds_nothing() {
        let mut t = Tickets::new();
        let v = t.mint(WHO, NODE, s(0), s(600)).expect("mint");
        let g = t.redeem(&v, NODE, s(1)).expect("redeem");
        assert_eq!(
            g,
            Grant {
                subject: WHO.into(),
                node: NODE.into(),
                session_deadline: s(600),
            }
        );
        assert!(t.is_empty());
        assert_eq!(t.redeem(&v, NODE, s(1)), Err(Reject::Unknown));
    }

    #[test]
    fn a_ticket_expires_at_its_ttl_and_not_before() {
        let mut t = Tickets::new();
        let v = t.mint(WHO, NODE, s(0), s(600)).expect("mint");
        // One tick inside the window still redeems.
        assert!(t.redeem(&v, NODE, TTL - Duration::from_millis(1)).is_ok());

        let v = t.mint(WHO, NODE, s(0), s(600)).expect("mint");
        assert_eq!(t.redeem(&v, NODE, TTL), Err(Reject::Expired));
        // And it was still removed: an expired ticket is not left lying
        // about for a later clock reading to accept.
        assert!(t.is_empty());
    }

    #[test]
    fn a_ticket_cannot_be_pointed_at_a_different_node() {
        let mut t = Tickets::new();
        let v = t.mint(WHO, NODE, s(0), s(600)).expect("mint");
        assert_eq!(t.redeem(&v, OTHER, s(1)), Err(Reject::WrongNode));
        // Consumed even so: a ticket offered for the wrong node is spent,
        // not retried.
        assert_eq!(t.redeem(&v, NODE, s(1)), Err(Reject::Unknown));
    }

    #[test]
    fn a_malformed_value_is_refused_before_any_lookup() {
        let mut t = Tickets::new();
        for bad in [
            "",
            "short",
            "ZZ",
            &"a".repeat(63),
            &"a".repeat(65),
            &"A".repeat(64),
            &"g".repeat(64),
        ] {
            assert_eq!(t.redeem(bad, NODE, s(1)), Err(Reject::Malformed), "{bad:?}");
            assert!(!well_formed(bad), "{bad:?}");
        }
    }

    #[test]
    fn the_sweep_bounds_the_store_and_a_full_store_refuses_rather_than_evicting() {
        let mut t = Tickets::new();
        // Distinct subjects, because one subject is capped far lower --
        // which is the point of the next test.
        let needed = MAX_OUTSTANDING / MAX_PER_SUBJECT;
        for i in 0..needed {
            let who = format!("op{i}@example.com");
            for _ in 0..MAX_PER_SUBJECT {
                t.mint(&who, NODE, s(0), s(600)).expect("mint");
            }
        }
        assert_eq!(t.len(), MAX_OUTSTANDING);
        assert_eq!(
            t.mint("late@example.com", NODE, s(0), s(600)),
            Err(MintError::Full)
        );
        // Past the TTL the sweep inside `mint` clears them and it works
        // again, so an abandoned-ticket pile-up recovers on its own.
        let v = t
            .mint("late@example.com", NODE, TTL, s(600))
            .expect("mint after sweep");
        assert_eq!(t.len(), 1);
        assert!(t.redeem(&v, NODE, TTL).is_ok());
    }

    #[test]
    fn one_subject_cannot_spend_everyone_elses_quota() {
        let mut t = Tickets::new();
        for _ in 0..MAX_PER_SUBJECT {
            t.mint(WHO, NODE, s(0), s(600)).expect("mint");
        }
        // Its own quota is spent...
        assert_eq!(t.mint(WHO, NODE, s(0), s(600)), Err(MintError::SubjectFull));
        // ...and nobody else's is. This is the property `MAX_OUTSTANDING`
        // alone does not give.
        let other = t
            .mint("someone@example.com", NODE, s(0), s(600))
            .expect("another operator is unaffected");
        assert!(t.redeem(&other, NODE, s(1)).is_ok());
        // Redeeming returns the holder's own quota to it.
        assert!(t.mint("someone@example.com", NODE, s(1), s(600)).is_ok());
    }

    #[test]
    fn a_session_deadline_is_clamped_rather_than_trusted() {
        // A caller that handed in an absolute Unix timestamp where a
        // monotonic instant was wanted would otherwise buy a session
        // decades long.
        let mut t = Tickets::new();
        let absurd = Duration::from_secs(1_800_000_000);
        let v = t.mint(WHO, NODE, s(100), absurd).expect("mint");
        let g = t.redeem(&v, NODE, s(101)).expect("redeem");
        assert_eq!(g.session_deadline, s(100) + MAX_SESSION);
        assert!(g.session_deadline < absurd, "clamped, not trusted");
    }

    #[test]
    fn the_session_deadline_is_carried_through_rather_than_recomputed() {
        // The token's expiry caps the session; the ticket's own TTL does
        // not extend it.
        let mut t = Tickets::new();
        let v = t.mint(WHO, NODE, s(100), s(120)).expect("mint");
        let g = t.redeem(&v, NODE, s(101)).expect("redeem");
        assert_eq!(g.session_deadline, s(120));
    }

    #[test]
    fn every_rejection_has_its_own_label() {
        let labels = [
            Reject::Unknown.as_str(),
            Reject::Expired.as_str(),
            Reject::WrongNode.as_str(),
            Reject::Malformed.as_str(),
        ];
        assert_eq!(labels, ["unknown", "expired", "wrong-node", "malformed"]);
        let mut sorted = labels;
        sorted.sort_unstable();
        let mut uniq = sorted;
        let n = uniq.len();
        uniq.sort_unstable();
        assert_eq!(n, 4, "distinct labels");
    }

    #[test]
    fn hex_is_the_two_digit_lowercase_form() {
        assert_eq!(hex(&[0x00, 0x0f, 0xa5, 0xff]), "000fa5ff");
        assert_eq!(hex(&[]), "");
    }
}
