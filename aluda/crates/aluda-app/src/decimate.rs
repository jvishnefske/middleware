//! Display-side min-max trace decimation.
//!
//! The simulator records full-rate traces (15,001 samples per signal for
//! the 15 s reference scenarios). Feeding those to `egui_plot` raw every
//! frame is wasted work once the trace is denser than the plot's pixels,
//! so the Scope pane decimates **at the plot boundary only**: per SIM-09,
//! metrics and digests are always computed upstream from the full-rate
//! data, and nothing in this module ever feeds back into them.
//!
//! The scheme is classic min-max bucketing: the trace is split into
//! equal-size buckets and each bucket contributes its minimum and maximum
//! sample (in time order), so extrema — the features that matter visually —
//! survive decimation exactly.

/// Decimate `samples` (`(t, value)` pairs, `t` ascending) to at most
/// `max_points` plot points using min-max buckets.
///
/// Traces at or below the budget pass through unchanged. `max_points` is
/// clamped to at least 4 (two buckets).
pub fn min_max_decimate(samples: &[(f64, f64)], max_points: usize) -> Vec<[f64; 2]> {
    let max_points = max_points.max(4);
    if samples.len() <= max_points {
        return samples.iter().map(|&(t, v)| [t, v]).collect();
    }
    let n_buckets = max_points / 2;
    let len = samples.len();
    let mut out = Vec::with_capacity(n_buckets * 2);
    for b in 0..n_buckets {
        // Even partition by index; every bucket is non-empty since
        // len > max_points >= 2 * n_buckets.
        let start = b * len / n_buckets;
        let end = ((b + 1) * len / n_buckets).max(start + 1).min(len);
        let bucket = &samples[start..end];
        let mut i_min = 0usize;
        let mut i_max = 0usize;
        for (i, &(_, v)) in bucket.iter().enumerate() {
            if v < bucket[i_min].1 {
                i_min = i;
            }
            if v > bucket[i_max].1 {
                i_max = i;
            }
        }
        let (first, second) = if i_min <= i_max {
            (i_min, i_max)
        } else {
            (i_max, i_min)
        };
        out.push([bucket[first].0, bucket[first].1]);
        if second != first {
            out.push([bucket[second].0, bucket[second].1]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    fn ramp(n: usize) -> Vec<(f64, f64)> {
        (0..n).map(|i| (i as f64, i as f64)).collect()
    }

    #[test]
    fn short_traces_pass_through() {
        let s = ramp(10);
        let out = min_max_decimate(&s, 100);
        assert_eq!(out.len(), 10);
        assert_eq!(out[3], [3.0, 3.0]);
    }

    #[test]
    fn long_traces_respect_the_budget() {
        let s = ramp(15_001);
        let out = min_max_decimate(&s, 1000);
        assert!(out.len() <= 1000, "got {}", out.len());
        assert!(out.len() >= 500);
    }

    #[test]
    fn extrema_survive_decimation() {
        // A single sharp spike in an otherwise flat trace must survive.
        let mut s: Vec<(f64, f64)> = (0..10_000).map(|i| (i as f64, 0.0)).collect();
        s[7_777].1 = 42.0;
        let out = min_max_decimate(&s, 64);
        assert!(out.iter().any(|p| p[1] == 42.0), "spike lost by decimation");
        // Time order is preserved.
        assert!(out.windows(2).all(|w| w[0][0] <= w[1][0]));
    }
}
