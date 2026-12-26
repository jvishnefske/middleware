//! Min/mean/p95/max of a measured series, in one implementation.
//!
//! # Why a timing summary lives in the simulation kernel
//!
//! It does not belong to the kernel by subject. It lives here because this
//! is the only crate every harness that measures a transport can link:
//! `aluda-hil` computes HIL-04 latency, lateness and period summaries over
//! a wall clock, and `aluda-app` computes a browser-side round-trip
//! summary over `performance.now()`. `aluda-app` cannot depend on
//! `aluda-hil` — that crate pulls `std::process`, tokio and rustls, none of
//! which exist in a page, and the app also builds for
//! `wasm32-unknown-unknown` — so the choice was one type here or two
//! implementations of the same percentile rule.
//!
//! Two implementations would be worse than a misplaced module: a p95 taken
//! by a different rule is not comparable with a C5 or C6 p95, and the whole
//! point of reporting a browser figure is to hold it against those. The
//! type was moved out of `aluda_hil::plant`, which re-exports it so every
//! existing path still resolves.
//!
//! Nothing here reads a clock: [`Summary::of`] is a pure function of the
//! samples it is handed, which is what makes it testable without a rig.
//! Accumulation order is fixed (the samples are sorted with
//! [`f64::total_cmp`] and summed in that order), as everything in this
//! crate is.

/// Min/mean/p95/max of a series (milliseconds).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Summary {
    /// Smallest sample.
    pub min_ms: f64,
    /// Arithmetic mean.
    pub mean_ms: f64,
    /// 95th percentile (nearest-rank on the sorted series).
    pub p95_ms: f64,
    /// Largest sample.
    pub max_ms: f64,
    /// Number of samples.
    pub n: usize,
}

impl Summary {
    /// Summarises `samples`; an empty series is [`Summary::default`]
    /// (every figure zero, `n = 0`), so a harness that measured nothing
    /// reports nothing rather than a fabricated figure.
    ///
    /// The p95 is **nearest-rank**: index `((n - 1) * 95).div_ceil(100)`
    /// into the ascending series. Public (it was private when this type
    /// lived in `aluda_hil::plant`) because the browser's live monitor
    /// reports a comparable figure and must not take the percentile by its
    /// own rule — see the module docs.
    #[must_use]
    pub fn of(samples: &[f64]) -> Summary {
        let n = samples.len();
        if n == 0 {
            return Summary::default();
        }
        let mut sorted = samples.to_vec();
        sorted.sort_by(f64::total_cmp);
        let at = |i: usize| sorted.get(i).copied().unwrap_or(0.0);
        let mean = sorted.iter().sum::<f64>() / n as f64;
        let p95_idx = ((n - 1) * 95).div_ceil(100);
        Summary {
            min_ms: at(0),
            mean_ms: mean,
            p95_ms: at(p95_idx),
            max_ms: at(n - 1),
            n,
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    /// The rule itself, index by index, on a series whose value equals its
    /// rank — so the assertion reads as the index the rule selects.
    ///
    /// `((n - 1) * 95).div_ceil(100)` is the figure `aluda-hil` has
    /// reported since M5 and the figure the browser now reports. It is
    /// pinned here because a p95 taken by a different rule is not
    /// comparable with the C5/C6 numbers in `docs/fleet-rung.md` §4.
    #[test]
    fn the_p95_is_nearest_rank_on_the_sorted_series() {
        for (n, want_idx) in [
            (1usize, 0usize),
            (2, 1),
            (20, 19),
            (21, 19),
            (40, 38),
            (100, 95),
            (101, 95),
            (400, 380),
            (1000, 950),
        ] {
            let samples: Vec<f64> = (0..n).map(|i| i as f64).collect();
            let s = Summary::of(&samples);
            assert_eq!(
                s.p95_ms, want_idx as f64,
                "n = {n}: p95 must be sample {want_idx}"
            );
            assert_eq!(((n - 1) * 95).div_ceil(100), want_idx, "n = {n}");
        }
    }

    #[test]
    fn an_empty_series_summarises_to_nothing_not_to_zero_latency() {
        let s = Summary::of(&[]);
        assert_eq!(s.n, 0);
        assert_eq!(s, Summary::default());
    }

    #[test]
    fn min_mean_and_max_are_the_sorted_ends_and_the_exact_mean() {
        // Unsorted on purpose: `of` sorts, and the mean is taken in sorted
        // order so the sum is reproducible whatever order it arrived in.
        let s = Summary::of(&[3.0, 1.0, 2.0, 4.0]);
        assert_eq!(s.min_ms, 1.0);
        assert_eq!(s.max_ms, 4.0);
        assert_eq!(s.mean_ms, 2.5);
        assert_eq!(s.n, 4);
        assert_eq!(s.p95_ms, 4.0, "((4-1)*95)/100 rounds up to index 3");
        // Bit equality, not a tolerance: the same samples in a different
        // arrival order must produce the same bits.
        let shuffled = Summary::of(&[4.0, 2.0, 1.0, 3.0]);
        assert_eq!(shuffled.mean_ms.to_bits(), s.mean_ms.to_bits());
    }

    #[test]
    fn a_single_sample_is_every_figure() {
        let s = Summary::of(&[1.014]);
        assert_eq!(s.min_ms, 1.014);
        assert_eq!(s.mean_ms, 1.014);
        assert_eq!(s.p95_ms, 1.014);
        assert_eq!(s.max_ms, 1.014);
        assert_eq!(s.n, 1);
    }
}
