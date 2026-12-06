//! The counters `GET /metrics` serves, and their text exposition
//! (brief §7).
//!
//! Prometheus' text format is a `fmt::Display`, which is the whole
//! reason there is no metrics dependency here: the exposition is nine
//! families of integers and writing them is less code than configuring a
//! registry, with nothing in the lock file to keep pinned.
//!
//! Everything is an atomic, so one [`Metrics`] is shared by every
//! connection task behind an `Arc` with no lock on the hot path. The
//! loads are `Relaxed`: a scrape is not a synchronisation point, and two
//! counters that disagree by one event for a few nanoseconds are two
//! counters a human reads the same way.
//!
//! # Labels are bounded, deliberately
//!
//! Every label value here comes from a closed set — [`Decision::ALL`],
//! [`Reject::ALL`], [`RequestResult::ALL`], `accepted|rejected` — except
//! the request key, which comes from the deployment's allowlist and is
//! fixed at construction. A key the gateway was not configured for is
//! counted under [`OTHER_KEY`] rather than given a label value of its
//! own: a client that can add a time series by asking for a key can make
//! the scrape, and then the storage behind it, unbounded. That is the
//! usual way a metrics endpoint becomes the easiest denial of service in
//! a service.

use crate::auth::Decision;
use crate::frames::Reject;
use core::fmt;
use core::sync::atomic::{AtomicU64, Ordering};
use core::time::Duration;

/// The label value for a request on a key this gateway was not
/// configured with. Not a key: the angle brackets are not valid in a
/// `middleware::Key`, so this can never collide with a real one.
pub const OTHER_KEY: &str = "<other>";

/// The histogram's buckets: an upper bound in **microseconds** and the
/// `le` label it is published under, in seconds.
///
/// Chosen so that the two round trips this service will be judged on are
/// both legible:
///
/// * **~1 ms**, the C6 pose→wheels measurement over zenoh on loopback
///   with no WebSocket hop (brief §10). Three buckets straddle it
///   (0.5 ms, 1 ms, 2 ms), so "the hop cost us 50%" and "the hop cost us
///   nothing" are different pictures rather than the same bar.
/// * **~100 ms**, a deploy pane's request over a real network. 0.05,
///   0.1 and 0.25 straddle that, so a page that feels slow can be shown
///   to be slow.
///
/// 0.01 is there because brief §10's rung question is whether a 10 ms
/// `Ts` lock-step survives this gateway: that number deserves a bucket
/// edge of its own and not an interpolation between 0.005 and 0.025. The
/// top two (1 s, 5 s) are the tail where only a retry or
/// `mwctl::zlink::QUERY_TIMEOUT` lives; anything past them is `+Inf` and
/// is a timeout being reported as a latency.
///
/// Microseconds as the internal unit because the bucket comparison is
/// then exact integer arithmetic — a boundary that cannot be asserted is
/// a boundary nobody can hold a service to — and seconds in the label
/// because Prometheus' base unit for time is the second.
pub const BUCKETS: [(u64, &str); 12] = [
    (500, "0.0005"),
    (1_000, "0.001"),
    (2_000, "0.002"),
    (5_000, "0.005"),
    (10_000, "0.01"),
    (25_000, "0.025"),
    (50_000, "0.05"),
    (100_000, "0.1"),
    (250_000, "0.25"),
    (500_000, "0.5"),
    (1_000_000, "1.0"),
    (5_000_000, "5.0"),
];

/// How a forwarded request ended: `wsgw_requests_total{result=...}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestResult {
    /// The node answered.
    Ok,
    /// The allowlist or the classification refused the key
    /// ([`crate::policy::Refusal`]); nothing was sent to the mesh.
    Denied,
    /// The query's deadline passed with no reply.
    Timeout,
    /// The node answered with a `HandlerError`, or the mesh failed.
    Error,
}

impl RequestResult {
    /// Every variant, for iterating the metric's label values.
    pub const ALL: [RequestResult; 4] = [
        RequestResult::Ok,
        RequestResult::Denied,
        RequestResult::Timeout,
        RequestResult::Error,
    ];

    /// The label this result carries.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            RequestResult::Ok => "ok",
            RequestResult::Denied => "denied",
            RequestResult::Timeout => "timeout",
            RequestResult::Error => "error",
        }
    }

    const fn index(self) -> usize {
        match self {
            RequestResult::Ok => 0,
            RequestResult::Denied => 1,
            RequestResult::Timeout => 2,
            RequestResult::Error => 3,
        }
    }
}

/// One key's four outcome counters.
#[derive(Debug)]
struct KeyRow {
    key: String,
    by_result: [AtomicU64; 4],
}

impl KeyRow {
    fn new(key: String) -> KeyRow {
        KeyRow {
            key,
            by_result: core::array::from_fn(|_| AtomicU64::new(0)),
        }
    }

    fn add(&self, result: RequestResult) {
        if let Some(c) = self.by_result.get(result.index()) {
            c.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Every counter brief §7 lists, shareable and lock-free.
#[derive(Debug)]
pub struct Metrics {
    /// `[accepted, rejected]`.
    connections: [AtomicU64; 2],
    /// One per [`Decision::ALL`], in that order.
    auth: [AtomicU64; Decision::ALL.len()],
    /// The configured keys, sorted, plus [`OTHER_KEY`] in `other`.
    keys: Vec<KeyRow>,
    other: KeyRow,
    /// One per [`BUCKETS`] entry, **not** cumulative, plus one for
    /// `+Inf`; the exposition is where they are summed.
    hist: [AtomicU64; BUCKETS.len() + 1],
    hist_sum_micros: AtomicU64,
    /// One per [`Reject::ALL`], in that order.
    frames_rejected: [AtomicU64; Reject::ALL.len()],
    telemetry_dropped: AtomicU64,
    rate_limited: AtomicU64,
    sessions_open: AtomicU64,
}

impl Default for Metrics {
    /// No configured keys: every request is counted under
    /// [`OTHER_KEY`].
    fn default() -> Self {
        Metrics::new(Vec::new())
    }
}

impl Metrics {
    /// Counters for a deployment that serves `keys`
    /// ([`crate::policy::KeyAllow::keys`]).
    ///
    /// Sorted and deduplicated, so the exposition is byte-for-byte
    /// stable between scrapes and two scrapes can be diffed. More than
    /// [`crate::policy::MAX_ALLOW`] of them is a configuration mistake
    /// the allowlist would already have refused; the surplus is folded
    /// into [`OTHER_KEY`] rather than published, because the one thing
    /// this endpoint must not do is grow a time series per request.
    #[must_use]
    pub fn new(keys: impl IntoIterator<Item = String>) -> Metrics {
        let mut names: Vec<String> = keys.into_iter().collect();
        names.sort_unstable();
        names.dedup();
        names.truncate(crate::policy::MAX_ALLOW);
        Metrics {
            connections: core::array::from_fn(|_| AtomicU64::new(0)),
            auth: core::array::from_fn(|_| AtomicU64::new(0)),
            keys: names.into_iter().map(KeyRow::new).collect(),
            other: KeyRow::new(OTHER_KEY.to_owned()),
            hist: core::array::from_fn(|_| AtomicU64::new(0)),
            hist_sum_micros: AtomicU64::new(0),
            frames_rejected: core::array::from_fn(|_| AtomicU64::new(0)),
            telemetry_dropped: AtomicU64::new(0),
            rate_limited: AtomicU64::new(0),
            sessions_open: AtomicU64::new(0),
        }
    }

    /// One connection, accepted or refused before the upgrade.
    pub fn connection(&self, accepted: bool) {
        let i = usize::from(!accepted);
        if let Some(c) = self.connections.get(i) {
            c.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// One bearer check's [`Decision`].
    pub fn auth(&self, decision: Decision) {
        let i = Decision::ALL.iter().position(|d| *d == decision);
        if let Some(c) = i.and_then(|i| self.auth.get(i)) {
            c.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// One forwarded (or refused) request on `key`.
    pub fn request(&self, key: &str, result: RequestResult) {
        self.keys
            .iter()
            .find(|row| row.key == key)
            .unwrap_or(&self.other)
            .add(result);
    }

    /// One mesh round trip's duration.
    ///
    /// Longer than the last bucket lands in `+Inf`, which is the honest
    /// place for it: a round trip past 5 s is a timeout wearing a
    /// latency's clothes.
    pub fn observe(&self, took: Duration) {
        let micros = u64::try_from(took.as_micros()).unwrap_or(u64::MAX);
        let i = BUCKETS
            .iter()
            .position(|(upper, _)| micros <= *upper)
            .unwrap_or(BUCKETS.len());
        if let Some(c) = self.hist.get(i) {
            c.fetch_add(1, Ordering::Relaxed);
        }
        // Microseconds, so `_sum` is exact to the microsecond rather
        // than to a float's last bits. It wraps after 2^64 us, which is
        // half a million years of round trips.
        self.hist_sum_micros.fetch_add(micros, Ordering::Relaxed);
    }

    /// One frame run dropped ([`Reject`]).
    pub fn frame_rejected(&self, reason: Reject) {
        let i = Reject::ALL.iter().position(|r| *r == reason);
        if let Some(c) = i.and_then(|i| self.frames_rejected.get(i)) {
            c.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// One publication dropped because the outbound queue was full.
    /// This is the backpressure counter: when it moves, telemetry was
    /// lost on purpose rather than buffered without bound (brief §3).
    pub fn telemetry_dropped(&self) {
        self.telemetry_dropped.fetch_add(1, Ordering::Relaxed);
    }

    /// One connection closed for exceeding its request rate.
    pub fn rate_limited(&self) {
        self.rate_limited.fetch_add(1, Ordering::Relaxed);
    }

    /// A session opened.
    pub fn session_opened(&self) {
        self.sessions_open.fetch_add(1, Ordering::Relaxed);
    }

    /// A session closed. Saturating: a gauge that wraps to
    /// 18 quintillion open sessions is worse than one that sticks at
    /// zero, and either way the bug is a missing `session_opened`.
    /// A compare-exchange loop rather than `fetch_update`, which newer
    /// toolchains deprecate in favour of a `try_update` this crate's
    /// `rust-version` does not have. The loop is what either of them
    /// compiles to and it is valid on both.
    pub fn session_closed(&self) {
        let mut seen = self.sessions_open.load(Ordering::Relaxed);
        while seen > 0 {
            match self.sessions_open.compare_exchange_weak(
                seen,
                seen - 1,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return,
                Err(now) => seen = now,
            }
        }
    }

    /// Sessions open now.
    #[must_use]
    pub fn sessions_open(&self) -> u64 {
        self.sessions_open.load(Ordering::Relaxed)
    }
}

fn get(c: Option<&AtomicU64>) -> u64 {
    c.map_or(0, |c| c.load(Ordering::Relaxed))
}

/// The Prometheus text exposition: `# HELP`, `# TYPE`, then the samples
/// of each family, in a fixed order so two scrapes can be diffed.
///
/// Deliberately plain ASCII, no escapes needed: every help string here
/// is one line of prose with no backslash, quote or newline in it, and
/// every label value comes from a closed set
/// (module docs) — so the format's escaping rules never come into play.
impl fmt::Display for Metrics {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            f,
            "# HELP wsgw_connections_total WebSocket connections, by whether the bearer check accepted them."
        )?;
        writeln!(f, "# TYPE wsgw_connections_total counter")?;
        for (i, result) in ["accepted", "rejected"].into_iter().enumerate() {
            let n = get(self.connections.get(i));
            writeln!(f, "wsgw_connections_total{{result=\"{result}\"}} {n}")?;
        }

        writeln!(
            f,
            "# HELP wsgw_auth_decisions_total Bearer checks, by decision (the brief's section 4)."
        )?;
        writeln!(f, "# TYPE wsgw_auth_decisions_total counter")?;
        for (i, decision) in Decision::ALL.into_iter().enumerate() {
            let n = get(self.auth.get(i));
            writeln!(
                f,
                "wsgw_auth_decisions_total{{decision=\"{}\"}} {n}",
                decision.as_str()
            )?;
        }

        writeln!(
            f,
            "# HELP wsgw_requests_total Requests forwarded to a node, by key and outcome."
        )?;
        writeln!(f, "# TYPE wsgw_requests_total counter")?;
        for row in self.keys.iter().chain(core::iter::once(&self.other)) {
            for result in RequestResult::ALL {
                let n = get(row.by_result.get(result.index()));
                writeln!(
                    f,
                    "wsgw_requests_total{{key=\"{}\",result=\"{}\"}} {n}",
                    row.key,
                    result.as_str()
                )?;
            }
        }

        writeln!(
            f,
            "# HELP wsgw_request_seconds The mesh round trip for one request, gateway to node and back."
        )?;
        writeln!(f, "# TYPE wsgw_request_seconds histogram")?;
        // Cumulative, as the format requires: each bucket is "how many
        // were at most this".
        let mut total = 0u64;
        for (i, (_, le)) in BUCKETS.into_iter().enumerate() {
            total = total.saturating_add(get(self.hist.get(i)));
            writeln!(f, "wsgw_request_seconds_bucket{{le=\"{le}\"}} {total}")?;
        }
        total = total.saturating_add(get(self.hist.get(BUCKETS.len())));
        writeln!(f, "wsgw_request_seconds_bucket{{le=\"+Inf\"}} {total}")?;
        let micros = self.hist_sum_micros.load(Ordering::Relaxed);
        writeln!(
            f,
            "wsgw_request_seconds_sum {}.{:06}",
            micros / 1_000_000,
            micros % 1_000_000
        )?;
        writeln!(f, "wsgw_request_seconds_count {total}")?;

        writeln!(
            f,
            "# HELP wsgw_frames_rejected_total Frame runs dropped, by reason; the connection survives each."
        )?;
        writeln!(f, "# TYPE wsgw_frames_rejected_total counter")?;
        for (i, reason) in Reject::ALL.into_iter().enumerate() {
            let n = get(self.frames_rejected.get(i));
            writeln!(
                f,
                "wsgw_frames_rejected_total{{reason=\"{}\"}} {n}",
                reason.as_str()
            )?;
        }

        writeln!(
            f,
            "# HELP wsgw_telemetry_dropped_total Publications dropped because the outbound queue was full."
        )?;
        writeln!(f, "# TYPE wsgw_telemetry_dropped_total counter")?;
        writeln!(
            f,
            "wsgw_telemetry_dropped_total {}",
            self.telemetry_dropped.load(Ordering::Relaxed)
        )?;

        writeln!(
            f,
            "# HELP wsgw_rate_limited_total Connections closed for exceeding the request rate."
        )?;
        writeln!(f, "# TYPE wsgw_rate_limited_total counter")?;
        writeln!(
            f,
            "wsgw_rate_limited_total {}",
            self.rate_limited.load(Ordering::Relaxed)
        )?;

        writeln!(f, "# HELP wsgw_sessions_open Sessions open now.")?;
        writeln!(f, "# TYPE wsgw_sessions_open gauge")?;
        writeln!(f, "wsgw_sessions_open {}", self.sessions_open())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The exposition of an empty [`Metrics`] with no configured keys,
    /// in full. Every other test reads one line out of a scrape; this is
    /// the shape all of them are lines of.
    const EMPTY: &str = "\
# HELP wsgw_connections_total WebSocket connections, by whether the bearer check accepted them.
# TYPE wsgw_connections_total counter
wsgw_connections_total{result=\"accepted\"} 0
wsgw_connections_total{result=\"rejected\"} 0
# HELP wsgw_auth_decisions_total Bearer checks, by decision (the brief's section 4).
# TYPE wsgw_auth_decisions_total counter
wsgw_auth_decisions_total{decision=\"ok\"} 0
wsgw_auth_decisions_total{decision=\"no-token\"} 0
wsgw_auth_decisions_total{decision=\"idp-unreachable\"} 0
wsgw_auth_decisions_total{decision=\"inactive\"} 0
wsgw_auth_decisions_total{decision=\"wrong-issuer\"} 0
wsgw_auth_decisions_total{decision=\"wrong-client\"} 0
wsgw_auth_decisions_total{decision=\"wrong-audience\"} 0
wsgw_auth_decisions_total{decision=\"email-unverified\"} 0
wsgw_auth_decisions_total{decision=\"not-an-operator\"} 0
# HELP wsgw_requests_total Requests forwarded to a node, by key and outcome.
# TYPE wsgw_requests_total counter
wsgw_requests_total{key=\"<other>\",result=\"ok\"} 0
wsgw_requests_total{key=\"<other>\",result=\"denied\"} 0
wsgw_requests_total{key=\"<other>\",result=\"timeout\"} 0
wsgw_requests_total{key=\"<other>\",result=\"error\"} 0
# HELP wsgw_request_seconds The mesh round trip for one request, gateway to node and back.
# TYPE wsgw_request_seconds histogram
wsgw_request_seconds_bucket{le=\"0.0005\"} 0
wsgw_request_seconds_bucket{le=\"0.001\"} 0
wsgw_request_seconds_bucket{le=\"0.002\"} 0
wsgw_request_seconds_bucket{le=\"0.005\"} 0
wsgw_request_seconds_bucket{le=\"0.01\"} 0
wsgw_request_seconds_bucket{le=\"0.025\"} 0
wsgw_request_seconds_bucket{le=\"0.05\"} 0
wsgw_request_seconds_bucket{le=\"0.1\"} 0
wsgw_request_seconds_bucket{le=\"0.25\"} 0
wsgw_request_seconds_bucket{le=\"0.5\"} 0
wsgw_request_seconds_bucket{le=\"1.0\"} 0
wsgw_request_seconds_bucket{le=\"5.0\"} 0
wsgw_request_seconds_bucket{le=\"+Inf\"} 0
wsgw_request_seconds_sum 0.000000
wsgw_request_seconds_count 0
# HELP wsgw_frames_rejected_total Frame runs dropped, by reason; the connection survives each.
# TYPE wsgw_frames_rejected_total counter
wsgw_frames_rejected_total{reason=\"too-long\"} 0
wsgw_frames_rejected_total{reason=\"undecodable\"} 0
wsgw_frames_rejected_total{reason=\"not-a-request\"} 0
# HELP wsgw_telemetry_dropped_total Publications dropped because the outbound queue was full.
# TYPE wsgw_telemetry_dropped_total counter
wsgw_telemetry_dropped_total 0
# HELP wsgw_rate_limited_total Connections closed for exceeding the request rate.
# TYPE wsgw_rate_limited_total counter
wsgw_rate_limited_total 0
# HELP wsgw_sessions_open Sessions open now.
# TYPE wsgw_sessions_open gauge
wsgw_sessions_open 0
";

    /// The value of the one sample line that starts with `prefix`.
    fn sample(text: &str, prefix: &str) -> u64 {
        let line = text
            .lines()
            .find(|l| l.starts_with(prefix))
            .unwrap_or_else(|| panic!("no sample {prefix:?} in\n{text}"));
        line.rsplit(' ')
            .next()
            .and_then(|v| v.parse().ok())
            .unwrap_or_else(|| panic!("{line:?} does not end in a number"))
    }

    /// Checks the exposition really is the format it claims to be, and
    /// returns the families it declared: `# HELP` then `# TYPE` then at
    /// least one sample, every sample's name declared, every name
    /// declared once, no duplicate series, every value a number.
    fn families(text: &str) -> Vec<(String, String)> {
        let mut declared: Vec<(String, String)> = Vec::new();
        let mut helped: Vec<String> = Vec::new();
        let mut sampled: Vec<String> = Vec::new();
        let mut series: Vec<String> = Vec::new();
        assert!(text.ends_with('\n'), "the exposition ends in a newline");
        for line in text.lines() {
            assert!(!line.is_empty(), "no blank lines");
            if let Some(rest) = line.strip_prefix("# HELP ") {
                let (name, help) = rest.split_once(' ').expect("HELP has text");
                assert!(!helped.contains(&name.to_owned()), "{name} helped twice");
                assert!(help.ends_with('.'), "{name}: help is a sentence");
                helped.push(name.to_owned());
            } else if let Some(rest) = line.strip_prefix("# TYPE ") {
                let (name, kind) = rest.split_once(' ').expect("TYPE has a kind");
                assert_eq!(
                    helped.last().map(String::as_str),
                    Some(name),
                    "{name}: HELP comes first"
                );
                assert!(
                    ["counter", "gauge", "histogram"].contains(&kind),
                    "{name}: {kind}?"
                );
                if kind == "counter" {
                    assert!(name.ends_with("_total"), "{name} is a counter");
                }
                declared.push((name.to_owned(), kind.to_owned()));
            } else {
                assert!(!line.starts_with('#'), "{line:?}");
                let (series_name, value) = line.rsplit_once(' ').expect("a sample has a value");
                assert!(
                    value.parse::<f64>().is_ok(),
                    "{line:?} does not end in a number"
                );
                assert!(!series.contains(&series_name.to_owned()), "{line:?} twice");
                series.push(series_name.to_owned());
                let name = series_name
                    .split_once('{')
                    .map_or(series_name, |(n, _)| n)
                    .to_owned();
                let family = declared
                    .last()
                    .map(|(n, _)| n.clone())
                    .expect("a sample after a TYPE");
                // A histogram's samples are the family name with the
                // three suffixes the format defines.
                let ok = name == family
                    || [
                        format!("{family}_bucket"),
                        format!("{family}_sum"),
                        format!("{family}_count"),
                    ]
                    .contains(&name);
                assert!(ok, "{name} was not declared ({family} was)");
                sampled.push(family);
            }
        }
        for (name, _) in &declared {
            assert!(sampled.contains(name), "{name} has no samples");
        }
        declared
    }

    #[test]
    fn an_empty_metrics_still_emits_valid_output() {
        let m = Metrics::default();
        assert_eq!(m.to_string(), EMPTY);
        assert_eq!(
            families(&m.to_string())
                .into_iter()
                .collect::<Vec<(String, String)>>(),
            [
                ("wsgw_connections_total", "counter"),
                ("wsgw_auth_decisions_total", "counter"),
                ("wsgw_requests_total", "counter"),
                ("wsgw_request_seconds", "histogram"),
                ("wsgw_frames_rejected_total", "counter"),
                ("wsgw_telemetry_dropped_total", "counter"),
                ("wsgw_rate_limited_total", "counter"),
                ("wsgw_sessions_open", "gauge"),
            ]
            .map(|(n, k)| (n.to_owned(), k.to_owned()))
        );
        // Exactly the nine families brief §7 lists (the eight above:
        // `wsgw_sessions_open` is the gauge and the histogram is one
        // family with three suffixes).
        assert_eq!(m.to_string().matches("# TYPE").count(), 8);
    }

    #[test]
    fn a_known_state_emits_exactly_the_lines_it_should() {
        let m = Metrics::new(["sys/info".to_owned()]);
        m.connection(true);
        m.connection(true);
        m.connection(false);
        m.auth(Decision::Ok);
        m.auth(Decision::NotAnOperator);
        m.auth(Decision::NotAnOperator);
        m.request("sys/info", RequestResult::Ok);
        m.request("sys/trust/claim", RequestResult::Denied);
        m.frame_rejected(Reject::TooLong);
        m.telemetry_dropped();
        m.telemetry_dropped();
        m.rate_limited();
        m.session_opened();
        m.session_opened();
        m.session_closed();
        m.observe(Duration::from_millis(1));

        let text = m.to_string();
        families(&text);
        for (prefix, want) in [
            ("wsgw_connections_total{result=\"accepted\"} ", 2),
            ("wsgw_connections_total{result=\"rejected\"} ", 1),
            ("wsgw_auth_decisions_total{decision=\"ok\"} ", 1),
            (
                "wsgw_auth_decisions_total{decision=\"not-an-operator\"} ",
                2,
            ),
            ("wsgw_auth_decisions_total{decision=\"inactive\"} ", 0),
            ("wsgw_requests_total{key=\"sys/info\",result=\"ok\"} ", 1),
            (
                "wsgw_requests_total{key=\"sys/info\",result=\"denied\"} ",
                0,
            ),
            ("wsgw_requests_total{key=\"<other>\",result=\"denied\"} ", 1),
            ("wsgw_frames_rejected_total{reason=\"too-long\"} ", 1),
            ("wsgw_frames_rejected_total{reason=\"undecodable\"} ", 0),
            ("wsgw_telemetry_dropped_total ", 2),
            ("wsgw_rate_limited_total ", 1),
            ("wsgw_sessions_open ", 1),
            ("wsgw_request_seconds_count ", 1),
        ] {
            assert_eq!(sample(&text, prefix), want, "{prefix}");
        }
        assert_eq!(m.sessions_open(), 1);
        // A key the gateway was not configured with gets no label value
        // of its own: that is how a metrics endpoint stays bounded.
        assert!(!text.contains("sys/trust/claim"), "{text}");
    }

    #[test]
    fn a_labelled_counter_emits_one_line_per_label_value() {
        let keys = ["sys/info".to_owned(), "sys/loader/chunk".to_owned()];
        let m = Metrics::new(keys.clone());
        let text = m.to_string();
        // Nine decisions, three frame reasons, two connection results,
        // and four results for each of two keys plus the catch-all.
        assert_eq!(text.matches("wsgw_auth_decisions_total{").count(), 9);
        assert_eq!(Decision::ALL.len(), 9);
        assert_eq!(text.matches("wsgw_frames_rejected_total{").count(), 3);
        assert_eq!(text.matches("wsgw_connections_total{").count(), 2);
        assert_eq!(text.matches("wsgw_requests_total{").count(), 12);
        for key in &keys {
            for result in RequestResult::ALL {
                let prefix = format!(
                    "wsgw_requests_total{{key=\"{key}\",result=\"{}\"}} ",
                    result.as_str()
                );
                assert_eq!(sample(&text, &prefix), 0, "{prefix}");
            }
        }
        // Sorted and deduplicated, so a scrape is byte-for-byte stable.
        let shuffled = Metrics::new([
            "sys/loader/chunk".to_owned(),
            "sys/info".to_owned(),
            "sys/info".to_owned(),
        ]);
        assert_eq!(shuffled.to_string(), text);
        // And bounded: more keys than the allowlist can hold are folded
        // into the catch-all rather than published.
        let many = Metrics::new((0..crate::policy::MAX_ALLOW + 5).map(|i| format!("app/k{i:02}")));
        assert_eq!(
            many.to_string().matches("wsgw_requests_total{").count(),
            4 * (crate::policy::MAX_ALLOW + 1)
        );
    }

    #[test]
    fn the_histogram_is_consistent_after_recording_known_values() {
        let m = Metrics::default();
        // One in each of the two buckets around 1 ms, one at the 10 ms
        // edge, one 100 ms round trip, and one timeout past the last.
        let took = [
            Duration::from_micros(400),
            Duration::from_micros(1_500),
            Duration::from_millis(10),
            Duration::from_millis(100),
            Duration::from_secs(9),
        ];
        for d in took {
            m.observe(d);
        }
        let text = m.to_string();
        families(&text);
        // Cumulative, monotonic, and each boundary exactly where the
        // bucket says: `le` is "at most this".
        for (prefix, want) in [
            ("wsgw_request_seconds_bucket{le=\"0.0005\"} ", 1),
            ("wsgw_request_seconds_bucket{le=\"0.001\"} ", 1),
            ("wsgw_request_seconds_bucket{le=\"0.002\"} ", 2),
            ("wsgw_request_seconds_bucket{le=\"0.005\"} ", 2),
            ("wsgw_request_seconds_bucket{le=\"0.01\"} ", 3),
            ("wsgw_request_seconds_bucket{le=\"0.025\"} ", 3),
            ("wsgw_request_seconds_bucket{le=\"0.05\"} ", 3),
            ("wsgw_request_seconds_bucket{le=\"0.1\"} ", 4),
            ("wsgw_request_seconds_bucket{le=\"0.25\"} ", 4),
            ("wsgw_request_seconds_bucket{le=\"0.5\"} ", 4),
            ("wsgw_request_seconds_bucket{le=\"1.0\"} ", 4),
            ("wsgw_request_seconds_bucket{le=\"5.0\"} ", 4),
            ("wsgw_request_seconds_bucket{le=\"+Inf\"} ", 5),
            ("wsgw_request_seconds_count ", 5),
        ] {
            assert_eq!(sample(&text, prefix), want, "{prefix}");
        }
        // The sum is the sum, to the microsecond: 0.0004 + 0.0015 + 0.01
        // + 0.1 + 9 s.
        assert!(
            text.contains("wsgw_request_seconds_sum 9.111900\n"),
            "{text}"
        );
        // The count is the +Inf bucket, which is what makes a histogram
        // readable at all.
        assert_eq!(
            sample(&text, "wsgw_request_seconds_count "),
            sample(&text, "wsgw_request_seconds_bucket{le=\"+Inf\"} ")
        );
        // A boundary lands in its own bucket, not the next one.
        let edge = Metrics::default();
        edge.observe(Duration::from_micros(500));
        edge.observe(Duration::from_micros(501));
        let text = edge.to_string();
        assert_eq!(
            sample(&text, "wsgw_request_seconds_bucket{le=\"0.0005\"} "),
            1
        );
        assert_eq!(
            sample(&text, "wsgw_request_seconds_bucket{le=\"0.001\"} "),
            2
        );
        assert!(
            text.contains("wsgw_request_seconds_sum 0.001001\n"),
            "{text}"
        );
        // And a sub-microsecond round trip is still one observation.
        let fast = Metrics::default();
        fast.observe(Duration::from_nanos(900));
        let text = fast.to_string();
        assert_eq!(sample(&text, "wsgw_request_seconds_count "), 1);
        assert!(
            text.contains("wsgw_request_seconds_sum 0.000000\n"),
            "{text}"
        );
        // The buckets are the documented ones, in order, and bound the
        // two round trips the brief cares about.
        assert_eq!(BUCKETS.len(), 12);
        assert!(BUCKETS.windows(2).all(|w| w[0].0 < w[1].0), "ascending");
        assert!(BUCKETS.iter().any(|(_, le)| *le == "0.001"), "1 ms");
        assert!(BUCKETS.iter().any(|(_, le)| *le == "0.1"), "100 ms");
        assert!(BUCKETS.iter().any(|(_, le)| *le == "0.01"), "the 10 ms Ts");
    }

    #[test]
    fn the_session_gauge_goes_down_as_well_as_up_and_never_wraps() {
        let m = Metrics::default();
        m.session_closed();
        assert_eq!(m.sessions_open(), 0, "saturating, not 2^64 - 1");
        for _ in 0..3 {
            m.session_opened();
        }
        assert_eq!(m.sessions_open(), 3);
        m.session_closed();
        m.session_closed();
        assert_eq!(m.sessions_open(), 1);
        assert_eq!(sample(&m.to_string(), "wsgw_sessions_open "), 1);
    }
}
