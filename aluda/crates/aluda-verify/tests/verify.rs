//! What is proved is true, what is called broken breaks, and what is
//! neither says why. These tests need an SMT solver (`z3` or `cvc5` on the
//! search path, or `ALUDA_SMT_SOLVER`) and fail without one.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::time::Duration;

use aluda_ir::system::{System, build};
use aluda_math::lower::{program, run};
use aluda_model::{Model, parse};
use aluda_verify::solver::{Program, Solve};
use aluda_verify::{Example, Report, Verdict, verify};
use wire_core::real::Helpers;

const SPEED: &str = include_str!("../../../models/speed_control.toml");
const HEATER: &str = include_str!("../../../models/heater.toml");
const ROBOT: &str = include_str!("../../../models/robot_equations.toml");

fn solver() -> Program {
    solver_within(Duration::from_secs(10))
}

fn solver_within(limit: Duration) -> Program {
    Program::find(limit).expect("an SMT solver (z3 or cvc5) for these tests")
}

fn load(toml: &str) -> (Model, System) {
    let model = parse(toml).unwrap_or_else(|d| panic!("{d:#?}"));
    let (system, diags) = build(&model);
    let system = system.unwrap_or_else(|| panic!("{diags:#?}"));
    (model, system)
}

fn report(toml: &str, solver: Option<&dyn Solve>) -> Report {
    let (model, system) = load(toml);
    verify(&system, &model, solver, |_| {})
}

/// One sampled component with inputs `x` and `y` within -2 and 2.
fn component(extra: &str, equations: &str, clauses: &str) -> String {
    format!(
        "schema_version = 1\nname = \"one\"\n[[components]]\nname = \"c\"\n\
         kind = \"controller\"\nsample_ms = 10\n\
         inputs = [{{ name = \"x\", range = [-2.0, 2.0] }}, {{ name = \"y\", range = [-2.0, 2.0] }}]\n\
         outputs = [{{ name = \"out\" }}]\n{extra}\nequations = '''\n{equations}\n'''\n{clauses}\n"
    )
}

/// The verdict on the one finding whose text holds `what`.
fn verdict(toml: &str, what: &str) -> Verdict {
    let r = report(toml, Some(&solver()));
    let mut found = r.findings.iter().filter(|f| f.what.contains(what));
    let f = found
        .next()
        .unwrap_or_else(|| panic!("no finding on {what}: {r:#?}"));
    assert!(found.next().is_none(), "{what} is in two findings");
    f.verdict.clone()
}

fn ensures(equations: &str, clause: &str) -> Verdict {
    let clauses = format!("ensures = [\"{clause}\"]");
    verdict(&component("", equations, &clauses), clause)
}

fn example(v: &Verdict) -> &Example {
    match v {
        Verdict::Fails(e) | Verdict::MayFail(e) => e,
        other => panic!("not broken: {other:?}"),
    }
}

fn value(e: &Example, name: &str) -> f64 {
    e.values.iter().find(|(n, _)| n == name).expect("a value").1
}

#[test]
fn the_example_models_are_settled() {
    let solver = solver();
    for toml in [SPEED, HEATER, ROBOT] {
        let r = report(toml, Some(&solver));
        assert!(r.passed() && !r.fails(), "{:#?}", r.open());
        assert!(r.findings.len() > 3);
        let exact_only = |v: &Verdict| matches!(v, Verdict::ProvedExact { .. });
        assert!(!r.findings.iter().any(|f| exact_only(&f.verdict)));
    }
}

#[test]
fn a_relation_between_values_needs_the_solver() {
    let without = report(SPEED, None);
    let open: Vec<&str> = without.open().iter().map(|f| f.what.as_str()).collect();
    assert!(open.contains(&"abs(volts) <= vmax"), "{open:#?}");
    assert!(without.solver.is_none() && !without.fails());
    for f in without.open() {
        assert!(matches!(&f.verdict, Verdict::Unknown(why) if why.contains("no solver")));
    }
}

/// A site that can go wrong is found with values that do it; the same one
/// under a guard that rules it out is proved.
#[test]
fn undefined_results_are_found_and_guards_are_understood() {
    for (bad, good, what) in [
        (
            "1 / (x - 1)",
            "if x > 1 then 1 / (x - 1) else 0",
            "divides by zero",
        ),
        ("sqrt(x)", "if x >= 0 then sqrt(x) else 0", "square root"),
        (
            "ln(x + y)",
            "if x + y > 0 then ln(x + y) else 0",
            "logarithm",
        ),
        ("asin(x)", "asin(clamp(x, -1, 1))", "asin"),
        ("sin(x * 1e5)", "sin(x * 1e4)", "the angle"),
        (
            "clamp(x, y, 1)",
            "clamp(x, min(y, 1), 1)",
            "the lower limit",
        ),
    ] {
        let broken = verdict(&component("", &format!("out = {bad}"), ""), what);
        assert!(matches!(broken, Verdict::Fails(_)), "{bad}: {broken:?}");
        let proved = verdict(&component("", &format!("out = {good}"), ""), what);
        assert!(
            matches!(proved, Verdict::Proved { .. }),
            "{good}: {proved:?}"
        );
    }
}

#[test]
fn clauses_are_proved_or_broken() {
    for (equations, clause) in [
        ("out = x * y", "abs(out) <= 4"),
        ("out = max(x, y)", "out >= x and out >= y"),
        ("out = x * x + y * y", "out >= 2 * x * y - 0.001"),
        ("out = if x > y then x - y else y - x", "out >= 0"),
        ("out = tanh(x) * x", "out >= -0.001"),
        ("out = floor(x)", "out <= x and out > x - 1.001"),
        ("out = exp(x)", "out > 0.9 + x"),
        ("out = sqrt(x * x + 1)", "out >= 1 and out <= 2.3"),
        ("out = lerp(-1, 1, clamp(x, 0, 1))", "out >= -1"),
        ("out = sin(y) ^ 2 + cos(y) ^ 2", "abs(out - 1) < 0.001"),
    ] {
        let v = ensures(equations, clause);
        assert!(
            matches!(v, Verdict::Proved { .. }),
            "{equations}; {clause}: {v:?}"
        );
    }
    for (equations, clause) in [
        ("out = x * y", "out < 4"),
        ("out = x * x - y * y", "out > -4"),
        ("out = floor(x)", "out < x"),
        ("out = if x > y then x else y", "out > y"),
    ] {
        let v = ensures(equations, clause);
        assert!(
            matches!(v, Verdict::Fails(_)),
            "{equations}; {clause}: {v:?}"
        );
    }
}

/// True of real numbers and false of the numbers that run.
#[test]
fn rounding_is_not_overlooked() {
    for (equations, clause) in [
        ("out = (x + 1) - 1", "out == x"),
        ("out = (x + y) + 0.1", "out == x + (y + 0.1)"),
        ("out = x / 3 * 3", "out == x"),
    ] {
        let v = ensures(equations, clause);
        assert!(
            matches!(v, Verdict::Fails(_)),
            "{equations}; {clause}: {v:?}"
        );
    }
}

/// Halving is exact except for the smallest numbers there are, which the
/// formula does not know: the report says what was shown and no more. With
/// those numbers allowed, the promise is broken and they are named.
#[test]
fn a_proof_without_rounding_is_marked() {
    let halves = "out = x * 0.5 + x * 0.5";
    let toml = component(
        "",
        halves,
        "requires = [\"x >= 1\"]\nensures = [\"out == x\"]",
    );
    let v = verdict(&toml, "out == x");
    assert!(matches!(v, Verdict::ProvedExact { .. }), "{v:?}");
    let v = ensures(halves, "out == x");
    assert!(value(example(&v), "x").abs() < 1e-300, "{v:?}");
}

/// What a solver finds and trying does not: a narrow root.
#[test]
fn the_solver_finds_what_trying_misses() {
    let toml = component(
        "",
        "out = x * x * x - x / 2 - 0.2",
        "ensures = [\"abs(out) > 0.00000001\"]",
    );
    let without = report(&toml, None);
    assert!(!without.fails() && !without.passed());
    let v = verdict(&toml, "abs(out)");
    let x = value(example(&v), "x");
    assert!((x * x * x - x / 2.0 - 0.2).abs() <= 1e-8);
}

#[test]
fn an_invariant_is_proved_by_induction_and_used() {
    let counter = "state n = 0\nnext n = if x > 0 then min(n + 1, 10) else n / 2\nout = n";
    let clauses = "invariants = [\"n >= 0\", \"n <= 10\"]\nensures = [\"sqrt(out) < 4\"]";
    let r = report(&component("", counter, clauses), Some(&solver()));
    assert!(r.passed(), "{:#?}", r.open());
    let by = |what: &str| match &r.findings.iter().find(|f| f.what == what).unwrap().verdict {
        Verdict::Proved { by } => by.clone(),
        other => panic!("{other:?}"),
    };
    assert!(by("n >= 0").starts_with("induction"));
}

/// The bounds alone know `n` stays within 0 and 10; the relation between
/// two states needs the model to say it.
#[test]
fn without_the_invariant_the_answer_is_open_not_wrong() {
    let pair = "state a = 0\nnext a = clamp(a + x, -5, 5)\n\
                state b = 0\nnext b = clamp(b + x, -5, 5)\nout = a - b";
    let open = verdict(
        &component("", pair, "ensures = [\"abs(out) < 1\"]"),
        "abs(out)",
    );
    assert!(matches!(open, Verdict::MayFail(_)), "{open:?}");
    let told = "ensures = [\"abs(out) < 1\"]\ninvariants = [\"a == b\"]";
    let v = verdict(&component("", pair, told), "abs(out)");
    assert!(matches!(v, Verdict::Proved { .. }), "{v:?}");
}

#[test]
fn a_false_invariant_is_not_used_to_prove_anything() {
    let toml = component(
        "",
        "state n = 0\nnext n = n + 1\nout = n",
        "invariants = [\"n < 20\", \"n >= 0\"]\nensures = [\"out < 21\"]",
    );
    let r = report(&toml, Some(&solver()));
    let of = |what: &str| &r.findings.iter().find(|f| f.what == what).unwrap().verdict;
    assert_eq!(example(of("n < 20")).after_steps, 20);
    assert!(matches!(of("n < 20"), Verdict::Fails(_)));
    assert!(matches!(of("n >= 0"), Verdict::Proved { .. }));
    assert_eq!(example(of("out < 21")).after_steps, 21);
}

/// Three steps in a row that trying would never draw, written out as one
/// formula.
#[test]
fn a_run_that_trying_misses_is_found_step_by_step() {
    let toml = component(
        "",
        "state n = 0\nnext n = if abs(x * x * x - x / 2 - 0.2) < 0.0000001 then n + 1 else 0\nout = n",
        "ensures = [\"out < 2\"]",
    );
    let v = verdict(&toml, "out < 2");
    assert!(matches!(v, Verdict::Fails(_)), "{v:?}");
    let e = example(&v);
    assert_eq!((e.after_steps, value(e, "n")), (2, 2.0));
}

#[test]
fn every_value_of_a_tunable_parameter_is_covered() {
    let with = |range: &str| {
        let extra = format!("params = [{{ name = \"k\", value = 1.0{range} }}]");
        verdict(
            &component(&extra, "out = x * k", "ensures = [\"abs(out) <= 2\"]"),
            "abs(out)",
        )
    };
    assert!(matches!(with(""), Verdict::Proved { .. }));
    let v = with(", range = [0.0, 1.5]");
    assert!(value(example(&v), "k") > 1.0);
}

#[test]
fn contradicting_assumptions_prove_nothing() {
    let toml = component(
        "",
        "out = x",
        "requires = [\"x > y\", \"y > x\"]\nensures = [\"out > 100\"]",
    );
    let r = report(&toml, Some(&solver()));
    assert_eq!(r.findings.len(), 1, "{r:#?}");
    assert!(!r.passed());
    assert!(matches!(&r.findings[0].verdict, Verdict::Unknown(why) if why.contains("contradict")));
}

#[test]
fn what_a_component_relies_on_is_checked_where_it_comes_from() {
    let feed = |gain: &str| {
        let sender = component("", &format!("out = x * {gain}"), "");
        format!(
            "{sender}\n[[components]]\nname = \"d\"\nkind = \"controller\"\nsample_ms = 10\n\
             inputs = [{{ name = \"u\", range = [-3.0, 3.0] }}]\noutputs = [{{ name = \"v\" }}]\n\
             equations = \"v = u\"\n[[connections]]\nfrom = \"c.out\"\nto = \"d.u\"\n"
        )
    };
    let v = verdict(&feed("1.5"), "which `d.u` relies on");
    assert!(matches!(v, Verdict::Proved { .. }), "{v:?}");
    let v = verdict(&feed("1.6"), "which `d.u` relies on");
    assert!(value(example(&v), "x").abs() > 1.875);
}

#[test]
fn findings_point_at_the_model_source() {
    let toml = component("", "out = 1 / x", "ensures = [\"out > 5\"]");
    let r = report(&toml, Some(&solver()));
    let text = |what: &str| {
        let f = r.findings.iter().find(|f| f.what.contains(what)).unwrap();
        &toml[f.span.clone().expect("a span")]
    };
    assert_eq!(text("divides by zero"), "x");
    assert_eq!(text("out > 5"), "out > 5");
}

#[test]
fn a_solver_that_says_nothing_useful_changes_nothing() {
    for (program, said) in [
        ("true", "the solver said"),
        ("/nonexistent/z3", "did not start"),
    ] {
        let s = Program::new(program.as_ref(), Duration::from_secs(1));
        let toml = component(
            "",
            "out = max(x, y)",
            "ensures = [\"out >= x and out >= y\"]",
        );
        let r = report(&toml, Some(&s));
        let open = r.open();
        assert_eq!(open.len(), 1);
        assert!(
            matches!(&open[0].verdict, Verdict::Unknown(why) if why.contains(said)),
            "{open:?}"
        );
    }
}

/// A seeded generator of expressions over `x` and `y`.
struct Words(u64);

impl Words {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(11);
        (self.0 >> 33) % n
    }

    fn expression(&mut self, depth: u32) -> String {
        if depth == 0 {
            return match self.below(5) {
                0 | 1 => "x".to_owned(),
                2 | 3 => "y".to_owned(),
                _ => format!("{}", f64::from(self.below(9) as u32) * 0.3 - 1.1),
            };
        }
        let (a, b) = (self.expression(depth - 1), self.expression(depth - 1));
        match self.below(12) {
            0 | 1 => format!("({a} + {b})"),
            2 => format!("({a} - {b})"),
            3 | 4 => format!("({a} * {b})"),
            5 => format!("({a} / (1 + abs({b})))"),
            6 => format!("min({a}, {b})"),
            7 => format!("sqrt(abs({a}))"),
            8 => format!("(if {a} < {b} then {b} else {a})"),
            9 => format!("sin({a})"),
            10 => format!("tanh({a})"),
            _ => format!("floor({a} + {b})"),
        }
    }
}

/// The test that matters most: nothing proved is ever contradicted. The
/// claimed limit sits at the largest value a few draws saw, where a proof
/// is most tempting and most often wrong.
#[test]
fn nothing_that_is_proved_is_contradicted() {
    let solver = solver_within(Duration::from_millis(300));
    let mut words = Words(5);
    let (mut proved, mut broken) = (0, 0);
    for round in 0..60 {
        let text = words.expression(2 + round % 2);
        let (_, system) = load(&component("", &format!("out = {text}"), ""));
        let block = system.units[0].block.as_ref().unwrap();
        let p = program(&block.dag, 2, &[], &[block.outputs[0].raw]);
        let helpers = Helpers::new();
        let mut draw = || -2.0 + 4.0 * (words.below(1 << 20) as f64 / f64::from(1 << 20));
        let mut points: Vec<[f64; 2]> = (0..4000).map(|_| [draw(), draw()]).collect();
        points.extend([
            [-2.0, -2.0],
            [2.0, 2.0],
            [-2.0, 2.0],
            [2.0, -2.0],
            [0.0, 0.0],
        ]);
        let values: Vec<f64> = points.iter().map(|q| run(&p, q, &helpers)[0]).collect();
        let few = values[..40].iter().copied().fold(f64::MIN, f64::max);
        let all = values.iter().copied().fold(f64::MIN, f64::max);
        for limit in [few, all, all + 0.01] {
            let clause = format!("out <= {limit:?}");
            let toml = component(
                "",
                &format!("out = {text}"),
                &format!("ensures = [\"{clause}\"]"),
            );
            let r = report(&toml, Some(&solver));
            let f = r.findings.iter().find(|f| f.what == clause).unwrap();
            match &f.verdict {
                Verdict::Proved { .. } => {
                    proved += 1;
                    assert!(all <= limit, "{text}: {clause} is proved, yet {all}");
                }
                Verdict::Fails(e) => {
                    broken += 1;
                    let at = |n| e.values.iter().find(|(m, _)| m == n).map_or(0.0, |v| v.1);
                    let got = run(&p, &[at("x"), at("y")], &helpers)[0];
                    assert!(got > limit, "{text}: {clause} is called broken, yet {got}");
                }
                _ => {}
            }
        }
    }
    assert!(
        proved > 30 && broken > 30,
        "{proved} proved, {broken} broken"
    );
}
