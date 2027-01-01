//! A question as SMT-LIB 2 text over the real numbers.
//!
//! # What an answer means
//!
//! The formula allows everything the running arithmetic can do, and more:
//!
//! * the result of an operation is the exact result give or take the
//!   largest rounding error its bounds allow, with the sign that exact
//!   arithmetic gives it, and in the order exact arithmetic gives them;
//! * a value that may not be an ordinary number (a division by zero, an
//!   overflow) carries a condition that says when it is one, and while it
//!   is not, a comparison with it may come out either way;
//! * a sine, hyperbolic tangent, logarithm and so on is some number within
//!   bounds that hold for the function as computed.
//!
//! So `unsat` is a proof about the program that runs, and `sat` is only a
//! lead: its point is tried with the real arithmetic before anything is
//! said about it. [`Arithmetic::Exact`] drops the rounding and the
//! overflow, which makes more questions decidable and proves less.
//!
//! Names are made from numbers only. No text of the model reaches the
//! solver.

use core::fmt::Write as _;

use aluda_math::block::MAX_ANGLE;
use aluda_math::dag::{Dag, Id, Node};
use aluda_math::interval::{Bound, Range, Tri, bounds};

use crate::boxes::hull;
use crate::question::Question;

/// Which arithmetic the formula is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arithmetic {
    /// The one that runs: rounding and overflow included.
    Running,
    /// Real numbers.
    Exact,
}

/// A formula and the leaves its model speaks of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Script {
    pub text: String,
    /// The position in a point of each value asked for, in order.
    pub asked: Vec<usize>,
}

/// Slack on the functions that are computed by approximation.
const SLACK: f64 = 1e-13;

/// Most rounded results whose order is spelled out.
const MAX_ORDERED: usize = 8;

const YES: &str = "true";
const NO: &str = "false";

/// What is known of a node while the formula is written.
#[derive(Clone)]
struct Term {
    /// The value: a real or a condition.
    value: String,
    /// When the value is an ordinary number.
    ok: String,
    /// When it certainly is not.
    bad: String,
}

struct Writer<'a> {
    dag: &'a Dag,
    arithmetic: Arithmetic,
    text: String,
    terms: Vec<Option<Term>>,
    at: Vec<Bound>,
    fresh: usize,
    /// The nodes whose results are rounded.
    rounds: Vec<usize>,
}

/// Writes the question; `None` when the bounds alone rule it out.
#[must_use]
pub fn script(q: &Question<'_>, arithmetic: Arithmetic) -> Option<Script> {
    let region = hull(q)?;
    let need = q.cone();
    let mut w = Writer {
        dag: q.dag,
        arithmetic,
        text: String::from("(set-option :produce-models true)\n(set-logic QF_NRA)\n"),
        terms: vec![None; need.len()],
        at: bounds(q.dag, &need, &region),
        fresh: 0,
        rounds: Vec::new(),
    };
    let mut asked = Vec::new();
    for (i, node) in q.dag.nodes().iter().enumerate() {
        if !need[i] {
            continue;
        }
        let term = match q.space.position(*node) {
            Some(at) => {
                asked.push(at);
                w.leaf(at, w.at[i].range(), q.space.booleans[at])
            }
            None => w.node(i, *node),
        };
        w.terms[i] = Some(term);
    }
    w.waves(&need);
    w.order_of_rounding();
    for &f in q.facts {
        let value = w.term(f).value;
        w.assert(&value);
    }
    w.text.push_str("(check-sat)\n");
    if !asked.is_empty() {
        let names: Vec<String> = asked.iter().map(|at| format!("x{at}")).collect();
        let _ = writeln!(w.text, "(get-value ({}))", names.join(" "));
    }
    Some(Script {
        text: w.text,
        asked,
    })
}

impl Writer<'_> {
    fn assert(&mut self, condition: &str) {
        if condition != YES {
            let _ = writeln!(self.text, "(assert {condition})");
        }
    }

    fn declare(&mut self, name: &str, sort: &str) {
        let _ = writeln!(self.text, "(declare-const {name} {sort})");
    }

    /// A short name for a longer expression.
    fn define(&mut self, name: &str, sort: &str, value: &str) -> String {
        let _ = writeln!(self.text, "(define-fun {name} () {sort} {value})");
        name.to_owned()
    }

    /// A condition nothing is known of.
    fn either(&mut self) -> String {
        self.fresh += 1;
        let name = format!("u{}", self.fresh);
        self.declare(&name, "Bool");
        name
    }

    fn term(&self, id: Id) -> Term {
        self.terms[id as usize].clone().unwrap_or(Term {
            value: NO.to_owned(),
            ok: NO.to_owned(),
            bad: NO.to_owned(),
        })
    }

    fn within(&mut self, name: &str, r: Range) {
        for (end, bound) in [("<=", r.hi), (">=", r.lo)] {
            if bound.is_finite() {
                let line = format!("({end} {name} {})", exact(bound));
                self.assert(&line);
            }
        }
    }

    fn leaf(&mut self, at: usize, r: Range, boolean: bool) -> Term {
        let name = format!("x{at}");
        self.declare(&name, "Real");
        self.within(&name, r);
        if boolean {
            self.assert(&format!("(or (= {name} 0.0) (= {name} 1.0))"));
        }
        ordinary(name)
    }

    fn node(&mut self, i: usize, node: Node) -> Term {
        match self.at[i] {
            Bound::Cond(Tri::True) => return ordinary(YES.to_owned()),
            Bound::Cond(Tri::False) => return ordinary(NO.to_owned()),
            Bound::Real(r) if r.is_finite() && r.lo == r.hi => return ordinary(exact(r.lo)),
            _ => {}
        }
        if self.dag.is_condition(i as Id) {
            let value = self.condition(node);
            return ordinary(self.define(&format!("c{i}"), "Bool", &value));
        }
        let mut term = self.real(i, node);
        let r = self.at[i].range();
        if r.is_finite() && self.arithmetic == Arithmetic::Running {
            term.ok = YES.to_owned();
            term.bad = NO.to_owned();
            self.within(&term.value, r);
        } else {
            term.ok = self.short(format!("k{i}"), &term.ok);
            term.bad = self.short(format!("b{i}"), &term.bad);
        }
        term
    }

    fn short(&mut self, name: String, value: &str) -> String {
        if value.len() < 12 {
            value.to_owned()
        } else {
            self.define(&name, "Bool", value)
        }
    }

    fn condition(&mut self, node: Node) -> String {
        let v = |w: &Self, id: Id| w.term(id).value;
        match node {
            Node::And(a, b) => both(&v(self, a), &v(self, b)),
            Node::Or(a, b) => format!("(or {} {})", v(self, a), v(self, b)),
            Node::Not(a) => format!("(not {})", v(self, a)),
            Node::Ite(c, a, b) => choose(&v(self, c), &v(self, a), &v(self, b)),
            Node::Eq(d, z) if self.is_finite_test(d, z).is_some() => {
                let t = self.term(self.is_finite_test(d, z).unwrap_or(d));
                if t.ok == YES {
                    return t.ok;
                }
                let unsure = self.either();
                choose(&t.ok, YES, &choose(&t.bad, NO, &unsure))
            }
            Node::Lt(a, b) => self.compare("<", a, b),
            Node::Le(a, b) => self.compare("<=", a, b),
            Node::Eq(a, b) => self.compare("=", a, b),
            _ => self.either(),
        }
    }

    fn compare(&mut self, how: &str, a: Id, b: Id) -> String {
        let (a, b) = (self.term(a), self.term(b));
        let truth = format!("({how} {} {})", a.value, b.value);
        let ok = both(&a.ok, &b.ok);
        if ok == YES {
            return truth;
        }
        let unsure = self.either();
        choose(&ok, &truth, &unsure)
    }

    /// `x - x == 0` is how the graph asks whether `x` is an ordinary
    /// number ([`Dag::finite`]).
    fn is_finite_test(&self, d: Id, z: Id) -> Option<Id> {
        match (self.dag.node(d), self.dag.node(z)) {
            (Node::Sub(a, b), Node::Num(0.0)) if a == b => Some(a),
            _ => None,
        }
    }

    fn real(&mut self, i: usize, node: Node) -> Term {
        let t = |w: &Self, id: Id| w.term(id);
        let pair = |a: &Term, b: &Term| (both(&a.ok, &b.ok), any(&a.bad, &b.bad));
        match node {
            Node::Num(v) if v.is_finite() => ordinary(exact(v)),
            Node::Add(a, b) | Node::Sub(a, b) | Node::Mul(a, b) => {
                let sign = match node {
                    Node::Add(..) => "+",
                    Node::Sub(..) => "-",
                    _ => "*",
                };
                let (a, b) = (t(self, a), t(self, b));
                let (ok, bad) = pair(&a, &b);
                let result = format!("({sign} {} {})", a.value, b.value);
                self.rounded(i, &result, ok, bad, sign != "*")
            }
            Node::Div(a, b) => {
                let (a, b) = (t(self, a), t(self, b));
                let zero = format!("(= {} 0.0)", b.value);
                let ok = both(&both(&a.ok, &b.ok), &negate(&zero));
                let bad = any(&a.bad, &both(&b.ok, &zero));
                let q = format!("q{i}");
                self.declare(&q, "Real");
                self.assert(&format!("(or {zero} (= (* {q} {}) {}))", b.value, a.value));
                self.rounded(i, &q, ok, bad, false)
            }
            Node::Sqrt(a) => {
                let a = t(self, a);
                let below = format!("(< {} 0.0)", a.value);
                let q = format!("q{i}");
                self.declare(&q, "Real");
                self.assert(&format!("(>= {q} 0.0)"));
                self.assert(&format!("(or {below} (= (* {q} {q}) {}))", a.value));
                let ok = both(&a.ok, &negate(&below));
                let bad = any(&a.bad, &both(&a.ok, &below));
                self.rounded(i, &q, ok, bad, false)
            }
            Node::Neg(a) => {
                let a = t(self, a);
                self.named(i, &format!("(- {})", a.value), a.ok, a.bad)
            }
            Node::Abs(a) => {
                let a = t(self, a);
                let x = &a.value;
                self.named(i, &format!("(ite (>= {x} 0.0) {x} (- {x}))"), a.ok, a.bad)
            }
            Node::Min(a, b) | Node::Max(a, b) => {
                let how = if matches!(node, Node::Min(..)) {
                    "<="
                } else {
                    ">="
                };
                let (a, b) = (t(self, a), t(self, b));
                let (x, y) = (&a.value, &b.value);
                let value = format!("(ite ({how} {x} {y}) {x} {y})");
                // The smaller of a number and something else may be either.
                self.named(i, &value, both(&a.ok, &b.ok), NO.to_owned())
            }
            Node::Ite(c, a, b) => {
                let (c, a, b) = (t(self, c).value, t(self, a), t(self, b));
                let value = choose(&c, &a.value, &b.value);
                let (ok, bad) = (choose(&c, &a.ok, &b.ok), choose(&c, &a.bad, &b.bad));
                self.named(i, &value, ok, bad)
            }
            Node::Floor(a) => {
                let (a, v) = (t(self, a), self.unknown(i));
                self.assert(&format!("(<= {v} {})", a.value));
                self.assert(&format!("(< {} (+ {v} 1.0))", a.value));
                Term {
                    value: v,
                    ok: a.ok,
                    bad: a.bad,
                }
            }
            _ => self.function(i, node),
        }
    }

    fn unknown(&mut self, i: usize) -> String {
        let name = format!("v{i}");
        self.declare(&name, "Real");
        name
    }

    fn named(&mut self, i: usize, value: &str, ok: String, bad: String) -> Term {
        Term {
            value: self.define(&format!("v{i}"), "Real", value),
            ok,
            bad,
        }
    }

    /// The result of an operation that rounds. Rounding keeps the sign,
    /// and a sum that is not zero does not become zero.
    fn rounded(&mut self, i: usize, exact_value: &str, ok: String, bad: String, sum: bool) -> Term {
        if self.arithmetic == Arithmetic::Exact {
            return self.named(i, exact_value, ok, bad);
        }
        let e = self.define(&format!("e{i}"), "Real", exact_value);
        let v = self.unknown(i);
        let r = self.at[i].range();
        let error = if r.is_finite() {
            exact(half_ulp(r.magnitude()))
        } else {
            // No bound on the size: relative to the result itself.
            let size = format!("(ite (>= {e} 0.0) {e} (- {e}))");
            format!(
                "(+ (* {} {size}) {})",
                exact(f64::EPSILON),
                exact(half_ulp(0.0))
            )
        };
        self.rounds.push(i);
        self.assert(&format!("(<= {v} (+ {e} {error}))"));
        self.assert(&format!("(>= {v} (- {e} {error}))"));
        self.assert(&format!("(=> (>= {e} 0.0) (>= {v} 0.0))"));
        self.assert(&format!("(=> (<= {e} 0.0) (<= {v} 0.0))"));
        if sum {
            self.assert(&format!("(=> (> {e} 0.0) (> {v} 0.0))"));
            self.assert(&format!("(=> (< {e} 0.0) (< {v} 0.0))"));
        }
        let ok = if r.is_finite() {
            ok
        } else {
            let most = exact(f64::MAX);
            both(&ok, &format!("(and (<= {e} {most}) (>= {e} (- {most})))"))
        };
        Term { value: v, ok, bad }
    }

    /// The functions that are only known by bounds.
    fn function(&mut self, i: usize, node: Node) -> Term {
        let (ids, _) = node.operands();
        let x = self.term(ids[0]);
        let v = self.unknown(i);
        let s = exact(SLACK);
        let a = &x.value;
        let (mut ok, mut bad) = (x.ok.clone(), x.bad.clone());
        match node {
            Node::Sin(_) | Node::Cos(_) => {
                self.within(&v, Range::new(-1.0, 1.0));
                if matches!(node, Node::Sin(_)) {
                    self.assert(&format!("(=> (>= {a} 0.0) (<= {v} (+ {a} {s})))"));
                    self.assert(&format!("(=> (<= {a} 0.0) (>= {v} (- {a} {s})))"));
                }
                let most = exact(MAX_ANGLE);
                ok = both(&ok, &format!("(and (<= {a} {most}) (>= {a} (- {most})))"));
                bad = NO.to_owned();
            }
            Node::Tanh(_) => {
                self.within(&v, Range::new(-1.0, 1.0));
                self.assert(&format!(
                    "(=> (>= {a} 0.0) (and (>= {v} (- {s})) (<= {v} (+ {a} {s}))))"
                ));
                self.assert(&format!(
                    "(=> (<= {a} 0.0) (and (<= {v} {s}) (>= {v} (- {a} {s}))))"
                ));
                bad = NO.to_owned();
            }
            Node::Exp(_) => {
                self.assert(&format!("(>= {v} 0.0)"));
                let more = exact(1.0 + 1e-9);
                self.assert(&format!("(>= (* {v} {more}) (+ 1.0 {a}))"));
                ok = both(&ok, &format!("(<= {a} 709.0)"));
                bad = NO.to_owned();
            }
            Node::Ln(_) => {
                let above = format!("(> {a} 0.0)");
                // ln x <= x - 1, and the computed one is within 1e-9 of it.
                let near = exact(1e-9);
                self.assert(&format!("(=> {above} (<= {v} (+ (- {a} 1.0) {near})))"));
                bad = any(&bad, &both(&ok, &negate(&above)));
                ok = both(&ok, &above);
            }
            Node::Atan2(_, x) => {
                let x = self.term(x);
                let pi = core::f64::consts::PI;
                self.within(&v, Range::new(-pi, pi));
                self.assert(&format!("(=> (> {a} 0.0) (>= {v} (- {s})))"));
                self.assert(&format!("(=> (< {a} 0.0) (<= {v} {s}))"));
                ok = both(&ok, &x.ok);
                bad = NO.to_owned();
            }
            // A number that is not one (an infinite or undefined constant).
            _ => {
                ok = NO.to_owned();
                bad = YES.to_owned();
            }
        }
        Term { value: v, ok, bad }
    }

    /// Rounding keeps order: of two exact results the larger does not
    /// become the smaller one, and equal ones stay equal. Written out for
    /// every pair, so only where there are few.
    fn order_of_rounding(&mut self) {
        if self.rounds.len() > MAX_ORDERED {
            return;
        }
        let rounds = core::mem::take(&mut self.rounds);
        for (n, a) in rounds.iter().enumerate() {
            for b in &rounds[n + 1..] {
                self.assert(&format!("(=> (<= e{a} e{b}) (<= v{a} v{b}))"));
                self.assert(&format!("(=> (>= e{a} e{b}) (>= v{a} v{b}))"));
            }
        }
    }

    /// Ties the sine and the cosine of the same angle together.
    fn waves(&mut self, need: &[bool]) {
        for i in 0..need.len() {
            let Node::Sin(x) = self.dag.nodes()[i] else {
                continue;
            };
            let cos = (0..need.len()).find(|&j| need[j] && self.dag.nodes()[j] == Node::Cos(x));
            if let (true, Some(j)) = (need[i], cos) {
                let (a, b) = (self.term(i as Id), self.term(j as Id));
                let (s, c) = (&a.value, &b.value);
                let near = exact(1e-12);
                let sum = format!("(+ (* {s} {s}) (* {c} {c}))");
                let close = format!("(and (<= {sum} (+ 1.0 {near})) (>= {sum} (- 1.0 {near})))");
                self.assert(&implied(&a.ok, &close));
            }
        }
    }
}

fn ordinary(value: String) -> Term {
    Term {
        value,
        ok: YES.to_owned(),
        bad: NO.to_owned(),
    }
}

fn both(a: &str, b: &str) -> String {
    match (a, b) {
        (NO, _) | (_, NO) => NO.to_owned(),
        (YES, x) | (x, YES) => x.to_owned(),
        _ => format!("(and {a} {b})"),
    }
}

fn any(a: &str, b: &str) -> String {
    match (a, b) {
        (YES, _) | (_, YES) => YES.to_owned(),
        (NO, x) | (x, NO) => x.to_owned(),
        _ => format!("(or {a} {b})"),
    }
}

fn negate(a: &str) -> String {
    match a {
        YES => NO.to_owned(),
        NO => YES.to_owned(),
        _ => format!("(not {a})"),
    }
}

fn implied(a: &str, b: &str) -> String {
    if a == YES {
        b.to_owned()
    } else {
        format!("(=> {a} {b})")
    }
}

fn choose(c: &str, a: &str, b: &str) -> String {
    match c {
        YES => a.to_owned(),
        NO => b.to_owned(),
        _ if a == b => a.to_owned(),
        _ => format!("(ite {c} {a} {b})"),
    }
}

/// At least half the gap between neighbouring numbers of this size, as a
/// power of two, and at least 2^-200 to keep the numerals short.
fn half_ulp(size: f64) -> f64 {
    let least = f64::from_bits((1023 - 200) << 52);
    let power = f64::from_bits(size.to_bits() & (0x7ff << 52));
    (power * f64::EPSILON).max(least)
}

/// An `f64` as an SMT-LIB real, exactly.
#[must_use]
pub fn exact(v: f64) -> String {
    let bits = v.abs().to_bits();
    let (exponent, fraction) = ((bits >> 52) as i32, bits & ((1 << 52) - 1));
    let (mut mantissa, mut power) = if exponent == 0 {
        (fraction, -1074)
    } else {
        (fraction | (1 << 52), exponent - 1075)
    };
    if mantissa == 0 {
        return "0.0".to_owned();
    }
    let zeros = mantissa.trailing_zeros();
    mantissa >>= zeros;
    power += zeros as i32;
    let size = if power >= 0 {
        format!("{}.0", times_power_of_two(mantissa, power))
    } else {
        format!("(/ {mantissa}.0 {}.0)", times_power_of_two(1, -power))
    };
    if v < 0.0 { format!("(- {size})") } else { size }
}

/// `m * 2^power` in decimal.
fn times_power_of_two(m: u64, power: i32) -> String {
    const BASE: u64 = 1_000_000_000;
    let mut limbs: Vec<u64> = Vec::new();
    let mut rest = m;
    while rest > 0 {
        limbs.push(rest % BASE);
        rest /= BASE;
    }
    let mut left = power;
    while left > 0 {
        let shift = left.min(30);
        left -= shift;
        let mut carry = 0u64;
        for limb in &mut limbs {
            let value = (*limb << shift) + carry;
            *limb = value % BASE;
            carry = value / BASE;
        }
        while carry > 0 {
            limbs.push(carry % BASE);
            carry /= BASE;
        }
    }
    let mut out = String::new();
    for (i, limb) in limbs.iter().rev().enumerate() {
        let _ = if i == 0 {
            write!(out, "{limb}")
        } else {
            write!(out, "{limb:09}")
        };
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_written_exactly() {
        for (v, want) in [
            (0.0, "0.0"),
            (-0.0, "0.0"),
            (1.0, "1.0"),
            (-3.0, "(- 3.0)"),
            (0.5, "(/ 1.0 2.0)"),
            (-0.1, "(- (/ 3602879701896397.0 36028797018963968.0))"),
            (1e22, "10000000000000000000000.0"),
            (2f64.powi(100), "1267650600228229401496703205376.0"),
        ] {
            assert_eq!(exact(v), want);
        }
        assert!(exact(f64::MAX).starts_with("17976931348623157081452742373170435679807"));
        assert_eq!(exact(f64::MAX).len(), 311);
        assert!(exact(f64::from_bits(1)).starts_with("(/ 1.0 2024022533073106183524953467"));
    }

    #[test]
    fn the_rounding_allowed_is_never_less_than_half_a_gap() {
        for v in [1.0f64, 1.5, 3.999, 4.0, 1e-3, 1e200] {
            let gap = v.next_up() - v;
            assert!(half_ulp(v) >= gap / 2.0 && half_ulp(v) <= gap, "{v}");
        }
        assert!(half_ulp(0.0) > 0.0);
    }
}
