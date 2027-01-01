//! Bounds on every value of a graph over a box of inputs.
//!
//! The bounds are about the `f64` arithmetic that runs, not about the real
//! numbers it approximates. IEEE 754 rounding is monotone: if `a <= b`
//! then the rounded `a + c` is at most the rounded `b + c`. So the same
//! operation on the end points, rounded the ordinary way, bounds every
//! result in between, with no widening to lose precision to. That holds
//! for `+ - * /`, `sqrt`, `floor`, `min`, `max`, `abs` and negation.
//!
//! `sin`, `cos`, `tanh`, `atan2`, `exp` and `ln` are programs of many such
//! operations. Their bounds rest on their measured accuracy, widened by
//! [`KERNEL_ERROR`], which is more than eight times the largest error the
//! tests find. That is the one thing here that is measured and not proved.

use wire_core::real::{fmax, fmin};

use crate::block::MAX_ANGLE;
use crate::dag::{Dag, Id, Node};

/// Relative (and, for bounded functions, absolute) slack given to the
/// computed `sin`, `cos`, `tanh`, `atan2`, `exp` and `ln`.
pub const KERNEL_ERROR: f64 = 1e-14;

/// Whether a condition holds over a whole box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tri {
    /// For every point.
    True,
    /// For no point.
    False,
    /// Not decided.
    Unknown,
}

impl Tri {
    fn of(yes: bool, no: bool) -> Self {
        match (yes, no) {
            (true, _) => Self::True,
            (_, true) => Self::False,
            _ => Self::Unknown,
        }
    }

    fn not(self) -> Self {
        match self {
            Self::True => Self::False,
            Self::False => Self::True,
            Self::Unknown => Self::Unknown,
        }
    }

    fn and(self, other: Self) -> Self {
        match (self, other) {
            (Self::False, _) | (_, Self::False) => Self::False,
            (Self::True, Self::True) => Self::True,
            _ => Self::Unknown,
        }
    }
}

/// A range of values, ends included, and whether NaN is possible too.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Range {
    pub lo: f64,
    pub hi: f64,
    pub nan: bool,
}

impl Range {
    /// Every ordinary number.
    pub const FINITE: Self = Self::new(f64::MIN, f64::MAX);
    /// Everything an operation can give.
    pub const ANY: Self = Self {
        lo: f64::NEG_INFINITY,
        hi: f64::INFINITY,
        nan: true,
    };

    /// `lo` to `hi`, without NaN.
    #[must_use]
    pub const fn new(lo: f64, hi: f64) -> Self {
        Self { lo, hi, nan: false }
    }

    /// One value.
    #[must_use]
    pub const fn point(v: f64) -> Self {
        if v.is_nan() {
            Self::ANY
        } else {
            Self::new(v, v)
        }
    }

    /// Whether `v` is in the range.
    #[must_use]
    pub fn contains(&self, v: f64) -> bool {
        if v.is_nan() {
            self.nan
        } else {
            self.lo <= v && v <= self.hi
        }
    }

    /// Whether every value is an ordinary number.
    #[must_use]
    pub fn is_finite(&self) -> bool {
        !self.nan && self.lo.is_finite() && self.hi.is_finite()
    }

    /// The largest magnitude in the range.
    #[must_use]
    pub fn magnitude(&self) -> f64 {
        self.lo.abs().max(self.hi.abs())
    }

    /// The smallest range holding both.
    #[must_use]
    pub fn join(self, other: Self) -> Self {
        Self {
            lo: self.lo.min(other.lo),
            hi: self.hi.max(other.hi),
            nan: self.nan || other.nan,
        }
    }

    /// From corner results: a NaN among them (`inf - inf`, `0 * inf`)
    /// means nothing is known but that NaN is possible.
    fn corners(values: &[f64], nan: bool) -> Self {
        if values.iter().any(|v| v.is_nan()) {
            return Self::ANY;
        }
        let lo = values.iter().copied().fold(f64::INFINITY, f64::min);
        let hi = values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        Self { lo, hi, nan }
    }

    fn widened(self, relative: f64, absolute: f64, lo: f64, hi: f64) -> Self {
        let pad = |v: f64| v.abs() * relative + absolute;
        Self {
            lo: (self.lo - pad(self.lo)).max(lo),
            hi: (self.hi + pad(self.hi)).min(hi),
            nan: self.nan,
        }
    }
}

/// What is known of a node over a box.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Bound {
    Real(Range),
    Cond(Tri),
}

impl Bound {
    /// The range of a number; everything for a condition.
    #[must_use]
    pub fn range(self) -> Range {
        match self {
            Self::Real(r) => r,
            Self::Cond(_) => Range::ANY,
        }
    }

    /// The truth of a condition; undecided for a number.
    #[must_use]
    pub fn truth(self) -> Tri {
        match self {
            Self::Cond(t) => t,
            Self::Real(_) => Tri::Unknown,
        }
    }
}

/// A box: the range of every input, state and parameter.
#[derive(Debug, Clone, PartialEq)]
pub struct Region {
    pub inputs: Vec<Range>,
    pub states: Vec<Range>,
    pub params: Vec<Range>,
}

impl Region {
    /// The range of a leaf node, `None` for any other node.
    #[must_use]
    pub fn leaf(&self, node: Node) -> Option<Range> {
        let (table, k) = match node {
            Node::Input(k) => (&self.inputs, k),
            Node::State(k) => (&self.states, k),
            Node::Param(k) => (&self.params, k),
            _ => return None,
        };
        Some(table.get(k as usize).copied().unwrap_or(Range::ANY))
    }

    fn leaf_mut(&mut self, node: Node) -> Option<&mut Range> {
        let (table, k) = match node {
            Node::Input(k) => (&mut self.inputs, k),
            Node::State(k) => (&mut self.states, k),
            Node::Param(k) => (&mut self.params, k),
            _ => return None,
        };
        table.get_mut(k as usize)
    }
}

/// Bounds for every node `need` marks; the others are left undecided.
#[must_use]
pub fn bounds(dag: &Dag, need: &[bool], region: &Region) -> Vec<Bound> {
    let mut out: Vec<Bound> = Vec::with_capacity(need.len());
    for (node, &needed) in dag.nodes().iter().zip(need) {
        let b = if needed {
            bound(*node, &out, region)
        } else {
            Bound::Real(Range::ANY)
        };
        out.push(b);
    }
    out
}

fn bound(node: Node, at: &[Bound], region: &Region) -> Bound {
    let r = |id: Id| at[id as usize].range();
    let t = |id: Id| at[id as usize].truth();
    if let Some(leaf) = region.leaf(node) {
        return Bound::Real(leaf);
    }
    Bound::Real(match node {
        Node::Truth(b) => return Bound::Cond(Tri::of(b, !b)),
        Node::Lt(a, b) => return Bound::Cond(less(r(a), r(b), a == b)),
        Node::Le(a, b) => return Bound::Cond(at_most(r(a), r(b), a == b)),
        Node::Eq(a, b) => return Bound::Cond(equal(r(a), r(b), a == b)),
        Node::And(a, b) => return Bound::Cond(t(a).and(t(b))),
        Node::Or(a, b) => return Bound::Cond(t(a).not().and(t(b).not()).not()),
        Node::Not(a) => return Bound::Cond(t(a).not()),
        Node::Ite(c, a, b) => return choose(t(c), at[a as usize], at[b as usize]),
        Node::Num(v) => Range::point(v),
        Node::Add(a, b) => add(r(a), r(b)),
        Node::Sub(a, b) if a == b => same_minus_same(r(a)),
        Node::Sub(a, b) => add(r(a), negated(r(b))),
        Node::Mul(a, b) if a == b => square(r(a)),
        Node::Mul(a, b) => product(r(a), r(b)),
        Node::Div(a, b) => quotient(r(a), r(b)),
        Node::Min(a, b) => {
            let (x, y) = (r(a), r(b));
            pair(x, y, fmin)
        }
        Node::Max(a, b) => {
            let (x, y) = (r(a), r(b));
            pair(x, y, fmax)
        }
        Node::Neg(a) => negated(r(a)),
        Node::Abs(a) => magnitude(r(a)),
        Node::Sqrt(a) => root(r(a)),
        Node::Floor(a) => Range {
            lo: r(a).lo.floor(),
            hi: r(a).hi.floor(),
            nan: r(a).nan,
        },
        Node::Sin(a) => wave(r(a), 0.0),
        Node::Cos(a) => wave(r(a), 1.0),
        Node::Tanh(a) => rising(r(a), libm_free_tanh, -1.0, 1.0),
        Node::Atan2(y, x) => angle(r(y), r(x)),
        Node::Exp(a) => rising(r(a), f64::exp, 0.0, f64::INFINITY),
        Node::Ln(a) => logarithm(r(a)),
        Node::Input(_) | Node::State(_) | Node::Param(_) => Range::ANY,
    })
}

fn libm_free_tanh(x: f64) -> f64 {
    wire_core::real::tanh(x)
}

fn less(a: Range, b: Range, same: bool) -> Tri {
    // NaN makes every comparison false, so it can spoil a `True` only.
    Tri::of(
        !same && a.hi < b.lo && !a.nan && !b.nan,
        same || a.lo >= b.hi,
    )
}

fn at_most(a: Range, b: Range, same: bool) -> Tri {
    let sound = !a.nan && !b.nan;
    Tri::of(sound && (same || a.hi <= b.lo), !same && a.lo > b.hi)
}

fn equal(a: Range, b: Range, same: bool) -> Tri {
    let sound = !a.nan && !b.nan;
    let point = a.lo == a.hi && b.lo == b.hi && a.lo == b.lo;
    Tri::of(
        sound && (same || point),
        !same && (a.hi < b.lo || b.hi < a.lo),
    )
}

fn choose(c: Tri, a: Bound, b: Bound) -> Bound {
    match (c, a, b) {
        (Tri::True, a, _) => a,
        (Tri::False, _, b) => b,
        (_, Bound::Real(a), Bound::Real(b)) => Bound::Real(a.join(b)),
        (_, Bound::Cond(a), Bound::Cond(b)) if a == b => Bound::Cond(a),
        _ => Bound::Cond(Tri::Unknown),
    }
}

fn add(a: Range, b: Range) -> Range {
    // Only opposite infinities give NaN.
    let clash = (a.lo == f64::NEG_INFINITY && b.hi == f64::INFINITY)
        || (a.hi == f64::INFINITY && b.lo == f64::NEG_INFINITY);
    if clash {
        return Range::ANY;
    }
    Range {
        lo: a.lo + b.lo,
        hi: a.hi + b.hi,
        nan: a.nan || b.nan,
    }
}

/// `x - x`: zero for an ordinary number, NaN for anything else.
fn same_minus_same(a: Range) -> Range {
    Range {
        lo: 0.0,
        hi: 0.0,
        nan: !a.is_finite(),
    }
}

fn negated(a: Range) -> Range {
    Range {
        lo: -a.hi,
        hi: -a.lo,
        nan: a.nan,
    }
}

fn magnitude(a: Range) -> Range {
    let (x, y) = (a.lo.abs(), a.hi.abs());
    Range {
        lo: if a.lo <= 0.0 && a.hi >= 0.0 {
            0.0
        } else {
            x.min(y)
        },
        hi: x.max(y),
        nan: a.nan,
    }
}

fn square(a: Range) -> Range {
    let m = magnitude(a);
    Range {
        lo: m.lo * m.lo,
        hi: m.hi * m.hi,
        nan: a.nan,
    }
}

fn product(a: Range, b: Range) -> Range {
    let zero_times_infinity = (a.contains(0.0) && b.magnitude() == f64::INFINITY)
        || (b.contains(0.0) && a.magnitude() == f64::INFINITY);
    if zero_times_infinity {
        return Range::ANY;
    }
    Range::corners(
        &[a.lo * b.lo, a.lo * b.hi, a.hi * b.lo, a.hi * b.hi],
        a.nan || b.nan,
    )
}

fn quotient(a: Range, b: Range) -> Range {
    if b.contains(0.0) {
        return Range::ANY;
    }
    Range::corners(
        &[a.lo / b.lo, a.lo / b.hi, a.hi / b.lo, a.hi / b.hi],
        a.nan || b.nan,
    )
}

fn pair(a: Range, b: Range, f: fn(f64, f64) -> f64) -> Range {
    Range {
        lo: f(a.lo, b.lo),
        hi: f(a.hi, b.hi),
        nan: a.nan || b.nan,
    }
}

fn root(a: Range) -> Range {
    Range {
        lo: a.lo.max(0.0).sqrt(),
        hi: a.hi.max(0.0).sqrt(),
        nan: a.nan || a.lo < 0.0,
    }
}

fn rising(a: Range, f: fn(f64) -> f64, lo: f64, hi: f64) -> Range {
    Range {
        lo: f(a.lo),
        hi: f(a.hi),
        nan: a.nan,
    }
    .widened(KERNEL_ERROR, f64::MIN_POSITIVE, lo, hi)
}

fn logarithm(a: Range) -> Range {
    if a.lo < 0.0 {
        return Range::ANY;
    }
    let ends = Range {
        lo: a.lo.ln(),
        hi: a.hi.ln(),
        nan: a.nan,
    };
    ends.widened(KERNEL_ERROR, KERNEL_ERROR, f64::NEG_INFINITY, f64::INFINITY)
}

/// `sin(x + shift * pi/2)`. Within [`MAX_ANGLE`] the computed sine never
/// leaves -1..1 (its two kernels are at most 1 by construction, see the
/// module's tests); beyond it nothing is claimed.
fn wave(a: Range, shift: f64) -> Range {
    use core::f64::consts::{FRAC_PI_2, TAU};
    if a.nan || a.magnitude() > MAX_ANGLE {
        return Range::ANY;
    }
    // Where the peaks (at 1/4 turn) and troughs (at 3/4) are, in turns,
    // with slack for the rounding of this very computation.
    let slack = 1e-9;
    let from = (a.lo + shift * FRAC_PI_2) / TAU - slack;
    let to = (a.hi + shift * FRAC_PI_2) / TAU + slack;
    let reaches = |turn: f64| (to - turn).floor() >= (from - turn).ceil();
    let ends = Range::corners(
        &[
            (a.lo + shift * FRAC_PI_2).sin(),
            (a.hi + shift * FRAC_PI_2).sin(),
        ],
        false,
    )
    // The shift is applied after the angle is reduced there and before it
    // here, so the two may differ by the rounding of an angle this large.
    .widened(
        KERNEL_ERROR,
        KERNEL_ERROR + a.magnitude() * 4.0 * f64::EPSILON,
        -1.0,
        1.0,
    );
    Range::new(
        if reaches(0.75) { -1.0 } else { ends.lo },
        if reaches(0.25) { 1.0 } else { ends.hi },
    )
}

fn angle(y: Range, x: Range) -> Range {
    use core::f64::consts::PI;
    let nan = y.nan || x.nan;
    // Across the cut (y changes sign where x is not positive) every angle
    // is possible. Elsewhere the angle is monotone along every edge.
    if y.lo <= 0.0 && y.hi >= 0.0 && x.lo <= 0.0 {
        return Range {
            lo: -PI,
            hi: PI,
            nan,
        };
    }
    Range::corners(
        &[
            y.lo.atan2(x.lo),
            y.lo.atan2(x.hi),
            y.hi.atan2(x.lo),
            y.hi.atan2(x.hi),
        ],
        nan,
    )
    .widened(KERNEL_ERROR, f64::MIN_POSITIVE, -PI, PI)
}

// ------------------------------------------------------------ narrowing

/// Shrinks `region` to the points where every condition of `facts` holds,
/// as far as simple reasoning goes. `false` when no point is left.
///
/// Never removes a point where the facts hold: what it cannot use, it
/// leaves alone.
#[must_use]
pub fn narrow(dag: &Dag, need: &[bool], region: &mut Region, facts: &[Id]) -> bool {
    for _ in 0..4 {
        let before = region.clone();
        let at = bounds(dag, need, region);
        for &f in facts {
            if at[f as usize].truth() == Tri::False {
                return false;
            }
            if !(Narrowing {
                dag,
                at: &at,
                region,
            })
            .assume(f, true)
            {
                return false;
            }
        }
        if *region == before {
            break;
        }
    }
    true
}

struct Narrowing<'a> {
    dag: &'a Dag,
    at: &'a [Bound],
    region: &'a mut Region,
}

impl Narrowing<'_> {
    fn assume(&mut self, id: Id, holds: bool) -> bool {
        // Worklists instead of recursion: a long `and` chain is ordinary.
        let mut work = vec![(id, holds)];
        while let Some((id, holds)) = work.pop() {
            let possible = match (self.dag.node(id), holds) {
                (Node::And(a, b), true) => {
                    work.extend([(a, true), (b, true)]);
                    true
                }
                (Node::Or(a, b), false) => {
                    work.extend([(a, false), (b, false)]);
                    true
                }
                (Node::Not(a), h) => {
                    work.push((a, !h));
                    true
                }
                (Node::Lt(a, b), true) => self.order(a, b, true),
                (Node::Le(a, b), true) => self.order(a, b, false),
                (Node::Lt(a, b), false) if self.ordinary(a, b) => self.order(b, a, false),
                (Node::Le(a, b), false) if self.ordinary(a, b) => self.order(b, a, true),
                (Node::Eq(a, b), true) if a != b => {
                    self.order(a, b, false) && self.order(b, a, false)
                }
                _ => true,
            };
            if !possible {
                return false;
            }
        }
        true
    }

    /// A refuted comparison says something only when NaN is ruled out.
    fn ordinary(&self, a: Id, b: Id) -> bool {
        !self.range(a).nan && !self.range(b).nan
    }

    fn range(&self, id: Id) -> Range {
        self.at[id as usize].range()
    }

    /// Uses `a <= b` (or `a < b`), both known not to be NaN.
    fn order(&mut self, a: Id, b: Id, strict: bool) -> bool {
        let (mut hi, mut lo) = (self.range(b).hi, self.range(a).lo);
        if strict {
            hi = hi.next_down();
            lo = lo.next_up();
        }
        self.within(a, f64::NEG_INFINITY, hi) && self.within(b, lo, f64::INFINITY)
    }

    /// Uses `lo <= id <= hi`, pushing it down to inputs, states and
    /// parameters through the operations that can be undone.
    fn within(&mut self, id: Id, lo: f64, hi: f64) -> bool {
        let mut work = vec![(id, lo, hi)];
        while let Some((id, lo, hi)) = work.pop() {
            let now = self.range(id);
            let (lo, hi) = (lo.max(now.lo), hi.min(now.hi));
            if lo > hi {
                return false;
            }
            let node = self.dag.node(id);
            if let Some(r) = self.region.leaf_mut(node) {
                *r = Range::new(r.lo.max(lo), r.hi.min(hi));
                if r.lo > r.hi {
                    return false;
                }
                continue;
            }
            match node {
                Node::Neg(a) => work.push((a, -hi, -lo)),
                Node::Abs(a) => work.push((a, -hi, hi)),
                Node::Min(a, b) => {
                    work.extend([(a, lo, f64::INFINITY), (b, lo, f64::INFINITY)]);
                }
                Node::Max(a, b) => {
                    work.extend([(a, f64::NEG_INFINITY, hi), (b, f64::NEG_INFINITY, hi)]);
                }
                Node::Add(a, b) => {
                    let (x, y) = (self.range(a), self.range(b));
                    work.extend(undo_sum(a, y, lo, hi));
                    work.extend(undo_sum(b, x, lo, hi));
                }
                Node::Sub(a, b) if a != b => {
                    let (x, y) = (self.range(a), self.range(b));
                    work.extend(undo_sum(a, negated(y), lo, hi));
                    // a - b is a + (-b): bounds on -b, turned round.
                    work.extend(undo_sum(b, x, lo, hi).map(|(id, l, h)| (id, -h, -l)));
                }
                _ => {}
            }
        }
        true
    }
}

/// From `lo <= round(x + other) <= hi`: the range of `x`, each end
/// widened by more than the rounding of the sum and of this subtraction
/// together. An end that is infinite says nothing and stays so.
fn undo_sum(x: Id, other: Range, lo: f64, hi: f64) -> Option<(Id, f64, f64)> {
    if other.nan {
        return None;
    }
    let slack = |a: f64, b: f64| (a.abs() + b.abs()) * 8.0 * f64::EPSILON + f64::MIN_POSITIVE;
    let down = lo - other.hi - slack(lo, other.hi);
    let up = hi - other.lo + slack(hi, other.lo);
    Some((
        x,
        if down.is_nan() {
            f64::NEG_INFINITY
        } else {
            down
        },
        if up.is_nan() { f64::INFINITY } else { up },
    ))
}
