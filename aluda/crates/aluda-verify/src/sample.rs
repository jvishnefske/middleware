//! Looks for an answer by trying points: the ends and middles of ranges,
//! the constants of the equations, and seeded random draws. It proves
//! nothing; what it finds is real, because a point is tried with the
//! arithmetic that runs.

use aluda_math::dag::Node;
use aluda_math::interval::Range;

use crate::question::{Point, Question, Space};

/// Points tried per question.
const TRIES: usize = 3000;

/// A seeded generator, so a report reproduces.
#[derive(Debug, Clone)]
pub struct Draw(u64);

impl Draw {
    #[must_use]
    pub const fn new(seed: u64) -> Self {
        Self(seed)
    }

    /// From 0 up to 1.
    pub fn unit(&mut self) -> f64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }

    /// One of `n`.
    pub fn below(&mut self, n: usize) -> usize {
        ((self.unit() * n as f64) as usize).min(n.saturating_sub(1))
    }

    /// A value of a range: an end, something notable in it, or anywhere,
    /// evenly or by magnitude.
    pub fn within(&mut self, r: Range, notable: &[f64]) -> f64 {
        let clamp = |v: f64| v.clamp(r.lo, r.hi);
        match self.below(10) {
            0 => r.lo,
            1 => r.hi,
            2 | 3 if !notable.is_empty() => clamp(notable[self.below(notable.len())]),
            4 | 5 => {
                // By magnitude: a wide range is mostly large numbers.
                let most = r.magnitude().max(f64::MIN_POSITIVE).log10();
                let size = 10f64.powf(most - self.unit() * 12.0);
                clamp(if self.unit() < 0.5 { -size } else { size })
            }
            // Halves first: the width of every ordinary number overflows.
            _ => clamp(r.lo * 0.5 + (r.hi * 0.5 - r.lo * 0.5) * self.unit() + r.lo * 0.5),
        }
    }
}

/// Numbers worth trying: the constants of the graph, and what is next to
/// them.
#[must_use]
pub fn notable(nodes: &[Node]) -> Vec<f64> {
    let mut out = vec![0.0, 1.0, -1.0];
    for n in nodes {
        if let Node::Num(v) = n
            && v.is_finite()
        {
            out.extend([*v, -*v, v.next_up(), v.next_down()]);
        }
    }
    out.sort_by(f64::total_cmp);
    out.dedup();
    out
}

/// A point of the space.
pub fn point(space: &Space, draw: &mut Draw, notable: &[f64]) -> Point {
    (0..space.len())
        .map(|at| {
            if space.booleans[at] {
                f64::from(u8::from(draw.unit() < 0.5))
            } else {
                draw.within(space.range(at), notable)
            }
        })
        .collect()
}

/// A point where every fact holds, if trying finds one.
#[must_use]
pub fn search(q: &Question<'_>) -> Option<Point> {
    let replay = q.replay();
    let notable = notable(q.dag.nodes());
    let mut draw = Draw::new(1);
    (0..TRIES)
        .map(|_| point(q.space, &mut draw, &notable))
        .find(|p| replay.holds(p))
}
