//! Blocks built from text: what they compute, and what is refused.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use aluda_math::block::{
    Block, ParamDecl, Place, PortDecl, Problems, SiteKind, Source, Timing, build,
};
use aluda_math::functions::Functions;
use aluda_math::lower;
use wire_core::real::Helpers;

fn port(name: &str) -> PortDecl {
    PortDecl {
        name: name.to_owned(),
        ..PortDecl::default()
    }
}

fn unit_port(name: &str, unit: &str) -> PortDecl {
    PortDecl {
        unit: Some(unit.to_owned()),
        ..port(name)
    }
}

fn param(name: &str, value: f64) -> ParamDecl {
    ParamDecl {
        name: name.to_owned(),
        value,
        ..ParamDecl::default()
    }
}

struct Spec {
    inputs: Vec<PortDecl>,
    outputs: Vec<PortDecl>,
    params: Vec<ParamDecl>,
    timing: Timing,
    requires: Vec<String>,
    ensures: Vec<String>,
    invariants: Vec<String>,
    functions: Functions,
}

impl Spec {
    fn new(inputs: &[&str], outputs: &[&str]) -> Self {
        Self {
            inputs: inputs.iter().map(|n| port(n)).collect(),
            outputs: outputs.iter().map(|n| port(n)).collect(),
            params: Vec::new(),
            timing: Timing::Sampled { dt: 0.01 },
            requires: Vec::new(),
            ensures: Vec::new(),
            invariants: Vec::new(),
            functions: Functions::default(),
        }
    }

    fn build(&self, equations: &str) -> Result<(Block, Problems), Problems> {
        build(&Source {
            inputs: &self.inputs,
            outputs: &self.outputs,
            params: &self.params,
            timing: self.timing,
            equations,
            requires: &self.requires,
            ensures: &self.ensures,
            invariants: &self.invariants,
            functions: &self.functions,
        })
    }

    fn block(&self, equations: &str) -> Block {
        self.build(equations).unwrap_or_else(|p| panic!("{p:#?}")).0
    }

    fn codes(&self, equations: &str) -> Vec<&'static str> {
        let problems = match self.build(equations) {
            Ok((_, p)) | Err(p) => p,
        };
        problems.iter().map(|(_, p)| p.code).collect()
    }

    fn message(&self, equations: &str) -> String {
        self.build(equations).expect_err("refused")[0].1.msg.clone()
    }
}

/// Runs a block over samples of its inputs and returns every output row.
fn run(block: &Block, rows: &[&[f64]]) -> Vec<Vec<f64>> {
    let params: Vec<f64> = block.params.iter().map(|p| p.value).collect();
    let p = lower::step(block, &params);
    let helpers = Helpers::new();
    let mut words = p.init.clone();
    let mut out = Vec::new();
    for row in rows {
        words[..row.len()].copy_from_slice(row);
        let all = p.eval(&|_| 0, &[], &words, &helpers);
        out.push(p.outputs.iter().map(|&o| all[o as usize]).collect());
        let next: Vec<(usize, f64)> = p
            .stores
            .iter()
            .map(|&(w, v)| (w as usize, all[v as usize]))
            .collect();
        for (w, v) in next {
            words[w] = v;
        }
    }
    out
}

/// The value of one expression of `x` and `y`.
fn value(text: &str, x: f64, y: f64) -> f64 {
    let b = Spec::new(&["x", "y"], &["out"]).block(&format!("out = {text}"));
    run(&b, &[&[x, y]])[0][0]
}

#[test]
fn expressions_follow_mathematical_precedence() {
    for (text, want) in [
        ("1 + 2 * 3", 7.0),
        ("(1 + 2) * 3", 9.0),
        ("-2^2", -4.0),
        ("(-2)^2", 4.0),
        ("2^3^1", f64::NAN),
        ("8 / 4 / 2", 1.0),
        ("5 - 3 - 1", 1.0),
        ("- -3", 3.0),
        ("2e3 + .5", 2000.5),
        ("if 1 < 2 and not (3 < 2) then 10 else 20", 10.0),
        ("if false or 2 >= 3 then 10 else 20", 20.0),
        ("if x != x then 1 else 0", 0.0),
        ("(1 +\n 2)", 3.0),
        ("x^0 + x^1", 4.0),
        ("if x > 2\n  then 5 # comment\n\n  else 6", 5.0),
        ("1 +\n 2\n * 3", 7.0),
        ("x > 2 and\n x < 4 and not\n false", f64::NAN),
    ] {
        if want.is_nan() {
            assert!(
                Spec::new(&["x", "y"], &["out"])
                    .build(&format!("out = {text}"))
                    .is_err()
            );
        } else {
            assert_eq!(value(text, 3.0, 0.0), want, "{text}");
        }
    }
}

#[test]
fn every_built_in_function_computes_what_its_help_says() {
    let close = |text: &str, x: f64, y: f64, want: f64| {
        let got = value(text, x, y);
        assert!(
            (got - want).abs() <= 1e-14 * want.abs().max(1.0),
            "{text} = {got}, not {want}"
        );
    };
    close("abs(x)", -2.5, 0.0, 2.5);
    close("acos(x)", 0.5, 0.0, 0.5f64.acos());
    close("asin(x)", -0.5, 0.0, (-0.5f64).asin());
    close("atan(x)", 3.0, 0.0, 3.0f64.atan());
    close("atan2(x, y)", -1.0, -2.0, (-1.0f64).atan2(-2.0));
    close("ceil(x)", 1.2, 0.0, 2.0);
    close("clamp(x, -1, 1)", 5.0, 0.0, 1.0);
    close("cos(x)", 2.0, 0.0, 2.0f64.cos());
    close("deadzone(x, 0.5)", 2.0, 0.0, 1.5);
    close("deadzone(x, 0.5)", -2.0, 0.0, -1.5);
    close("deadzone(x, 0.5)", 0.4, 0.0, 0.0);
    close("exp(x)", 1.5, 0.0, 1.5f64.exp());
    close("floor(x)", -1.2, 0.0, -2.0);
    close("hypot(x, y)", 3.0, 4.0, 5.0);
    close("lerp(x, y, 0.25)", 10.0, 20.0, 12.5);
    close("ln(x)", 7.0, 0.0, 7.0f64.ln());
    close("log10(x)", 1000.0, 0.0, 3.0);
    close("max(x, y, 0)", -3.0, -4.0, 0.0);
    close("min(x, y, 0)", -3.0, -4.0, -4.0);
    close("mod(x, y)", -1.0, 3.0, 2.0);
    close("pow(x, y)", 2.0, 0.5, 2.0f64.sqrt());
    close("round(x)", 2.5, 0.0, 3.0);
    close("sign(x)", -7.0, 0.0, -1.0);
    close("sign(x)", 0.0, 0.0, 0.0);
    close("sin(x)", 2.0, 0.0, 2.0f64.sin());
    close("sqrt(x)", 2.0, 0.0, 2.0f64.sqrt());
    close("tan(x)", 1.0, 0.0, 1.0f64.tan());
    close("tanh(x)", 0.7, 0.0, 0.7f64.tanh());
    let table = "table(x, 0, 10, 1, 20, 3, 0)";
    for (x, want) in [
        (-1.0, 10.0),
        (0.0, 10.0),
        (0.5, 15.0),
        (1.0, 20.0),
        (2.0, 10.0),
        (9.0, 0.0),
    ] {
        close(table, x, 0.0, want);
    }
    // Every row of the table is covered above.
    for row in aluda_math::builtin::TABLE {
        let source = include_str!("block.rs");
        assert!(
            source.contains(&format!("\"{}(", row.name)),
            "{} is untested",
            row.name
        );
    }
}

#[test]
fn equations_may_come_in_any_order_and_functions_are_inlined() {
    let mut s = Spec::new(&["a", "b"], &["y"]);
    s.functions = Functions::new(&["wrap(a) = atan2(sin(a), cos(a))", "twice(x) = x + x"]).0;
    let b = s.block("y = twice(w)\n# the heading error\nw = wrap(d)\nd = a - b");
    let got = run(&b, &[&[3.0, -3.0]])[0][0];
    let want = 2.0 * (6.0f64.sin()).atan2(6.0f64.cos());
    assert!((got - want).abs() < 1e-14);
}

#[test]
fn a_state_remembers_and_dt_is_the_sample_time() {
    let mut s = Spec::new(&["u"], &["y"]);
    s.params = vec![param("x0", 5.0)];
    let b = s.block("state y = x0\nnext y = y + u * dt");
    let rows = run(&b, &[&[100.0], &[100.0], &[0.0], &[0.0]]);
    assert_eq!(rows, [[5.0], [6.0], [7.0], [7.0]]);
}

#[test]
fn a_boolean_state_is_a_latch() {
    let mut s = Spec::new(&["t"], &["on"]);
    s.outputs[0].boolean = true;
    let b = s.block(
        "state was = false\nnext was = on\n\
         on = if t < 19 then true else if t > 21 then false else was",
    );
    let rows = run(&b, &[&[20.0], &[18.0], &[20.0], &[22.0], &[20.0]]);
    assert_eq!(rows, [[0.0], [1.0], [1.0], [0.0], [0.0]]);
}

/// The guard: a step that cannot be trusted gives the safe values and
/// leaves the states alone.
#[test]
fn a_step_that_cannot_be_trusted_is_not_taken() {
    let mut s = Spec::new(&["u"], &["y", "n"]);
    s.inputs[0].range = Some((-10.0, 10.0));
    s.outputs[0].safe = -1.0;
    s.requires = vec!["u != 7".to_owned()];
    let b = s.block("y = 1 / u\nstate n = 0\nnext n = n + 1");
    let rows = run(
        &b,
        &[
            &[2.0],
            &[11.0],
            &[f64::NAN],
            &[f64::INFINITY],
            &[7.0],
            &[0.0],
            &[4.0],
            &[4.0],
        ],
    );
    let y: Vec<f64> = rows.iter().map(|r| r[0]).collect();
    assert_eq!(y, [0.5, -1.0, -1.0, -1.0, -1.0, -1.0, 0.25, 0.25]);
    // Only the trusted steps were counted; the output is the count before.
    assert_eq!(rows[6][1], 1.0);
    assert_eq!(rows[7][1], 2.0);
}

#[test]
fn a_loop_without_a_state_is_refused_with_the_loop() {
    let s = Spec::new(&["u"], &["a"]);
    let msg = s.message("a = b + u\nb = c\nc = a * 2\nunrelated = u");
    assert!(msg.contains("a needs b needs c needs a"), "{msg}");
    let b = s.block("state a = 0\nnext a = b + u\nb = a * 0.5");
    assert!(b.outputs[0].feedthrough.is_empty() || b.outputs[0].feedthrough == [0]);
}

#[test]
fn feedthrough_names_the_inputs_an_output_reads_this_step() {
    let mut s = Spec::new(&["u", "v"], &["a", "b"]);
    s.timing = Timing::Continuous;
    let b = s.block("state b = 0\nder b = v\na = 2 * u");
    assert_eq!(b.outputs[0].feedthrough, [0]);
    assert!(b.outputs[1].feedthrough.is_empty());
}

#[test]
fn mistakes_are_named_where_they_are() {
    let s = Spec::new(&["speed"], &["y"]);
    assert_eq!(s.codes("y = sped"), ["eq-unknown-name"]);
    assert!(s.message("y = sped").contains("did you mean `speed`"));
    assert!(s.message("y = log(speed)").contains("did you mean `ln`"));
    assert_eq!(s.codes("y = speed < 1"), ["eq-type"]);
    assert_eq!(s.codes("y = speed and true"), ["eq-type"]);
    assert_eq!(s.codes("y = 1\ny = 2"), ["eq-duplicate"]);
    assert_eq!(s.codes("speed = 1\ny = 2"), ["eq-duplicate"]);
    assert_eq!(s.codes("z = 1"), ["eq-missing-output", "eq-unused"]);
    assert_eq!(s.codes("y = speed +"), ["eq-syntax"]);
    assert_eq!(s.codes("y = 1\nnext q = 2"), ["eq-not-a-state"]);
    assert_eq!(s.codes("state y = 0\nder y = 1"), ["eq-timing"]);
    assert_eq!(s.codes("state y = speed\nnext y = 1"), ["eq-start-value"]);
    assert_eq!(s.codes("state y = 0"), ["eq-state-never-moves"]);
    assert_eq!(s.codes("y = table(speed, 0, 1, 0, 2)"), ["eq-table"]);
    assert_eq!(s.codes("y = speed^2.5"), ["eq-power"]);
    assert_eq!(s.codes("if = 1\ny = 2"), ["eq-reserved"]);
    assert_eq!(s.codes("y = 1 < speed < 2"), ["eq-syntax"]);
    assert_eq!(s.codes("y = speed & 1"), ["eq-syntax"]);
    assert_eq!(s.codes("y = (speed < 1) + 1"), ["eq-type"]);
    assert_eq!(s.codes("y = if speed < 1 then 1 else true"), ["eq-type"]);
    assert_eq!(s.codes("state y = 0\nnext y = speed < 1"), ["eq-type"]);
    assert_eq!(s.codes("state y = 1 / 0\nnext y = y"), ["eq-start"]);
    assert_eq!(s.codes("y = table(speed, 0, 1, 2)"), ["eq-arity"]);
    assert_eq!(s.codes("y = table(speed, 0, 1, 1, speed)"), ["eq-table"]);
    let many = |n: usize| (0..n).map(|i| format!("a{i} = 1\n")).collect::<String>();
    assert!(s.codes(&(many(5000) + "y = 1")).contains(&"eq-too-large"));
    let problems = s.build("y = 2 * sped").expect_err("refused");
    assert_eq!(problems[0].1.span, 8..12);
}

/// One mistake is one message: what depends on a broken equation is not
/// reported as unknown.
#[test]
fn a_broken_equation_does_not_cascade() {
    let s = Spec::new(&["u"], &["y"]);
    assert_eq!(s.codes("a = nope\nb = a + 1\ny = b"), ["eq-unknown-name"]);
}

#[test]
fn problems_inside_a_function_point_at_the_call() {
    let mut s = Spec::new(&["u"], &["y"]);
    s.functions = Functions::new(&["pick(c, a) = if c then a else 0"]).0;
    let problems = s.build("y = pick(u, 1)").expect_err("refused");
    assert_eq!(problems[0].1.span, 4..14);
    assert!(problems[0].1.msg.contains("in `pick`"));
}

#[test]
fn units_are_checked_when_they_are_declared() {
    let mut s = Spec::new(&[], &[]);
    s.inputs = vec![
        unit_port("v", "m/s"),
        unit_port("x", "m"),
        unit_port("t", "s"),
    ];
    s.outputs = vec![unit_port("y", "m")];
    assert!(s.codes("y = x + v * t").is_empty());
    assert!(s.codes("y = 2 * x + 1").is_empty());
    assert!(s.codes("y = hypot(x, v * t)").is_empty());
    assert!(s.codes("y = sqrt(x^2)").is_empty());
    assert_eq!(s.codes("y = x + v"), ["unit-mismatch"]);
    assert_eq!(s.codes("y = v"), ["unit-mismatch"]);
    assert_eq!(s.codes("y = if x < t then x else x"), ["unit-mismatch"]);
    assert_eq!(s.codes("y = x * sin(x)"), ["unit-mismatch"]);
    assert_eq!(s.codes("y = max(x, t)"), ["unit-mismatch"]);
    // A state's rate is its unit per second.
    s.timing = Timing::Continuous;
    assert!(s.codes("state y = 0\nder y = v").is_empty());
    assert_eq!(s.codes("state y = 0\nder y = x"), ["unit-mismatch"]);
}

#[test]
fn every_partial_operation_is_a_site_with_its_path() {
    let s = Spec::new(&["u"], &["y"]);
    let kinds =
        |text: &str| -> Vec<SiteKind> { s.block(text).sites.iter().map(|s| s.kind).collect() };
    assert_eq!(kinds("y = 1 / u"), [SiteKind::Divisor]);
    assert_eq!(kinds("y = u / 2"), []);
    assert_eq!(kinds("y = 1 / 0"), [SiteKind::Divisor]);
    assert_eq!(kinds("y = sqrt(u)"), [SiteKind::SquareRoot]);
    assert_eq!(kinds("y = ln(u)"), [SiteKind::Logarithm]);
    assert_eq!(kinds("y = asin(u)"), [SiteKind::UnitRange]);
    assert_eq!(kinds("y = sin(u)"), [SiteKind::Angle]);
    assert_eq!(kinds("y = tan(u)"), [SiteKind::Angle, SiteKind::Divisor]);
    assert_eq!(kinds("y = clamp(u, 0, u)"), [SiteKind::Limits]);
    assert_eq!(kinds("y = hypot(u, u)"), []);
    // The same site written twice is asked once.
    assert_eq!(kinds("y = 1 / u + 2 / u"), [SiteKind::Divisor]);
    let b = s.block("y = if u > 0 then 1 / u else 0");
    assert_ne!(b.sites[0].path, b.sites[0].goal);
    assert_eq!(b.sites[0].within, "y");
}

#[test]
fn contract_clauses_speak_only_of_what_they_may() {
    let mut s = Spec::new(&["u"], &["y"]);
    s.requires = vec!["abs(u) <= 10".to_owned()];
    s.ensures = vec!["abs(y) <= 1".to_owned(), "y * u >= 0".to_owned()];
    s.invariants = vec!["abs(i) <= 1".to_owned()];
    let text = "state i = 0\nnext i = clamp(i + u, -1, 1)\ny = clamp(u, -1, 1) + 0 * i";
    let b = s.block(text);
    assert_eq!(
        (b.requires.len(), b.ensures.len(), b.invariants.len()),
        (1, 2, 1)
    );
    s.requires = vec!["y < 1".to_owned()];
    s.invariants = vec!["u < 1".to_owned(), "i".to_owned()];
    let problems = s.build(text).expect_err("refused");
    let found: Vec<(Place, &str)> = problems.iter().map(|(p, q)| (*p, q.code)).collect();
    assert!(found.contains(&(Place::Requires(0), "contract-scope")));
    assert!(found.contains(&(Place::Invariant(0), "contract-scope")));
    assert!(found.contains(&(Place::Invariant(1), "eq-type")));
}

#[test]
fn growth_through_functions_is_bounded() {
    let mut s = Spec::new(&["u"], &["y"]);
    let defs: Vec<String> = (0..8)
        .map(|i| {
            let inner = if i == 0 {
                "x".to_owned()
            } else {
                format!("f{}(x)", i - 1)
            };
            let inner_y = inner.replace("(x)", "(x + 1)");
            format!("f{i}(x) = {}", vec![inner_y; 12].join(" + "))
        })
        .collect();
    let (f, problems) = Functions::new(&defs);
    assert!(problems.is_empty(), "{problems:?}");
    s.functions = f;
    assert_eq!(s.codes("y = f7(u)"), ["eq-too-large"]);
}

#[test]
fn deep_nesting_is_refused_not_overflowed() {
    let s = Spec::new(&["u"], &["y"]);
    let deep = format!("y = {}u{}", "(".repeat(5000), ")".repeat(5000));
    assert!(s.codes(&deep).contains(&"eq-too-deep"));
    let minus = format!("y = {}u", "-".repeat(5000));
    assert!(s.codes(&minus).contains(&"eq-too-deep"));
    // So is a flat chain too long to walk, and a shorter one is fine.
    let flat = |n: usize| format!("y = u{}", " + u".repeat(n));
    assert!(s.codes(&flat(2000)).contains(&"eq-too-deep"));
    assert!(s.codes(&flat(80)).is_empty());
}
