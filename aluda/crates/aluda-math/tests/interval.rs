//! The bounds hold: every value computed at a point of a box is inside
//! the bounds computed for the box, and narrowing a box never drops a
//! point where the facts hold.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use aluda_math::block::{Block, PortDecl, Source, Timing, build};
use aluda_math::functions::Functions;
use aluda_math::interval::{Bound, Range, Region, Tri, bounds, narrow};
use aluda_math::lower;
use wire_core::real::Helpers;

/// A small deterministic generator: the tests replay exactly.
struct Lcg(u64);
impl Lcg {
    fn next(&mut self) -> f64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
    fn within(&mut self, r: Range) -> f64 {
        (r.lo + (r.hi - r.lo) * self.next()).clamp(r.lo, r.hi)
    }
}

fn block(equations: &str, ensures: &[&str]) -> Block {
    let port = |n: &str| PortDecl {
        name: n.to_owned(),
        ..PortDecl::default()
    };
    let ensures: Vec<String> = ensures.iter().map(|s| (*s).to_owned()).collect();
    build(&Source {
        inputs: &[port("x"), port("y")],
        outputs: &[port("out")],
        params: &[],
        timing: Timing::Sampled { dt: 0.01 },
        equations,
        requires: &[],
        ensures: &ensures,
        invariants: &[],
        functions: &Functions::default(),
    })
    .unwrap_or_else(|p| panic!("{p:#?}"))
    .0
}

fn region(x: Range, y: Range) -> Region {
    Region {
        inputs: vec![x, y],
        states: vec![],
        params: vec![],
    }
}

const EXPRESSIONS: &[&str] = &[
    "x + y",
    "x - y",
    "x * y",
    "x * x - y * y",
    "x / y",
    "1 / (x * x + 1)",
    "sqrt(x)",
    "sqrt(abs(x)) * y",
    "min(x, y) - max(x, y)",
    "clamp(x, -1, 1) / (2 + clamp(y, -1, 1))",
    "sin(x) + cos(y)",
    "sin(x + y) * cos(x - y)",
    "tan(x)",
    "tanh(x * y)",
    "atan2(y, x)",
    "atan2(x, 1)",
    "exp(x)",
    "ln(x)",
    "ln(exp(y) + 1)",
    "floor(x) + ceil(y) + round(x * y)",
    "mod(x, y)",
    "if x < y then x - y else y - x",
    "if x > 0 then 1 / x else 0",
    "table(x, -2, 1, 0, -1, 3, 4) + deadzone(y, 1)",
    "asin(x) + acos(y)",
    "pow(x, y)",
    "hypot(x, y) - abs(x)",
    "sign(x) * y",
];

fn boxes(rng: &mut Lcg) -> Vec<Region> {
    let mut out = Vec::new();
    for scale in [0.5, 3.0, 40.0, 1e4, 1e160, f64::MAX] {
        for _ in 0..12 {
            let mut side = || {
                let (a, b) = (
                    scale * rng.next() - scale * rng.next(),
                    scale * rng.next() - scale * rng.next(),
                );
                Range::new(a.min(b), a.max(b))
            };
            out.push(region(side(), side()));
        }
    }
    let p = Range::point;
    out.push(region(p(0.0), p(0.0)));
    out.push(region(p(0.0), Range::new(-1.0, 1.0)));
    out.push(region(Range::new(0.0, 1.0), p(-0.0)));
    out.push(region(Range::FINITE, Range::FINITE));
    out.push(region(Range::new(1.5, 1.6), Range::new(-0.01, 0.01)));
    out
}

#[test]
fn every_computed_value_is_inside_its_bounds() {
    let mut rng = Lcg(7);
    let helpers = Helpers::new();
    for text in EXPRESSIONS {
        let b = block(&format!("out = {text}"), &[]);
        // Every node is a root, so every node is checked.
        let roots: Vec<u32> = (0..b.dag.nodes().len() as u32).collect();
        let program = lower::program(&b.dag, 2, &[], &roots);
        let need = vec![true; roots.len()];
        for region in boxes(&mut rng) {
            let at = bounds(&b.dag, &need, &region);
            for i in 0..40 {
                let pick = |rng: &mut Lcg, r: Range| match i {
                    0 => r.lo,
                    1 => r.hi,
                    _ => rng.within(r),
                };
                let x = pick(&mut rng, region.inputs[0]);
                let y = pick(&mut rng, region.inputs[1]);
                let got = lower::run(&program, &[x, y], &helpers);
                for (id, (v, bound)) in got.iter().zip(&at).enumerate() {
                    let fits = match bound {
                        Bound::Real(r) => r.contains(*v),
                        Bound::Cond(Tri::True) => *v == 1.0,
                        Bound::Cond(Tri::False) => *v == 0.0,
                        Bound::Cond(Tri::Unknown) => *v == 0.0 || *v == 1.0,
                    };
                    assert!(
                        fits,
                        "{text} at ({x:e}, {y:e}): node {id} {:?} is {v:e}, outside {bound:?}",
                        b.dag.node(id as u32)
                    );
                }
            }
        }
    }
}

#[test]
fn bounds_are_tight_where_arithmetic_is_monotone() {
    let b = block("out = clamp(3 * x + 1, -4, 4)", &[]);
    let need = vec![true; b.dag.nodes().len()];
    let raw = b.outputs[0].raw as usize;
    let at = bounds(
        &b.dag,
        &need,
        &region(Range::new(0.0, 0.5), Range::point(0.0)),
    );
    assert_eq!(at[raw].range(), Range::new(1.0, 2.5));
    let at = bounds(
        &b.dag,
        &need,
        &region(Range::new(-9.0, 9.0), Range::point(0.0)),
    );
    assert_eq!(at[raw].range(), Range::new(-4.0, 4.0));
}

/// Sine and cosine stay within -1 and 1 exactly, which the bounds claim
/// without slack. Near the peaks is where rounding could break it.
#[test]
fn the_computed_sine_never_passes_one() {
    use core::f64::consts::FRAC_PI_2;
    let mut rng = Lcg(3);
    for k in -2000i32..2000 {
        let peak = f64::from(k) * FRAC_PI_2;
        for scale in [0.0, 1e-16, 1e-12, 1e-9, 1e-8, 1e-7, 1e-4, 0.1, 0.78] {
            let x = peak + scale * (2.0 * rng.next() - 1.0);
            let (s, c) = (wire_core::real::sin(x), wire_core::real::cos(x));
            assert!(s.abs() <= 1.0 && c.abs() <= 1.0, "at {x:e}: {s:e}, {c:e}");
        }
    }
}

const FACTS: &[&str] = &[
    "x > 0",
    "x < 2 and y >= -1",
    "abs(x) <= 1",
    "not (x < 1 or y > 3)",
    "x + y <= 1 and x - y >= 0",
    "-x < 2 and 3 >= y",
    "min(x, y) > 0.5",
    "max(x, 2 * y) <= 1",
    "x == y",
    "0.1 + x <= 0.3 and x >= 0.2",
    "x - 1e9 >= -1e9",
    "x * y > 1 and x > 0",
];

#[test]
fn narrowing_keeps_every_point_where_the_facts_hold() {
    let mut rng = Lcg(11);
    let helpers = Helpers::new();
    let mut narrowed_something = 0;
    for text in FACTS {
        let b = block("out = x + y", &[text]);
        let fact = b.ensures[0].id;
        let need = b.dag.cone(&[fact]);
        let program = lower::program(&b.dag, 2, &[], &[fact]);
        for start in boxes(&mut rng) {
            let mut small = start.clone();
            let possible = narrow(&b.dag, &need, &mut small, &[fact]);
            narrowed_something += usize::from(small != start || !possible);
            for _ in 0..40 {
                let x = rng.within(start.inputs[0]);
                // Equal and boundary points are where a wrong step shows.
                let y = if rng.next() < 0.3 && start.inputs[1].contains(x) {
                    x
                } else {
                    rng.within(start.inputs[1])
                };
                if lower::run(&program, &[x, y], &helpers)[0] != 1.0 {
                    continue;
                }
                assert!(
                    possible,
                    "{text}: ({x:e}, {y:e}) holds, but the box was dropped"
                );
                assert!(
                    small.inputs[0].contains(x) && small.inputs[1].contains(y),
                    "{text}: ({x:e}, {y:e}) was cut off: {small:?}"
                );
            }
        }
    }
    assert!(
        narrowed_something > 200,
        "narrowed only {narrowed_something} boxes"
    );
}

#[test]
fn narrowing_uses_strict_order_to_exclude_zero() {
    let b = block("out = if x > 0 then 1 / x else 0", &[]);
    let site = &b.sites[0];
    let need = b.dag.cone(&[site.path, site.goal]);
    let mut r = region(Range::new(-1.0, 1.0), Range::point(0.0));
    assert!(narrow(&b.dag, &need, &mut r, &[site.path]));
    assert!(r.inputs[0].lo > 0.0);
    assert_eq!(
        bounds(&b.dag, &need, &r)[site.goal as usize].truth(),
        Tri::True
    );
}
