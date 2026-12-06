//! Every bound this endpoint enforces, with a name, a value and a reason
//! (brief §3) — and all of it over an *injected* clock.
//!
//! Nothing here reads a clock, sleeps, or holds an async primitive. A
//! [`Bucket`], an [`Idle`] and an [`InFlight`] are three small state
//! machines the session shell drives: it passes the monotonic time it
//! already has (`Instant::now() - started`, as a [`Duration`]) and the
//! shell is where tokio's timers and semaphores live. That is deliberate:
//! a limit tested against a real timer is a limit tested against the test
//! machine's load, and this file is where the arithmetic is decided.
//!
//! # Why a bound at all, for each of them
//!
//! A page is an untrusted client on the far side of an authenticated
//! socket. Every one of these numbers answers "what can one connection
//! cost the gateway before someone notices" — bytes buffered, frames
//! queued, requests outstanding on the mesh, seconds held open. The two
//! that are *not* about cost are [`Limits::SESSION`] (a bearer token's
//! authority must expire, so the session built on it must too) and
//! [`Limits::HANDSHAKE`] (an upgraded socket that never says `hello` is a
//! socket nobody is using).

use core::time::Duration;

/// One token of a [`Bucket`], in the fixed-point units `tokens` is kept
/// in: a whole token is `SCALE`, and the bucket gains `rate` units per
/// nanosecond, so a token takes `SCALE / rate` nanoseconds to refill.
///
/// Integers rather than a float, and nanoseconds rather than seconds,
/// because a rate limiter whose refill is exact is a rate limiter whose
/// boundary can be asserted: at 64/s a token is exactly 15_625_000 ns and
/// one nanosecond less is exactly one token short.
const SCALE: u128 = 1_000_000_000;

/// The numbers from brief §3, each as a named constant with its reason.
///
/// The struct carries them as fields so a test (and a future
/// configuration file) can vary one without touching the rest; the
/// associated constants are the deployment's values and
/// [`Limits::new`] is the pair of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// The largest WebSocket message read. A larger one closes the
    /// connection.
    pub max_message_bytes: usize,
    /// The longest frame run the splitter will assemble.
    pub max_frame_bytes: usize,
    /// Requests outstanding on the mesh for one connection.
    pub in_flight: usize,
    /// Requests per second, sustained.
    pub rate_per_second: u32,
    /// Requests the bucket will let through back to back.
    pub burst: u32,
    /// Frames queued towards the page before telemetry is dropped.
    pub outbound_queue: usize,
    /// No inbound message for this long closes the connection.
    pub idle: Duration,
    /// The longest a session lives, whatever else happens.
    pub session: Duration,
    /// From the upgrade to the `hello` envelope.
    pub handshake: Duration,
}

impl Limits {
    /// 64 KiB. A loader chunk frame is ≈520 bytes
    /// (`middleware::loader::CHUNK_MAX` is 512), so this is 100 chunks of
    /// headroom for a page that batches, and still small enough that a
    /// connection cannot make the gateway hold a megabyte per socket.
    pub const MAX_MESSAGE_BYTES: usize = 64 * 1024;

    /// `middleware::serial::frame::MAX_WIRE_FRAME`, because the frame run
    /// on this socket is the one a UART carries, byte for byte; a longer
    /// run is not a big frame, it is not a frame. Restating the number
    /// here would be a second place for it to be wrong.
    pub const MAX_FRAME_BYTES: usize = middleware::serial::frame::MAX_WIRE_FRAME;

    /// Eight. The page's upload sequence is serial (chunk, then the next
    /// chunk), so eight is already generous; what it bounds is how many
    /// mesh queries one page can have the gateway holding open.
    pub const IN_FLIGHT: usize = 8;

    /// 64 requests per second sustained. A 512-byte chunk at 64/s is
    /// 32 KiB/s of upload, which is a deploy that finishes, and it is two
    /// orders of magnitude above the one-request-per-pane-refresh traffic
    /// a Scope pane makes.
    pub const RATE_PER_SECOND: u32 = 64;

    /// 128 requests back to back. Twice the rate, so a page that opens a
    /// pane and fires its whole first screenful of reads at once is not
    /// punished for it, and a page that keeps doing so is.
    pub const BURST: u32 = 128;

    /// 64 frames towards the page. When it is full the gateway **stops
    /// reading the mesh subscription** and drops the newest publication
    /// (counted as `wsgw_telemetry_dropped_total`): telemetry is never
    /// buffered without bound, because a slow page must not become the
    /// gateway's memory leak.
    pub const OUTBOUND_QUEUE: usize = 64;

    /// 60 s without an inbound message. Long enough that a page watching
    /// telemetry without asking for anything stays connected through a
    /// laptop's wifi hiccup, short enough that a tab someone closed
    /// badly does not hold a mesh session all afternoon.
    pub const IDLE: Duration = Duration::from_secs(60);

    /// 15 minutes, or the token's `exp` if that is sooner (the shell
    /// takes the minimum; `exp` is on
    /// [`crate::auth::Introspection`]). The session's authority is the
    /// bearer token's, and authority that cannot expire is not
    /// authority — re-authenticating means reconnecting.
    pub const SESSION: Duration = Duration::from_secs(15 * 60);

    /// 5 s from the upgrade to `hello`. The handshake is one text
    /// message over an already-open socket; anything slower is not a page
    /// that is about to work.
    pub const HANDSHAKE: Duration = Duration::from_secs(5);

    /// The deployment's limits: every associated constant above.
    #[must_use]
    pub const fn new() -> Limits {
        Limits {
            max_message_bytes: Limits::MAX_MESSAGE_BYTES,
            max_frame_bytes: Limits::MAX_FRAME_BYTES,
            in_flight: Limits::IN_FLIGHT,
            rate_per_second: Limits::RATE_PER_SECOND,
            burst: Limits::BURST,
            outbound_queue: Limits::OUTBOUND_QUEUE,
            idle: Limits::IDLE,
            session: Limits::SESSION,
            handshake: Limits::HANDSHAKE,
        }
    }

    /// A full token bucket for one connection, starting at `now`.
    #[must_use]
    pub const fn bucket(&self, now: Duration) -> Bucket {
        Bucket::new(self.rate_per_second, self.burst, now)
    }

    /// An idle clock for one connection, last heard from at `now`.
    #[must_use]
    pub const fn idle_clock(&self, now: Duration) -> Idle {
        Idle::new(self.idle, now)
    }

    /// An empty in-flight counter for one connection.
    #[must_use]
    pub const fn in_flight_counter(&self) -> InFlight {
        InFlight::new(self.in_flight)
    }
}

impl Default for Limits {
    fn default() -> Self {
        Limits::new()
    }
}

/// A token bucket over injected monotonic time: `rate` tokens a second,
/// at most `burst` of them held.
///
/// One request costs one token. Over the rate the connection is closed
/// with `rate-limited` rather than having the frame queued, because a
/// page that is over 64/s is not a page whose next frame is worth
/// delivering late.
///
/// The arithmetic is exact (see `SCALE`): the bucket gains
/// `rate` units per nanosecond of elapsed time and a token costs
/// 1_000_000_000 units, so at 64/s the 65th request in a second is
/// refused until exactly 15_625_000 ns after the 64th was granted, and
/// not a nanosecond sooner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bucket {
    rate: u32,
    burst: u32,
    tokens: u128,
    last: Duration,
}

impl Bucket {
    /// A full bucket of `burst` tokens refilling at `rate` a second, as
    /// of `now`.
    ///
    /// A `rate` of zero is a bucket that never refills: the `burst`
    /// tokens it starts with are all it will ever grant. That is the
    /// honest reading of "zero per second" and not a special case.
    #[must_use]
    pub const fn new(rate: u32, burst: u32, now: Duration) -> Bucket {
        Bucket {
            rate,
            burst,
            tokens: (burst as u128) * SCALE,
            last: now,
        }
    }

    /// Takes a token for one request at `now`, or refuses.
    ///
    /// `now` is monotonic time from the session's start. A `now` that
    /// goes *backwards* earns nothing and does not move the bucket's
    /// clock back: a bucket must not be refillable by lying about the
    /// time.
    pub fn allow(&mut self, now: Duration) -> bool {
        let elapsed = now.saturating_sub(self.last).as_nanos();
        if now > self.last {
            self.last = now;
        }
        let gained = elapsed.saturating_mul(u128::from(self.rate));
        self.tokens = self
            .tokens
            .saturating_add(gained)
            .min(u128::from(self.burst) * SCALE);
        if self.tokens >= SCALE {
            self.tokens -= SCALE;
            true
        } else {
            false
        }
    }

    /// Whole tokens available as of the last [`Bucket::allow`], for a log
    /// line. Not a decision: only `allow` refills.
    #[must_use]
    pub const fn tokens(&self) -> u32 {
        // Bounded by `burst`, so the cast cannot lose anything.
        (self.tokens / SCALE) as u32
    }

    /// Tokens a second.
    #[must_use]
    pub const fn rate(&self) -> u32 {
        self.rate
    }

    /// The most tokens held at once.
    #[must_use]
    pub const fn burst(&self) -> u32 {
        self.burst
    }
}

/// How long since the page last said anything, against a limit.
///
/// Inbound only. A gateway that counted its own telemetry writes as
/// activity would hold a connection open for a page that went away
/// mid-stream, which is exactly the case the idle timeout is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Idle {
    last: Duration,
    limit: Duration,
}

impl Idle {
    /// An idle clock with limit `limit`, last heard from at `now`.
    #[must_use]
    pub const fn new(limit: Duration, now: Duration) -> Idle {
        Idle { last: now, limit }
    }

    /// Records an inbound message at `now`. A `now` in the past is
    /// ignored, so a clock that stutters cannot extend a session.
    pub fn touch(&mut self, now: Duration) {
        if now > self.last {
            self.last = now;
        }
    }

    /// Whether the connection has been silent for the limit.
    ///
    /// The boundary is inclusive: at exactly the limit it has expired.
    /// "60 s with no inbound message" is a deadline, and a deadline that
    /// passes at 60.000000001 s is a deadline nobody can assert.
    #[must_use]
    pub fn expired(&self, now: Duration) -> bool {
        now.saturating_sub(self.last) >= self.limit
    }

    /// When the last inbound message arrived.
    #[must_use]
    pub const fn last(&self) -> Duration {
        self.last
    }

    /// The silence this clock tolerates.
    #[must_use]
    pub const fn limit(&self) -> Duration {
        self.limit
    }
}

/// Requests outstanding on the mesh for one connection: a plain counter.
///
/// Deliberately not a `tokio::sync::Semaphore`. The rule in §3 is that
/// over the limit **the frame waits** rather than erroring, and waiting
/// is the shell's business (it owns the task and the permit's lifetime).
/// What belongs here is the arithmetic, which is what gets a test.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InFlight {
    used: usize,
    max: usize,
}

impl InFlight {
    /// An empty counter admitting `max` at once.
    #[must_use]
    pub const fn new(max: usize) -> InFlight {
        InFlight { used: 0, max }
    }

    /// Takes a slot, or refuses because `max` are already out.
    pub fn try_acquire(&mut self) -> bool {
        if self.used < self.max {
            self.used += 1;
            true
        } else {
            false
        }
    }

    /// Gives a slot back. Saturating: a release without an acquire is a
    /// bug in the caller, and underflowing the counter would turn that
    /// bug into a connection that can never make another request.
    pub fn release(&mut self) {
        self.used = self.used.saturating_sub(1);
    }

    /// Slots in use.
    #[must_use]
    pub const fn used(&self) -> usize {
        self.used
    }

    /// Slots at once.
    #[must_use]
    pub const fn max(&self) -> usize {
        self.max
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 1 / 64 s, the exact gap between two tokens at the documented rate.
    const TOKEN_NS: u64 = 15_625_000;

    fn ns(n: u64) -> Duration {
        Duration::from_nanos(n)
    }

    #[test]
    fn the_limits_are_the_numbers_the_brief_names() {
        let l = Limits::new();
        assert_eq!(l, Limits::default());
        assert_eq!(l.max_message_bytes, 64 * 1024);
        assert_eq!(l.in_flight, 8);
        assert_eq!((l.rate_per_second, l.burst), (64, 128));
        assert_eq!(l.outbound_queue, 64);
        assert_eq!(l.idle, Duration::from_secs(60));
        assert_eq!(l.session, Duration::from_secs(900));
        assert_eq!(l.handshake, Duration::from_secs(5));
        // Pinned against the frame layer itself: a run longer than one
        // wire frame is not a frame, and 1030 is what that is today
        // (`MAX_RAW_FRAME` 1024, COBS overhead, one delimiter).
        assert_eq!(l.max_frame_bytes, middleware::serial::frame::MAX_WIRE_FRAME);
        assert_eq!(l.max_frame_bytes, 1030);
        // And a maximal loader chunk is well inside both bounds (§3).
        assert_eq!(middleware::loader::CHUNK_MAX, 512);
        assert!(middleware::loader::CHUNK_MAX + 32 < l.max_frame_bytes);
    }

    #[test]
    fn a_burst_is_exactly_the_documented_size_and_then_nothing() {
        let l = Limits::new();
        let mut b = l.bucket(Duration::ZERO);
        assert_eq!((b.rate(), b.burst()), (64, 128));
        assert_eq!(b.tokens(), 128);
        for i in 0..128 {
            assert!(b.allow(Duration::ZERO), "token {i} of the burst");
        }
        assert_eq!(b.tokens(), 0);
        assert!(!b.allow(Duration::ZERO), "the 129th in the same instant");
    }

    #[test]
    fn the_bucket_refills_at_the_documented_rate_and_no_faster() {
        let mut b = Bucket::new(64, 1, Duration::ZERO);
        assert!(b.allow(Duration::ZERO), "the one token it starts with");
        assert!(!b.allow(Duration::ZERO));
        // One nanosecond short of 1/64 s is one token short.
        assert!(!b.allow(ns(TOKEN_NS - 1)));
        assert!(b.allow(ns(TOKEN_NS)), "exactly 1/64 s refills one token");
        assert!(!b.allow(ns(TOKEN_NS)));
        // The fraction already earned is not thrown away by the refusal
        // above: the next token is due one full interval after the last
        // grant, not one interval after the last attempt.
        assert!(!b.allow(ns(2 * TOKEN_NS - 1)));
        assert!(b.allow(ns(2 * TOKEN_NS)));
        // A whole second grants exactly the rate, no more.
        let mut b = Bucket::new(64, 64, Duration::ZERO);
        for _ in 0..64 {
            assert!(b.allow(Duration::ZERO));
        }
        for i in 0..64 {
            assert!(b.allow(Duration::from_secs(1)), "second-worth {i}");
        }
        assert!(!b.allow(Duration::from_secs(1)), "and not a 65th");
    }

    #[test]
    fn an_idle_connection_banks_a_burst_and_no_more() {
        let mut b = Limits::new().bucket(Duration::ZERO);
        for _ in 0..128 {
            assert!(b.allow(Duration::ZERO));
        }
        // An hour of silence at 64/s would be 230_400 tokens; the bucket
        // holds a burst.
        let hour = Duration::from_secs(3600);
        for i in 0..128 {
            assert!(b.allow(hour), "banked token {i}");
        }
        assert!(!b.allow(hour));
        assert_eq!(b.tokens(), 0);
    }

    #[test]
    fn a_clock_that_goes_backwards_earns_nothing() {
        let mut b = Bucket::new(64, 1, Duration::from_secs(10));
        assert!(b.allow(Duration::from_secs(10)));
        assert!(!b.allow(Duration::ZERO), "no credit for going back");
        // And the bucket's own clock did not move back with it: one
        // interval after the *grant* is still when the next token is due.
        assert!(!b.allow(Duration::from_secs(10) + ns(TOKEN_NS - 1)));
        assert!(b.allow(Duration::from_secs(10) + ns(TOKEN_NS)));
    }

    #[test]
    fn a_rate_of_zero_grants_its_burst_once_and_never_again() {
        let mut b = Bucket::new(0, 2, Duration::ZERO);
        assert!(b.allow(Duration::ZERO));
        assert!(b.allow(Duration::ZERO));
        assert!(!b.allow(Duration::from_secs(86_400)));
    }

    #[test]
    fn the_idle_clock_expires_at_the_boundary_and_not_before() {
        let l = Limits::new();
        let mut i = l.idle_clock(Duration::ZERO);
        assert_eq!(i.limit(), Duration::from_secs(60));
        assert_eq!(i.last(), Duration::ZERO);
        assert!(!i.expired(Duration::ZERO));
        assert!(!i.expired(Duration::from_secs(60) - ns(1)));
        assert!(i.expired(Duration::from_secs(60)), "the boundary is out");
        assert!(i.expired(Duration::from_secs(600)));
        // An inbound message resets it, and the next 60 s run from there.
        i.touch(Duration::from_secs(59));
        assert_eq!(i.last(), Duration::from_secs(59));
        assert!(!i.expired(Duration::from_secs(118)));
        assert!(i.expired(Duration::from_secs(119)));
        // A stuttering clock cannot extend it.
        i.touch(Duration::from_secs(1));
        assert_eq!(i.last(), Duration::from_secs(59));
    }

    #[test]
    fn in_flight_refuses_at_the_max_and_recovers_on_release() {
        let mut f = Limits::new().in_flight_counter();
        assert_eq!((f.used(), f.max()), (0, 8));
        for i in 1..=8 {
            assert!(f.try_acquire(), "slot {i}");
            assert_eq!(f.used(), i);
        }
        assert!(!f.try_acquire(), "the 9th waits");
        assert_eq!(f.used(), 8);
        f.release();
        assert_eq!(f.used(), 7);
        assert!(f.try_acquire());
        assert!(!f.try_acquire());
        // A release with nothing out is ignored rather than wrapping.
        let mut empty = InFlight::new(1);
        empty.release();
        assert_eq!(empty.used(), 0);
        assert!(empty.try_acquire());
        assert!(!empty.try_acquire());
        // A limit of zero admits nothing, rather than everything.
        let mut none = InFlight::new(0);
        assert!(!none.try_acquire());
    }
}
