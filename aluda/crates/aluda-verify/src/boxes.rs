//! Proof by intervals: a box whose bounds rule the facts out holds no
//! answer. A box that is not decided is cut in two, and each half is
//! narrowed by the facts first. The bounds are about the arithmetic that
//! runs ([`aluda_math::interval`]), so what this proves holds of the
//! payload, rounding included.

use aluda_math::dag::{Dag, Id};
use aluda_math::interval::{Range, Region, bounds, narrow};

use crate::question::{Question, Space};

/// Boxes looked at per question.
const BUDGET: usize = 1500;

/// Whether no point of the space satisfies the facts. `false` says only
/// that this method could not show it.
#[must_use]
pub fn refute(q: &Question<'_>) -> bool {
    let need = q.cone();
    let leaves = q.leaves();
    let mut work = vec![q.space.region.clone()];
    for _ in 0..BUDGET {
        let Some(mut region) = work.pop() else {
            return true;
        };
        if !narrow(q.dag, &need, &mut region, q.facts) {
            continue;
        }
        let Some((a, b)) = cut(q.space, &region, &leaves) else {
            return false;
        };
        work.extend([a, b]);
    }
    work.is_empty()
}

/// The narrowest box around the answers that one pass finds; `None` when
/// there are none.
#[must_use]
pub fn hull(q: &Question<'_>) -> Option<Region> {
    let mut region = q.space.region.clone();
    narrow(q.dag, &q.cone(), &mut region, q.facts).then_some(region)
}

fn slot(region: &mut Region, mut at: usize) -> Option<&mut Range> {
    for table in [&mut region.inputs, &mut region.states, &mut region.params] {
        if at < table.len() {
            return table.get_mut(at);
        }
        at -= table.len();
    }
    None
}

/// Cuts the relatively widest leaf; `None` when every leaf is a point.
fn cut(space: &Space, region: &Region, leaves: &[usize]) -> Option<(Region, Region)> {
    let view = Space {
        region: region.clone(),
        booleans: Vec::new(),
    };
    let width = |r: Range| {
        let least = if r.lo <= 0.0 && r.hi >= 0.0 {
            0.0
        } else {
            r.lo.abs().min(r.hi.abs())
        };
        (r.hi * 0.5 - r.lo * 0.5) / (1.0 + least)
    };
    let (at, range) = leaves
        .iter()
        .map(|&at| (at, view.range(at)))
        .filter(|(_, r)| r.lo < r.hi)
        .max_by(|a, b| width(a.1).total_cmp(&width(b.1)))?;
    let (low, high) = halves(range, space.booleans[at]);
    let (mut a, mut b) = (region.clone(), region.clone());
    *slot(&mut a, at)? = low;
    *slot(&mut b, at)? = high;
    Some((a, b))
}

fn halves(r: Range, boolean: bool) -> (Range, Range) {
    if boolean {
        return (Range::point(0.0), Range::point(1.0));
    }
    let middle = if r.lo < 0.0 && r.hi > 0.0 {
        0.0
    } else if r.lo.abs().max(r.hi.abs()) > 100.0 * r.lo.abs().min(r.hi.abs()).max(1e-300) {
        // By magnitude when the ends are far apart.
        let size = r.lo.abs().max(1e-300).sqrt() * r.hi.abs().max(1e-300).sqrt();
        size.copysign(r.lo + r.hi)
    } else {
        r.lo * 0.5 + r.hi * 0.5
    };
    // Both halves must be smaller than the whole.
    let middle = middle.clamp(r.lo, r.hi.next_down());
    (Range::new(r.lo, middle), Range::new(middle.next_up(), r.hi))
}

/// Sizes a growing range is widened to, so that the search for the
/// reachable states ends.
const LADDER: [f64; 8] = [1.0, 10.0, 100.0, 1e3, 1e4, 1e6, 1e9, 1e12];

/// The states a component can reach: a box that holds the start values and
/// is not left by any step whose conditions (`ok`) hold.
///
/// `space` bounds the inputs and parameters; `starts` and `nexts` are the
/// states' start and next values as numbers.
#[must_use]
pub fn reachable(dag: &Dag, space: &Space, starts: &[Id], nexts: &[Id], ok: &[Id]) -> Vec<Range> {
    let value = |space: &Space, ids: &[Id]| -> Vec<Range> {
        let at = bounds(dag, &dag.cone(ids), &space.region);
        ids.iter()
            .map(|&i| ordinary(at[i as usize].range()))
            .collect()
    };
    let first = value(space, starts);
    let mut space = space.clone();
    space.region.states.clone_from(&first);
    // One step from the box, joined with the start.
    let step = |space: &Space| -> Vec<Range> {
        let mut roots = nexts.to_vec();
        roots.extend(ok);
        let question = Question {
            dag,
            space,
            facts: ok,
        };
        let Some(region) = hull(&question) else {
            return first.clone();
        };
        let at = bounds(dag, &dag.cone(&roots), &region);
        nexts
            .iter()
            .zip(&first)
            .map(|(&i, f)| ordinary(at[i as usize].range()).join(*f))
            .collect()
    };
    for round in 0..40 {
        let next = step(&space);
        let old = space.region.states.clone();
        let grown: Vec<Range> = old
            .iter()
            .zip(&next)
            .map(|(a, b)| widen(*a, a.join(*b), round))
            .collect();
        if grown == old {
            break;
        }
        space.region.states = grown;
    }
    let closed = |space: &Space, next: &[Range]| {
        let held = |(n, s): (&Range, &Range)| s.lo <= n.lo && n.hi <= s.hi;
        next.iter().zip(&space.region.states).all(held)
    };
    let settled = step(&space);
    if !closed(&space, &settled) {
        return vec![Range::FINITE; nexts.len()];
    }
    // One more step usually gives back what the widening gave away.
    let loose = core::mem::replace(&mut space.region.states, settled);
    if closed(&space, &step(&space)) {
        space.region.states
    } else {
        loose
    }
}

/// A state is always an ordinary number: a step that would make it
/// anything else is not taken.
fn ordinary(r: Range) -> Range {
    Range::new(
        r.lo.clamp(f64::MIN, f64::MAX),
        r.hi.clamp(f64::MIN, f64::MAX),
    )
}

fn widen(old: Range, new: Range, round: usize) -> Range {
    if round < 3 {
        return new;
    }
    let up = |v: f64| LADDER.iter().copied().find(|&l| l >= v).unwrap_or(f64::MAX);
    Range::new(
        if new.lo < old.lo {
            -up(-new.lo)
        } else {
            old.lo
        },
        if new.hi > old.hi { up(new.hi) } else { old.hi },
    )
}
