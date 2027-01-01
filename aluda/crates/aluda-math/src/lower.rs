//! A block's graph as a [`Program`]: the one arithmetic.
//!
//! [`wire_core::real::Program`] is a straight line of IEEE 754 double
//! operations that Rust and WebAssembly define alike. The simulator
//! interprets it and the payload compiler emits it operation for
//! operation, so what was simulated is what is deployed, bit for bit.
//!
//! A program reads its inputs as *state words*: words `0..inputs` hold the
//! block's inputs, latched as messages arrive, and the words after them
//! hold the block's states.
//!
//! `exp` and `ln` have no operation of their own there, so they are
//! written out here in the operations it has ([`exp`], [`ln`]): the fdlibm
//! kernels, with the power of two built from exact doublings.

use wire_core::real::{Builder, Helpers, Op, Program, Val};

use crate::block::Block;
use crate::dag::{Dag, Id, Node};

/// The values that stand for a graph's parameters, in order.
pub type Params<'a> = &'a [f64];

/// Where a program finds the leaves of a graph.
#[derive(Clone, Copy)]
struct Leaves<'a> {
    inputs: usize,
    /// Fixed values, or the word the parameters start at.
    params: Result<Params<'a>, usize>,
}

/// Lowers `roots` of `dag`, with parameters fixed to `params` and inputs
/// in the first `inputs` state words. The program's outputs are the roots.
#[must_use]
pub fn program(dag: &Dag, inputs: usize, params: Params<'_>, roots: &[Id]) -> Program {
    let mut b = Builder::new();
    let leaves = Leaves {
        inputs,
        params: Ok(params),
    };
    let outputs = values(&mut b, dag, leaves, roots);
    b.finish(Vec::new(), Vec::new(), outputs, None)
}

/// As [`program`], with the parameters left open: they are read from the
/// state words after the inputs and the `states`, so one program covers
/// every value they may take.
#[must_use]
pub fn open_program(dag: &Dag, inputs: usize, states: usize, roots: &[Id]) -> Program {
    let mut b = Builder::new();
    let leaves = Leaves {
        inputs,
        params: Err(inputs + states),
    };
    let outputs = values(&mut b, dag, leaves, roots);
    b.finish(Vec::new(), Vec::new(), outputs, None)
}

/// A block's step: outputs in port order, and the next value of every
/// state stored in its word. For a continuous block the stored value is
/// the state's derivative.
#[must_use]
pub fn step(block: &Block, params: Params<'_>) -> Program {
    let n = block.inputs.len();
    let roots: Vec<Id> = block
        .outputs
        .iter()
        .map(|o| o.id)
        .chain(block.states.iter().map(|s| s.next))
        .collect();
    let mut b = Builder::new();
    let leaves = Leaves {
        inputs: n,
        params: Ok(params),
    };
    let mut vals = values(&mut b, &block.dag, leaves, &roots);
    let nexts = vals.split_off(block.outputs.len());
    let stores = nexts
        .into_iter()
        .enumerate()
        .map(|(k, v)| ((n + k) as u32, v))
        .collect();
    let mut init = vec![0.0; n];
    init.extend(starts(block, params));
    b.finish(init, stores, vals, None)
}

/// What every state of a block starts at.
#[must_use]
pub fn starts(block: &Block, params: Params<'_>) -> Vec<f64> {
    let roots: Vec<Id> = block.states.iter().map(|s| s.init).collect();
    let p = program(&block.dag, block.inputs.len(), params, &roots);
    run(&p, &[], &Helpers::new())
}

/// The program's outputs for the given state words.
#[must_use]
pub fn run(program: &Program, words: &[f64], helpers: &Helpers) -> Vec<f64> {
    let all = program.eval(&|_| 0, &[], words, helpers);
    program.outputs.iter().map(|&o| all[o as usize]).collect()
}

fn values(b: &mut Builder, dag: &Dag, leaves: Leaves<'_>, roots: &[Id]) -> Vec<Val> {
    let need = dag.cone(roots);
    let mut at: Vec<Val> = vec![0; dag.nodes().len()];
    for (i, node) in dag.nodes().iter().enumerate() {
        if need[i] {
            at[i] = value(b, dag, *node, &at, leaves);
        }
    }
    // Conditions may be asked for directly (a contract clause): as 1 or 0.
    roots.iter().map(|&r| at[r as usize]).collect()
}

fn value(b: &mut Builder, dag: &Dag, node: Node, at: &[Val], leaves: Leaves<'_>) -> Val {
    let v = |id: Id| at[id as usize];
    let op = match node {
        Node::Num(c) => Op::Const(c),
        Node::Truth(t) => {
            let (zero, one) = (b.num(0.0), b.num(1.0));
            if t {
                Op::Lt(zero, one)
            } else {
                Op::Lt(one, zero)
            }
        }
        Node::Input(k) => Op::State(k),
        Node::State(k) => Op::State(leaves.inputs as u32 + k),
        Node::Param(k) => match leaves.params {
            Ok(fixed) => Op::Const(fixed.get(k as usize).copied().unwrap_or(0.0)),
            Err(first) => Op::State(first as u32 + k),
        },
        Node::Add(x, y) => Op::Add(v(x), v(y)),
        Node::Sub(x, y) => Op::Sub(v(x), v(y)),
        Node::Mul(x, y) => Op::Mul(v(x), v(y)),
        Node::Div(x, y) => Op::Div(v(x), v(y)),
        Node::Min(x, y) => Op::Min(v(x), v(y)),
        Node::Max(x, y) => Op::Max(v(x), v(y)),
        Node::Neg(x) => Op::Neg(v(x)),
        Node::Abs(x) => Op::Abs(v(x)),
        Node::Sqrt(x) => Op::Sqrt(v(x)),
        Node::Floor(x) => Op::Floor(v(x)),
        Node::Sin(x) => Op::Sin(v(x), b.num(0.0)),
        Node::Cos(x) => Op::Sin(v(x), b.num(1.0)),
        Node::Tanh(x) => Op::Tanh(v(x)),
        Node::Atan2(y, x) => Op::Atan2(v(y), v(x)),
        Node::Exp(x) => return exp(b, v(x)),
        Node::Ln(x) => return ln(b, v(x)),
        Node::Lt(x, y) => Op::Lt(v(x), v(y)),
        Node::Le(x, y) => Op::Le(v(x), v(y)),
        Node::Eq(x, y) => Op::Eq(v(x), v(y)),
        Node::And(x, y) => Op::And(v(x), v(y)),
        Node::Or(x, y) => return or(b, v(x), v(y)),
        Node::Not(x) => return not(b, v(x)),
        Node::Ite(c, x, y) if dag.is_condition(x) => {
            let (c, x, y) = (v(c), v(x), v(y));
            return choose_condition(b, c, x, y);
        }
        Node::Ite(c, x, y) => Op::Select(v(c), v(x), v(y)),
    };
    b.op(op)
}

/// `1` or `0` for a condition.
fn number(b: &mut Builder, c: Val) -> Val {
    let (one, zero) = (b.num(1.0), b.num(0.0));
    b.op(Op::Select(c, one, zero))
}

fn not(b: &mut Builder, c: Val) -> Val {
    let (n, zero) = (number(b, c), b.num(0.0));
    b.op(Op::Eq(n, zero))
}

fn or(b: &mut Builder, x: Val, y: Val) -> Val {
    let (x, y) = (not(b, x), not(b, y));
    let neither = b.op(Op::And(x, y));
    not(b, neither)
}

/// A choice between two conditions, which the program cannot select
/// between directly.
fn choose_condition(b: &mut Builder, c: Val, x: Val, y: Val) -> Val {
    let (x, y) = (number(b, x), number(b, y));
    let picked = b.op(Op::Select(c, x, y));
    let half = b.num(0.5);
    b.op(Op::Lt(half, picked))
}

// fdlibm's split of ln 2 (the head has 33 bits, so `k * head` is exact for
// the `k` here) and its kernel coefficients. The digits are fdlibm's, more
// than an f64 holds.
#[allow(clippy::excessive_precision)]
const LN2_HIGH: f64 = 6.931_471_803_691_238_164_90e-1;
#[allow(clippy::excessive_precision)]
const LN2_LOW: f64 = 1.908_214_929_270_587_700_02e-10;
#[allow(clippy::excessive_precision)]
const EXP_P: [f64; 5] = [
    1.666_666_666_666_660_190_37e-1,
    -2.777_777_777_701_559_338_42e-3,
    6.613_756_321_437_934_361_17e-5,
    -1.653_390_220_546_525_153_90e-6,
    4.138_136_797_057_238_460_39e-8,
];
#[allow(clippy::excessive_precision)]
const LN_L: [f64; 7] = [
    6.666_666_666_666_735_130e-1,
    3.999_999_999_940_941_908e-1,
    2.857_142_874_366_239_149e-1,
    2.222_219_843_214_978_396e-1,
    1.818_357_216_161_805_012e-1,
    1.531_383_769_920_937_332e-1,
    1.479_819_860_511_658_591e-1,
];

fn horner(b: &mut Builder, z: Val, c: &[f64]) -> Val {
    let mut acc = b.num(0.0);
    for (i, &k) in c.iter().rev().enumerate() {
        let k = b.num(k);
        acc = if i == 0 {
            k
        } else {
            let zc = b.mul(z, acc);
            b.add(k, zc)
        };
    }
    acc
}

/// `2^m` for a whole `m` from 0 to 1023, by exact doublings.
fn power_of_two(b: &mut Builder, mut m: Val) -> Val {
    let mut p = b.num(1.0);
    for bit in (0..10).rev() {
        let size = f64::from(1u32 << bit);
        let size_v = b.num(size);
        let take = b.op(Op::Le(size_v, m));
        let less = b.sub(m, size_v);
        m = b.op(Op::Select(take, less, m));
        let factor = b.num(size.exp2());
        let more = b.mul(p, factor);
        p = b.op(Op::Select(take, more, p));
    }
    p
}

/// `e` to the `x`: infinite above 709.8, 0 below -745.2, NaN for NaN.
///
/// `x = k ln 2 + r` with `|r|` at most `ln 2 / 2`; fdlibm's kernel for
/// `e^r`; then two multiplications by `2^(k/2)`, so neither the result's
/// largest nor its smallest values overflow on the way.
pub fn exp(b: &mut Builder, x: Val) -> Val {
    let scaled = b.num(core::f64::consts::LOG2_E);
    let scaled = b.mul(x, scaled);
    let half = b.num(0.5);
    let k = b.add(scaled, half);
    let k = b.op(Op::Floor(k));
    // Outside the range the result is fixed below; keep `k` representable.
    let (least, most) = (b.num(-1080.0), b.num(1026.0));
    let k = b.op(Op::Max(k, least));
    let k = b.op(Op::Min(k, most));
    let high = b.num(LN2_HIGH);
    let high = b.mul(k, high);
    let high = b.sub(x, high);
    let low = b.num(LN2_LOW);
    let low = b.mul(k, low);
    let r = b.sub(high, low);
    let t = b.mul(r, r);
    let poly = horner(b, t, &EXP_P);
    let poly = b.mul(t, poly);
    let c = b.sub(r, poly);
    // 1 - ((low - r c / (2 - c)) - high)
    let two = b.num(2.0);
    let top = b.mul(r, c);
    let bottom = b.sub(two, c);
    let q = b.div(top, bottom);
    let q = b.sub(low, q);
    let q = b.sub(q, high);
    let one = b.num(1.0);
    let y = b.sub(one, q);
    // 2^k as 2^k1 2^k2 with k1 = floor(k / 2) and k2 = k - k1.
    let k1 = b.mul(k, half);
    let k1 = b.op(Op::Floor(k1));
    let size = b.op(Op::Abs(k1));
    let p = power_of_two(b, size);
    let recip = b.div(one, p);
    let zero = b.num(0.0);
    let below = b.op(Op::Lt(k1, zero));
    let p1 = b.op(Op::Select(below, recip, p));
    let doubled = b.add(k1, k1);
    let even = b.op(Op::Eq(doubled, k));
    let p2 = b.add(p1, p1);
    let p2 = b.op(Op::Select(even, p1, p2));
    let y = b.mul(y, p1);
    let y = b.mul(y, p2);
    let top = b.num(709.782_712_893_384);
    let over = b.op(Op::Lt(top, x));
    let infinite = b.num(f64::INFINITY);
    let y = b.op(Op::Select(over, infinite, y));
    let bottom = b.num(-745.133_219_101_941_2);
    let under = b.op(Op::Lt(x, bottom));
    b.op(Op::Select(under, zero, y))
}

/// The natural logarithm: NaN below 0, minus infinity at 0.
///
/// `x = 2^k m` with `m` within a factor `sqrt 2` of 1, found by exact
/// halvings, and fdlibm's kernel for `ln m`. An `x` below one half goes
/// through `1/x`, whose logarithm is no smaller than `ln 2`, so the one
/// rounding that adds is under a unit in the last place of the result.
pub fn ln(b: &mut Builder, x: Val) -> Val {
    let one = b.num(1.0);
    let zero = b.num(0.0);
    let half = b.num(0.5);
    // A subnormal x has no finite reciprocal: bring it up by 2^54 first.
    let tiny = b.num(f64::MIN_POSITIVE * 4.0);
    let is_tiny = b.op(Op::Lt(x, tiny));
    let lift = b.num(54f64.exp2());
    let lifted = b.mul(x, lift);
    let x1 = b.op(Op::Select(is_tiny, lifted, x));
    let small = b.op(Op::Lt(x1, half));
    let recip = b.div(one, x1);
    let mut m = b.op(Op::Select(small, recip, x1));
    let mut k = zero;
    for bit in (0..10).rev() {
        let size = f64::from(1u32 << bit);
        let limit = b.num(size.exp2());
        let take = b.op(Op::Le(limit, m));
        let down = b.num((-size).exp2());
        let less = b.mul(m, down);
        m = b.op(Op::Select(take, less, m));
        let size = b.num(size);
        let more = b.add(k, size);
        k = b.op(Op::Select(take, more, k));
    }
    // m is in [1/2, 2): move it to within sqrt 2 of 1.
    let root = b.num(core::f64::consts::SQRT_2);
    let high = b.op(Op::Lt(root, m));
    let halved = b.mul(m, half);
    let up = b.add(k, one);
    let root = b.num(core::f64::consts::FRAC_1_SQRT_2);
    let low = b.op(Op::Lt(m, root));
    let doubled = b.add(m, m);
    let down = b.sub(k, one);
    let m_low = b.op(Op::Select(low, doubled, m));
    let k_low = b.op(Op::Select(low, down, k));
    let m = b.op(Op::Select(high, halved, m_low));
    let k = b.op(Op::Select(high, up, k_low));
    // f = m - 1, s = f / (2 + f): ln(1 + f) = f - (f^2/2 - s (f^2/2 + R)).
    let f = b.sub(m, one);
    let two = b.num(2.0);
    let bottom = b.add(two, f);
    let s = b.div(f, bottom);
    let z = b.mul(s, s);
    let r = horner(b, z, &LN_L);
    let r = b.mul(z, r);
    let hfsq = b.mul(half, f);
    let hfsq = b.mul(hfsq, f);
    let inner = b.add(hfsq, r);
    let inner = b.mul(s, inner);
    let tail = b.num(LN2_LOW);
    let tail = b.mul(k, tail);
    let inner = b.add(inner, tail);
    let inner = b.sub(hfsq, inner);
    let inner = b.sub(inner, f);
    let head = b.num(LN2_HIGH);
    let head = b.mul(k, head);
    let y = b.sub(head, inner);
    let minus = b.op(Op::Neg(y));
    let y = b.op(Op::Select(small, minus, y));
    let lift_ln = b.num(54.0 * core::f64::consts::LN_2);
    let unlifted = b.sub(y, lift_ln);
    let y = b.op(Op::Select(is_tiny, unlifted, y));
    // The ends: infinity stays, 0 is minus infinity, below 0 is NaN.
    let infinite = b.num(f64::INFINITY);
    let far = b.op(Op::Eq(x, infinite));
    let y = b.op(Op::Select(far, infinite, y));
    let minus_infinite = b.num(f64::NEG_INFINITY);
    let null = b.op(Op::Eq(x, zero));
    let y = b.op(Op::Select(null, minus_infinite, y));
    let nan = b.num(f64::NAN);
    let positive = b.op(Op::Le(zero, x));
    b.op(Op::Select(positive, y, nan))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn both(f: fn(&mut Builder, Val) -> Val) -> impl Fn(f64) -> f64 {
        let mut b = Builder::new();
        let x = b.op(Op::State(0));
        let y = f(&mut b, x);
        let p = b.finish(Vec::new(), Vec::new(), vec![y], None);
        let helpers = Helpers::new();
        move |x| run(&p, &[x], &helpers)[0]
    }

    /// Relative distance, 0 for equal values (infinities included).
    fn off(got: f64, want: f64) -> f64 {
        if got.to_bits() == want.to_bits() || got == want {
            0.0
        } else if want.abs() < f64::MIN_POSITIVE {
            (got - want).abs() / f64::MIN_POSITIVE
        } else {
            ((got - want) / want).abs()
        }
    }

    #[test]
    fn exp_matches_libm_over_its_whole_range() {
        let exp = both(exp);
        let mut worst = (0.0f64, 0.0);
        for i in -7460..=7100 {
            let x = f64::from(i) * 0.1 + f64::from(i).sin() * 1e-3;
            let d = off(exp(x), libm::exp(x));
            if d > worst.0 {
                worst = (d, x);
            }
        }
        assert!(worst.0 < 1e-15, "off by {} at {}", worst.0, worst.1);
        for (x, want) in [
            (0.0, 1.0),
            (-0.0, 1.0),
            (1e-300, 1.0),
            (710.0, f64::INFINITY),
            (1e300, f64::INFINITY),
            (f64::INFINITY, f64::INFINITY),
            (-746.0, 0.0),
            (-1e300, 0.0),
            (f64::NEG_INFINITY, 0.0),
        ] {
            assert_eq!(exp(x).to_bits(), f64::to_bits(want), "exp({x})");
        }
        assert!(exp(f64::NAN).is_nan());
        assert!(exp(709.78).is_finite());
        assert!(exp(-745.0) > 0.0);
    }

    #[test]
    fn ln_matches_libm_over_its_whole_range() {
        let ln = both(ln);
        let mut worst = (0.0f64, 0.0);
        for i in -10740..10230 {
            let x = (f64::from(i) * 0.1).exp2() * (1.0 + f64::from(i % 97) * 1e-4);
            let d = off(ln(x), libm::log(x));
            if d > worst.0 {
                worst = (d, x);
            }
        }
        for i in -5000..5000 {
            let x = 1.0 + f64::from(i) * 1e-4 + 1e-9;
            let d = off(ln(x), libm::log(x));
            if d > worst.0 {
                worst = (d, x);
            }
        }
        assert!(worst.0 < 1e-15, "off by {} at {}", worst.0, worst.1);
        assert_eq!(ln(1.0), 0.0);
        assert_eq!(ln(0.0), f64::NEG_INFINITY);
        assert_eq!(ln(f64::INFINITY), f64::INFINITY);
        assert!(ln(-1.0).is_nan());
        assert!(ln(f64::NAN).is_nan());
    }
}
